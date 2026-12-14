//! Credential validation, in-memory setup probes and native vault adapters.
//! HTTP adapters load their API keys on a blocking worker before authentication.

#[cfg(any(target_os = "macos", target_os = "windows", test))]
mod desktop_scopes;
mod reflection;
#[cfg(target_os = "windows")]
pub(crate) mod windows_private;

pub(crate) use reflection::CredentialFilter;

use parking_lot::Mutex;
use thiserror::Error;

/// Wrap owned keys before they cross an await point. A cancelled task or a
/// replaced setup value must drop and wipe its copy as well.
pub(crate) type SecretString = zeroize::Zeroizing<String>;

// Space for the IAM fields and JSON escaping of a maximum-size STS token.
pub const AWS_TRANSCRIBE_CREDENTIAL_MAX_BYTES: usize = 34 * 1024;

// Windows writes and orphan cleanup must agree on every permitted page index.
#[cfg(any(target_os = "windows", test))]
const AWS_TRANSCRIBE_MAX_PAGES: usize = {
    #[cfg(target_os = "windows")]
    const BLOB_BYTES: usize =
        windows::Win32::Security::Credentials::CRED_MAX_CREDENTIAL_BLOB_SIZE as usize;
    #[cfg(not(target_os = "windows"))]
    const BLOB_BYTES: usize = 2_560; // Win32 limit for portable vault fixtures.
    AWS_TRANSCRIBE_CREDENTIAL_MAX_BYTES.div_ceil(BLOB_BYTES)
};

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CredentialStoreError {
    #[error("Enter a nonempty API key without whitespace.")]
    InvalidCredential,
    #[error("Credential store access failed (status {status}). Unlock your system credential vault and try again.")]
    Platform { status: i32 },
}

pub trait CredentialStoring: Send + Sync {
    /// The caller owns the returned plaintext. HTTP adapters use `load_api_key`
    /// to validate the key off the async executor and wipe it when the job ends.
    fn load(&self) -> Result<Option<String>, CredentialStoreError>;
    fn save(&self, credential: &str) -> Result<(), CredentialStoreError>;
    fn delete(&self) -> Result<(), CredentialStoreError>;
}

pub(crate) async fn load_api_key(
    store: std::sync::Arc<dyn CredentialStoring>,
) -> Result<SecretString, CredentialStoreError> {
    tokio::task::spawn_blocking(move || {
        let key = SecretString::new(
            store
                .load()?
                .ok_or(CredentialStoreError::InvalidCredential)?,
        );
        let valid = validate_credential(&key)?;
        Ok(if valid.len() == key.len() {
            key
        } else {
            SecretString::new(valid.to_owned())
        })
    })
    .await
    .map_err(|_| CredentialStoreError::InvalidCredential)?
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
    value: Mutex<Option<SecretString>>,
}

impl InMemoryCredentialStore {
    pub fn new(initial: Option<String>) -> Self {
        Self {
            value: Mutex::new(initial.map(SecretString::new)),
        }
    }
}

impl CredentialStoring for InMemoryCredentialStore {
    fn load(&self) -> Result<Option<String>, CredentialStoreError> {
        Ok(self
            .value
            .lock()
            .as_ref()
            .map(|key| key.as_str().to_owned()))
    }

    fn save(&self, credential: &str) -> Result<(), CredentialStoreError> {
        let valid = validate_credential(credential)?;
        *self.value.lock() = Some(SecretString::new(valid.to_owned()));
        Ok(())
    }

    fn delete(&self) -> Result<(), CredentialStoreError> {
        *self.value.lock() = None;
        Ok(())
    }
}

#[tokio::test]
async fn loading_trims_the_key_and_invalid_edits_preserve_the_previous_value() {
    use std::sync::Arc;
    let store = Arc::new(InMemoryCredentialStore::new(Some(" fixture-key ".into())));
    let first = load_api_key(store.clone()).await.unwrap();
    assert_eq!(first.as_str(), "fixture-key");
    store.save("replacement").unwrap();
    assert_eq!(
        store.save("invalid key"),
        Err(CredentialStoreError::InvalidCredential)
    );
    assert_eq!(
        load_api_key(store.clone()).await.unwrap().as_str(),
        "replacement"
    );
    store.delete().unwrap();
    assert!(matches!(
        load_api_key(store).await,
        Err(CredentialStoreError::InvalidCredential)
    ));
}

#[cfg(target_os = "macos")]
pub mod macos_keychain;

#[cfg(target_os = "windows")]
pub mod windows_credman;

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn decode_credential(data: Vec<u8>) -> Result<String, CredentialStoreError> {
    use zeroize::Zeroize;
    let mut text = String::from_utf8(data).map_err(|error| {
        error.into_bytes().zeroize();
        CredentialStoreError::InvalidCredential
    })?;
    if let Err(error) = validate_credential(&text) {
        text.zeroize();
        return Err(error);
    }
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
