#[cfg(any(target_os = "macos", target_os = "windows", test))]
mod desktop_scopes;
mod reflection;

pub(crate) use reflection::CredentialFilter;

use parking_lot::Mutex;
use thiserror::Error;

// Space for the IAM fields and JSON escaping of a maximum-size STS token.
pub const AWS_TRANSCRIBE_CREDENTIAL_MAX_BYTES: usize = 34 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CredentialStoreError {
    #[error("Enter a nonempty API key without whitespace.")]
    InvalidCredential,
    #[error("Credential store access failed (status {status}). Unlock your system credential vault and try again.")]
    Platform { status: i32 },
}

pub trait CredentialStoring: Send + Sync {
    fn load(&self) -> Result<Option<String>, CredentialStoreError>;
    fn save(&self, credential: &str) -> Result<(), CredentialStoreError>;
    fn delete(&self) -> Result<(), CredentialStoreError>;
}

/// A stable vault name component for an exact, case-sensitive recipient scope.
pub fn credential_scope_digest(scope: &str) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;

    let digest = Sha256::digest(scope.as_bytes());
    let mut encoded = String::with_capacity(digest.len() * 2);
    for byte in digest.iter() {
        write!(&mut encoded, "{byte:02x}").expect("writing to a String cannot fail");
    }
    encoded
}

#[test]
fn recipient_scope_digest_is_lowercase_sha256() {
    assert_eq!(
        credential_scope_digest("abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_ne!(
        credential_scope_digest("ABC"),
        credential_scope_digest("abc")
    );
}

pub fn validate_credential(credential: &str) -> Result<&str, CredentialStoreError> {
    let trimmed = credential.trim();
    if trimmed.is_empty()
        || trimmed.len() > 4_096
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(CredentialStoreError::InvalidCredential);
    }
    Ok(trimmed)
}

#[derive(Default)]
pub struct InMemoryCredentialStore {
    value: Mutex<Option<String>>,
}

impl InMemoryCredentialStore {
    pub fn new(initial: Option<String>) -> Self {
        Self {
            value: Mutex::new(initial),
        }
    }
}

impl CredentialStoring for InMemoryCredentialStore {
    fn load(&self) -> Result<Option<String>, CredentialStoreError> {
        Ok(self.value.lock().clone())
    }

    fn save(&self, credential: &str) -> Result<(), CredentialStoreError> {
        let valid = validate_credential(credential)?;
        *self.value.lock() = Some(valid.to_string());
        Ok(())
    }

    fn delete(&self) -> Result<(), CredentialStoreError> {
        *self.value.lock() = None;
        Ok(())
    }
}

#[cfg(target_os = "macos")]
pub mod macos_keychain {
    use super::*;
    use objc2_core_foundation::{CFBoolean, CFData, CFDictionary, CFRetained, CFString, CFType};
    use objc2_security::{
        errSecDuplicateItem, errSecInteractionNotAllowed, errSecItemNotFound, errSecSuccess,
        kSecAttrAccessible, kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        kSecAttrAccessibleWhenUnlockedThisDeviceOnly, kSecAttrAccount, kSecAttrService,
        kSecAttrSynchronizable, kSecClass, kSecClassGenericPassword, kSecMatchLimit,
        kSecMatchLimitOne, kSecReturnData, kSecValueData, SecItemAdd, SecItemCopyMatching,
        SecItemDelete, SecItemUpdate, SecKeychain,
    };
    use std::ptr::NonNull;
    use std::sync::Arc;

    mod desktop_cleanup;
    pub use desktop_cleanup::delete_desktop_credentials;

    /// Shares the process's legacy Keychain UI mode across the session service's stores.
    #[derive(Default)]
    pub struct KeychainInteraction {
        state: Mutex<KeychainInteractionState>,
    }

    #[derive(Default)]
    struct KeychainInteractionState {
        previous_allowed: Option<bool>,
        transitioning: bool,
        pending: usize,
    }

