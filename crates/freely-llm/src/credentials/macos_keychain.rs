use super::*;
use objc2_core_foundation::{CFBoolean, CFData, CFDictionary, CFRetained, CFString, CFType};
use objc2_security::{
    errSecDuplicateItem, errSecInteractionNotAllowed, errSecItemNotFound, errSecSuccess,
    kSecAttrAccessible, kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
    kSecAttrAccessibleWhenUnlockedThisDeviceOnly, kSecAttrAccount, kSecAttrService,
    kSecAttrSynchronizable, kSecClass, kSecClassGenericPassword, kSecMatchLimit, kSecMatchLimitOne,
    kSecReturnData, kSecValueData, SecItemAdd, SecItemCopyMatching, SecItemDelete, SecItemUpdate,
    SecKeychain,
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
            ..Self::new("local.freely.desktop.chatgpt-plan", account).with_interaction(interaction)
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
        if let Some(legacy) = legacy_store.load()?.map(SecretString::new) {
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