    impl KeychainInteraction {
        /// Returns `false` until all operations that could use the old UI mode have finished.
        pub fn set_suppressed(&self, suppressed: bool) -> Result<bool, CredentialStoreError> {
            let mut state = self.state.lock();
            state.transitioning = suppressed != state.previous_allowed.is_some();
            if !state.transitioning {
                return Ok(true);
            }
            if state.pending != 0 {
                return Ok(false);
            }

            // These existing credentials use the legacy keychain. The LAContext
            // disallow-UI option only applies to the Data Protection keychain.
            #[allow(deprecated)]
            if let Some(allowed) = state.previous_allowed {
                let status = unsafe { SecKeychain::set_user_interaction_allowed(allowed) };
                if status != errSecSuccess {
                    return Err(CredentialStoreError::Platform { status });
                }
                state.previous_allowed = None;
            } else {
                let mut allowed = 0;
                let status =
                    unsafe { SecKeychain::user_interaction_allowed(NonNull::from(&mut allowed)) };
                if status != errSecSuccess {
                    return Err(CredentialStoreError::Platform { status });
                }
                let status = unsafe { SecKeychain::set_user_interaction_allowed(false) };
                if status != errSecSuccess {
                    return Err(CredentialStoreError::Platform { status });
                }
                state.previous_allowed = Some(allowed != 0);
            }
            state.transitioning = false;
            Ok(true)
        }

        fn begin_operation(&self) -> Result<KeychainOperation<'_>, CredentialStoreError> {
            let mut state = self.state.lock();
            if state.transitioning {
                return Err(CredentialStoreError::Platform {
                    status: errSecInteractionNotAllowed,
                });
            }
            state.pending += 1;
            Ok(KeychainOperation(self))
        }
    }

    struct KeychainOperation<'a>(&'a KeychainInteraction);

    impl Drop for KeychainOperation<'_> {
        fn drop(&mut self) {
            self.0.state.lock().pending -= 1;
        }
    }

    /// Device-only, non-synchronizing macOS Keychain credential store.
    pub struct KeychainCredentialStore {
        service: String,
        account: String,
        require_unlocked: bool,
        opaque_limit: Option<usize>,
        lock: Mutex<()>,
        interaction: Option<Arc<KeychainInteraction>>,
    }

    impl KeychainCredentialStore {
        pub fn new(service: impl Into<String>, account: impl Into<String>) -> Self {
            Self {
                service: service.into(),
                account: account.into(),
                require_unlocked: false,
                opaque_limit: None,
                lock: Mutex::new(()),
                interaction: None,
            }
        }

        pub fn default_xai() -> Self {
            Self::new("com.freely.xai-api", "default")
        }

        pub fn desktop_xai() -> Self {
            Self::new("local.freely.desktop.xai-api", "default")
        }

        pub fn desktop_aws_transcribe(account: impl Into<String>) -> Self {
            Self {
                require_unlocked: true,
                opaque_limit: Some(AWS_TRANSCRIBE_CREDENTIAL_MAX_BYTES),
                ..Self::new("local.freely.desktop.speech.aws-transcribe", account)
            }
        }

        pub(crate) fn desktop_chatgpt_plan(
            account: impl Into<String>,
            interaction: Arc<KeychainInteraction>,
        ) -> Self {
            Self {
                require_unlocked: true,
                ..Self::new("local.freely.desktop.chatgpt-plan", account)
                    .with_interaction(interaction)
            }
        }

        pub fn with_interaction(mut self, interaction: Arc<KeychainInteraction>) -> Self {
            self.interaction = Some(interaction);
            self
        }

        fn begin_operation(&self) -> Result<Option<KeychainOperation<'_>>, CredentialStoreError> {
            self.interaction
                .as_deref()
                .map(KeychainInteraction::begin_operation)
                .transpose()
        }

        pub(crate) fn subscription() -> Self {
            Self::with_subscription_service("local.freely.subscription")
        }

        pub(crate) fn with_subscription_service(service: &str) -> Self {
            Self {
                require_unlocked: true,
                ..Self::new(service, "oauth-tokens")
            }
        }

        fn base_query(&self) -> CFRetained<CFDictionary<CFString, CFType>> {
            let svc = CFString::from_str(&self.service);
            let acc = CFString::from_str(&self.account);
            let sync_false = CFBoolean::new(false);
            unsafe {
                CFDictionary::from_slices(
                    &[
                        kSecClass,
                        kSecAttrService,
                        kSecAttrAccount,
                        kSecAttrSynchronizable,
                    ],
                    &[
                        kSecClassGenericPassword.as_ref(),
                        svc.as_ref(),
                        acc.as_ref(),
                        sync_false.as_ref(),
                    ],
                )
            }
        }

        pub(crate) fn load_data(
            &self,
            max_bytes: usize,
        ) -> Result<Option<Vec<u8>>, CredentialStoreError> {
            let _g = self.lock.lock();
            let _operation = self.begin_operation()?;
            let svc = CFString::from_str(&self.service);
            let acc = CFString::from_str(&self.account);
            let sync_false = CFBoolean::new(false);
            let ret_true = CFBoolean::new(true);
            let query: CFRetained<CFDictionary<CFString, CFType>> = unsafe {
                CFDictionary::from_slices(
                    &[
                        kSecClass,
                        kSecAttrService,
                        kSecAttrAccount,
                        kSecAttrSynchronizable,
                        kSecReturnData,
                        kSecMatchLimit,
                    ],
                    &[
                        kSecClassGenericPassword.as_ref(),
                        svc.as_ref(),
                        acc.as_ref(),
                        sync_false.as_ref(),
                        ret_true.as_ref(),
                        kSecMatchLimitOne.as_ref(),
                    ],
                )
            };

            let mut out: *const CFType = std::ptr::null();
            let status = unsafe { SecItemCopyMatching(query.as_opaque(), &mut out) };
            if status == errSecItemNotFound {
                return Ok(None);
            }
            if status != errSecSuccess {
                return Err(CredentialStoreError::Platform { status });
            }
            let pointer =
                NonNull::new(out.cast_mut()).ok_or(CredentialStoreError::InvalidCredential)?;
            let retained = unsafe { CFRetained::from_raw(pointer) };
            let data = retained
                .downcast::<CFData>()
                .map_err(|_| CredentialStoreError::InvalidCredential)?;
            if data.is_empty() || data.len() > max_bytes {
                return Err(CredentialStoreError::InvalidCredential);
            }
            Ok(Some(data.to_vec()))
        }

        pub(crate) fn save_data(&self, bytes: &[u8]) -> Result<(), CredentialStoreError> {
            let _g = self.lock.lock();
            let _operation = self.begin_operation()?;
            let data = CFData::from_bytes(bytes);
            let query = self.base_query();
            let update: CFRetained<CFDictionary<CFString, CFType>> =
                unsafe { CFDictionary::from_slices(&[kSecValueData], &[data.as_ref()]) };
            let mut status = unsafe { SecItemUpdate(query.as_opaque(), update.as_opaque()) };
            if status == errSecItemNotFound {
                status = self.add_data(&data);
                if status == errSecDuplicateItem {
                    status = unsafe { SecItemUpdate(query.as_opaque(), update.as_opaque()) };
                }
            }
            if status != errSecSuccess {
                return Err(CredentialStoreError::Platform { status });
            }
            Ok(())
        }

        fn add_data(&self, data: &CFData) -> i32 {
            let service = CFString::from_str(&self.service);
            let account = CFString::from_str(&self.account);
            let sync_false = CFBoolean::new(false);
            let attrs: CFRetained<CFDictionary<CFString, CFType>> = unsafe {
                CFDictionary::from_slices(
                    &[
                        kSecClass,
                        kSecAttrService,
                        kSecAttrAccount,
                        kSecAttrSynchronizable,
                        kSecValueData,
                        kSecAttrAccessible,
                    ],
                    &[
                        kSecClassGenericPassword.as_ref(),
                        service.as_ref(),
                        account.as_ref(),
                        sync_false.as_ref(),
                        data.as_ref(),
                        if self.require_unlocked {
                            kSecAttrAccessibleWhenUnlockedThisDeviceOnly.as_ref()
                        } else {
                            kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly.as_ref()
                        },
                    ],
                )
            };
            unsafe { SecItemAdd(attrs.as_opaque(), std::ptr::null_mut()) }
        }

        pub(crate) fn delete_data(&self) -> Result<(), CredentialStoreError> {
            let _g = self.lock.lock();
            let _operation = self.begin_operation()?;
            let query = self.base_query();
            let status = unsafe { SecItemDelete(query.as_opaque()) };
            if status != errSecSuccess && status != errSecItemNotFound {
                return Err(CredentialStoreError::Platform { status });
            }
            Ok(())
        }

        /// Import a pre-Freely credential once, keeping the original item and any new key.
        pub fn import_legacy_credential_if_needed(&self) -> Result<(), CredentialStoreError> {
            use std::{
                fs,
                os::unix::fs::{DirBuilderExt, OpenOptionsExt},
            };
            if self.service != "com.freely.xai-api" || self.load()?.is_some() {
                return Ok(());
            }
            let directory = freely_storage::PreferencesStore::default_directory();
            let marker = directory.join(".legacy-keychain-import-complete");
            let filesystem_error = |error: std::io::Error| CredentialStoreError::Platform {
                status: error.raw_os_error().unwrap_or(-1),
            };
            if marker.try_exists().map_err(filesystem_error)? {
                return Ok(());
            }
            let mut legacy_store = Self::new("com.meetingcopilot.xai-api", &self.account);
            legacy_store.interaction.clone_from(&self.interaction);
            if let Some(legacy) = legacy_store.load()? {
                let _guard = self.lock.lock();
                let _operation = self.begin_operation()?;
                let value = CFData::from_bytes(validate_credential(&legacy)?.as_bytes());
                let status = self.add_data(&value);
                if status != errSecSuccess && status != errSecDuplicateItem {
                    return Err(CredentialStoreError::Platform { status });
                }
            }
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(directory)
                .map_err(filesystem_error)?;
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(marker)
            {
                Ok(_) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
                Err(error) => Err(filesystem_error(error)),
            }
        }
    }

    impl CredentialStoring for KeychainCredentialStore {
        fn load(&self) -> Result<Option<String>, CredentialStoreError> {
            if let Some(limit) = self.opaque_limit {
                return self
                    .load_data(limit)?
                    .map(|data| {
                        String::from_utf8(data).map_err(|_| CredentialStoreError::InvalidCredential)
                    })
                    .transpose();
            }
            self.load_data(4_096)?.map(decode_credential).transpose()
        }

        fn save(&self, credential: &str) -> Result<(), CredentialStoreError> {
            if let Some(limit) = self.opaque_limit {
                if credential.is_empty() || credential.len() > limit {
                    return Err(CredentialStoreError::InvalidCredential);
                }
                return self.save_data(credential.as_bytes());
            }
            self.save_data(validate_credential(credential)?.as_bytes())
        }

        fn delete(&self) -> Result<(), CredentialStoreError> {
            self.delete_data()
        }
    }
}

#[cfg(target_os = "windows")]
pub mod windows_credman {
    use super::*;
    use std::ptr::NonNull;
    use windows::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_MAX_CREDENTIAL_BLOB_SIZE,
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
    };
    use windows::{
        core::{HRESULT, PCWSTR},
        Win32::Foundation::ERROR_NOT_FOUND,
    };
    use zeroize::{Zeroize, Zeroizing};

    mod aws_transcribe;
    mod desktop_cleanup;
    pub use aws_transcribe::AwsTranscribeCredentialStore;
    pub use desktop_cleanup::delete_desktop_credentials;

    pub struct WindowsCredentialStore {
        target_name: String,
    }

    impl WindowsCredentialStore {
        pub fn new(target_name: impl Into<String>) -> Self {
            Self {
                target_name: target_name.into(),
            }
        }

        pub fn default_xai() -> Self {
            Self::new("Freely/xai-api/default")
        }

        pub fn desktop_xai() -> Self {
            Self::new("Freely/Desktop/xai-api/default")
        }

        fn wide_target(&self) -> Vec<u16> {
            self.target_name
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect()
        }

        pub(crate) fn load_data(
            &self,
            max_bytes: usize,
        ) -> Result<Option<Vec<u8>>, CredentialStoreError> {
            let wide = self.wide_target();
            let mut ptr: *mut CREDENTIALW = std::ptr::null_mut();
            if let Err(error) =
                unsafe { CredReadW(PCWSTR(wide.as_ptr()), CRED_TYPE_GENERIC, None, &mut ptr) }
            {
                return if missing(error.code()) {
                    Ok(None)
                } else {
                    Err(CredentialStoreError::Platform {
                        status: error.code().0,
                    })
                };
            }
            let allocation =
                CredAllocation(NonNull::new(ptr).ok_or(CredentialStoreError::InvalidCredential)?);
            let credential = unsafe { allocation.0.as_ref() };
            let size = credential.CredentialBlobSize as usize;
            if credential.CredentialBlob.is_null() || size == 0 || size > max_bytes {
                return Err(CredentialStoreError::InvalidCredential);
            }
            let bytes = unsafe { std::slice::from_raw_parts(credential.CredentialBlob, size) };
            Ok(Some(bytes.to_vec()))
        }

        pub(crate) fn save_data(&self, bytes: &[u8]) -> Result<(), CredentialStoreError> {
            if bytes.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize {
                return Err(CredentialStoreError::InvalidCredential);
            }
            let mut wide = self.wide_target();
            let mut blob = Zeroizing::new(bytes.to_vec());
            let cred = CREDENTIALW {
                Type: CRED_TYPE_GENERIC,
                TargetName: windows::core::PWSTR(wide.as_mut_ptr()),
                CredentialBlobSize: blob.len() as u32,
                CredentialBlob: blob.as_mut_ptr(),
                Persist: CRED_PERSIST_LOCAL_MACHINE,
                ..Default::default()
            };
            unsafe {
                CredWriteW(&cred, 0)
                    .map_err(|e| CredentialStoreError::Platform { status: e.code().0 })
            }
        }

        pub(crate) fn delete_data(&self) -> Result<(), CredentialStoreError> {
            let wide = self.wide_target();
            match unsafe { CredDeleteW(PCWSTR(wide.as_ptr()), CRED_TYPE_GENERIC, None) } {
                Ok(()) => Ok(()),
                Err(error) if missing(error.code()) => Ok(()),
                Err(error) => Err(CredentialStoreError::Platform {
                    status: error.code().0,
                }),
            }
        }
    }

    fn missing(status: HRESULT) -> bool {
        status == HRESULT::from_win32(ERROR_NOT_FOUND.0)
    }

    struct CredAllocation(NonNull<CREDENTIALW>);

    // The caller owns the native credential allocation until CredFree.
    unsafe fn wipe_credential_blob(credential: &CREDENTIALW) {
        let size = credential.CredentialBlobSize as usize;
        if !credential.CredentialBlob.is_null() && size <= CRED_MAX_CREDENTIAL_BLOB_SIZE as usize {
            unsafe { std::slice::from_raw_parts_mut(credential.CredentialBlob, size).zeroize() };
        }
    }

    impl Drop for CredAllocation {
        fn drop(&mut self) {
            // CredReadW returns a single allocation containing the credential blob.
            unsafe {
                wipe_credential_blob(self.0.as_ref());
                CredFree(self.0.as_ptr().cast());
            }
        }
    }

    impl CredentialStoring for WindowsCredentialStore {
        fn load(&self) -> Result<Option<String>, CredentialStoreError> {
            self.load_data(4_096)?.map(decode_credential).transpose()
        }

        fn save(&self, credential: &str) -> Result<(), CredentialStoreError> {
            self.save_data(validate_credential(credential)?.as_bytes())
        }

        fn delete(&self) -> Result<(), CredentialStoreError> {
            self.delete_data()
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn decode_credential(data: Vec<u8>) -> Result<String, CredentialStoreError> {
    let text = String::from_utf8(data).map_err(|_| CredentialStoreError::InvalidCredential)?;
    validate_credential(&text)?;
    Ok(text)
}

pub fn default_platform_credential_store() -> std::sync::Arc<dyn CredentialStoring> {
    #[cfg(target_os = "macos")]
    {
        std::sync::Arc::new(macos_keychain::KeychainCredentialStore::default_xai())
    }
    #[cfg(target_os = "windows")]
    {
        std::sync::Arc::new(windows_credman::WindowsCredentialStore::default_xai())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        std::sync::Arc::new(InMemoryCredentialStore::default())
    }
}
