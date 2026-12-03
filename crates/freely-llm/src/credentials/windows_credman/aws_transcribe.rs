use super::{
    CredentialStoreError, CredentialStoring, WindowsCredentialStore,
    AWS_TRANSCRIBE_CREDENTIAL_MAX_BYTES,
};
use sha2::{Digest, Sha256};
use std::mem::size_of;
use uuid::Uuid;
use windows::core::{HRESULT, PCWSTR};
use windows::Win32::{
    Foundation::{CloseHandle, ERROR_TIMEOUT, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT},
    Security::Credentials::CRED_MAX_CREDENTIAL_BLOB_SIZE,
    System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject},
};
use zeroize::Zeroizing;

const FORMAT_VERSION: u8 = 1;
const MANIFEST_BYTES: usize = 1 + size_of::<u32>() + 32;
const RECORD_LIMIT: usize = CRED_MAX_CREDENTIAL_BLOB_SIZE as usize;
const INLINE_LIMIT: usize = RECORD_LIMIT - MANIFEST_BYTES;
const MAX_PAGES: usize = AWS_TRANSCRIBE_CREDENTIAL_MAX_BYTES.div_ceil(RECORD_LIMIT);

/// One immutable IAM credential per connection. Long STS records stay in
/// Credential Manager and become readable only after all pages are written.
pub struct AwsTranscribeCredentialStore {
    id: Uuid,
    manifest: WindowsCredentialStore,
}

impl AwsTranscribeCredentialStore {
    pub fn new(credential_id: Uuid) -> Self {
        Self {
            id: credential_id,
            manifest: WindowsCredentialStore::new(format!(
                "Freely/Desktop/speech/aws-transcribe/{credential_id}"
            )),
        }
    }

    fn page(&self, index: usize) -> WindowsCredentialStore {
        WindowsCredentialStore::new(format!("{}/page-{index}", self.manifest.target_name))
    }

    fn load_verified(&self) -> Result<Option<Zeroizing<Vec<u8>>>, CredentialStoreError> {
        let Some(manifest) = self.manifest.load_data(RECORD_LIMIT)?.map(Zeroizing::new) else {
            return Ok(None);
        };
        let (manifest, inline) = Manifest::decode(&manifest)?;
        let mut bytes = Zeroizing::new(Vec::with_capacity(manifest.length));
        if manifest.length <= INLINE_LIMIT {
            bytes.extend_from_slice(inline);
        } else {
            for (index, start) in (0..manifest.length).step_by(RECORD_LIMIT).enumerate() {
                let expected = (manifest.length - start).min(RECORD_LIMIT);
                let page = self
                    .page(index)
                    .load_data(expected)?
                    .map(Zeroizing::new)
                    .filter(|page| page.len() == expected)
                    .ok_or(CredentialStoreError::InvalidCredential)?;
                bytes.extend_from_slice(&page);
            }
        }
        if manifest.digest != digest(self.id, &bytes) {
            return Err(CredentialStoreError::InvalidCredential);
        }
        Ok(Some(bytes))
    }

    fn delete_pages(&self) -> Result<(), CredentialStoreError> {
        let mut first_error = None;
        for index in 0..MAX_PAGES {
            if let Err(error) = self.page(index).delete_data() {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    fn save_paged(&self, bytes: &[u8], manifest: &Manifest) -> Result<(), CredentialStoreError> {
        let saved = (|| {
            for (index, page) in bytes.chunks(RECORD_LIMIT).enumerate() {
                self.page(index).save_data(page)?;
            }
            self.manifest.save_data(&manifest.encode())
        })();
        let Err(error) = saved else {
            return Ok(());
        };
        match self.load_verified() {
            Ok(Some(committed)) if committed.as_slice() == bytes => Ok(()),
            Ok(None) => {
                let _ = self.delete_pages();
                Err(error)
            }
            // When the read is inconclusive, preserve the scope for recovery.
            _ => Err(error),
        }
    }
}

impl CredentialStoring for AwsTranscribeCredentialStore {
    fn load(&self) -> Result<Option<String>, CredentialStoreError> {
        let _lock = ScopeLock::acquire(self.id)?;
        self.load_verified()?
            .map(|bytes| {
                std::str::from_utf8(&bytes)
                    .map(str::to_owned)
                    .map_err(|_| CredentialStoreError::InvalidCredential)
            })
            .transpose()
    }

    fn save(&self, credential: &str) -> Result<(), CredentialStoreError> {
        let bytes = credential.as_bytes();
        if bytes.is_empty() || bytes.len() > AWS_TRANSCRIBE_CREDENTIAL_MAX_BYTES {
            return Err(CredentialStoreError::InvalidCredential);
        }
        let _lock = ScopeLock::acquire(self.id)?;
        if let Some(saved) = self.load_verified()? {
            return if saved.as_slice() == bytes {
                Ok(())
            } else {
                Err(CredentialStoreError::InvalidCredential)
            };
        }

        // The connection ID may be retried after a partial write.
        self.delete_pages()?;
        let manifest = Manifest {
            length: bytes.len(),
            digest: digest(self.id, bytes),
        };
        if bytes.len() <= INLINE_LIMIT {
            let mut record = Zeroizing::new(Vec::with_capacity(MANIFEST_BYTES + bytes.len()));
            record.extend_from_slice(&manifest.encode());
            record.extend_from_slice(bytes);
            self.manifest.save_data(&record)
        } else {
            self.save_paged(bytes, &manifest)
        }
    }

    fn delete(&self) -> Result<(), CredentialStoreError> {
        let _lock = ScopeLock::acquire(self.id)?;
        self.manifest.delete_data()?;
        self.delete_pages()
    }
}

struct Manifest {
    length: usize,
    digest: [u8; 32],
}

impl Manifest {
    fn encode(&self) -> [u8; MANIFEST_BYTES] {
        let mut bytes = [0; MANIFEST_BYTES];
        bytes[0] = FORMAT_VERSION;
        bytes[1..5].copy_from_slice(&(self.length as u32).to_le_bytes());
        bytes[5..].copy_from_slice(&self.digest);
        bytes
    }

    fn decode(bytes: &[u8]) -> Result<(Self, &[u8]), CredentialStoreError> {
        let (header, inline) = bytes
            .split_at_checked(MANIFEST_BYTES)
            .ok_or(CredentialStoreError::InvalidCredential)?;
        let [version, a, b, c, d, hash @ ..] = header else {
            return Err(CredentialStoreError::InvalidCredential);
        };
        let length = u32::from_le_bytes([*a, *b, *c, *d]) as usize;
        if *version != FORMAT_VERSION
            || !(1..=AWS_TRANSCRIBE_CREDENTIAL_MAX_BYTES).contains(&length)
            || inline.len() != if length <= INLINE_LIMIT { length } else { 0 }
        {
            return Err(CredentialStoreError::InvalidCredential);
        }
        Ok((
            Self {
                length,
                digest: hash
                    .try_into()
                    .map_err(|_| CredentialStoreError::InvalidCredential)?,
            },
            inline,
        ))
    }
}

fn digest(id: Uuid, bytes: &[u8]) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(b"Freely/Desktop/speech/aws-transcribe/v1\0");
    digest.update(id.as_bytes());
    digest.update(bytes);
    digest.finalize().into()
}

struct ScopeLock(HANDLE);

impl ScopeLock {
    fn acquire(id: Uuid) -> Result<Self, CredentialStoreError> {
        if id.is_nil() {
            return Err(CredentialStoreError::InvalidCredential);
        }
        let name: Vec<u16> = format!("Global\\Freely.Desktop.AwsTranscribe.{id}")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // The named mutex uses the caller's default access descriptor. All
        // processes accessing this Credential Manager scope wait on the same name.
        let handle =
            unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) }.map_err(|error| {
                CredentialStoreError::Platform {
                    status: error.code().0,
                }
            })?;
        let outcome = unsafe { WaitForSingleObject(handle, 3_000) };
        match outcome {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Self(handle)),
            _ => {
                let status = if outcome == WAIT_TIMEOUT {
                    HRESULT::from_win32(ERROR_TIMEOUT.0)
                } else {
                    HRESULT::from_thread()
                };
                let _ = unsafe { CloseHandle(handle) };
                Err(CredentialStoreError::Platform { status: status.0 })
            }
        }
    }
}

impl Drop for ScopeLock {
    fn drop(&mut self) {
        let _ = unsafe { ReleaseMutex(self.0) };
        let _ = unsafe { CloseHandle(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::{
        digest, AwsTranscribeCredentialStore, CredentialStoring, Manifest,
        AWS_TRANSCRIBE_CREDENTIAL_MAX_BYTES, INLINE_LIMIT, MANIFEST_BYTES, MAX_PAGES, RECORD_LIMIT,
    };
    use uuid::Uuid;

    #[test]
    fn manifest_distinguishes_inline_and_paged_credentials_and_rejects_bad_bounds() {
        let id = Uuid::from_u128(1);
        let mut inline = Manifest {
            length: INLINE_LIMIT,
            digest: digest(id, b"test"),
        }
        .encode()
        .to_vec();
        inline.resize(RECORD_LIMIT, b't');
        let (manifest, contents) = Manifest::decode(&inline).unwrap();
        assert_eq!(manifest.length, INLINE_LIMIT);
        assert_eq!(contents.len(), INLINE_LIMIT);
        assert!(Manifest::decode(&inline[..RECORD_LIMIT - 1]).is_err());

        let record = Manifest {
            length: AWS_TRANSCRIBE_CREDENTIAL_MAX_BYTES,
            digest: digest(id, b"test"),
        }
        .encode();
        let (manifest, contents) = Manifest::decode(&record).unwrap();
        assert_eq!(manifest.length, AWS_TRANSCRIBE_CREDENTIAL_MAX_BYTES);
        assert!(contents.is_empty());
        assert!(Manifest::decode(&record[..MANIFEST_BYTES - 1]).is_err());

        let mut corrupt = record;
        corrupt[1..5].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(Manifest::decode(&corrupt).is_err());
        corrupt = record;
        corrupt[0] = 0;
        assert!(Manifest::decode(&corrupt).is_err());
    }

    #[test]
    fn credential_digest_binds_page_order_and_connection() {
        let id = Uuid::from_u128(1);
        let data = digest(id, b"firstsecond");
        assert_ne!(data, digest(id, b"secondfirst"));
        assert_ne!(data, digest(Uuid::from_u128(2), b"firstsecond"));
    }

    #[test]
    #[ignore = "uses Windows Credential Manager with synthetic data and unique connection IDs"]
    fn native_pages_are_invisible_until_commit_and_support_retry_and_removal() {
        struct TestVault(AwsTranscribeCredentialStore);

        impl Drop for TestVault {
            fn drop(&mut self) {
                let _ = self.0.delete();
            }
        }

        let vault = TestVault(AwsTranscribeCredentialStore::new(Uuid::new_v4()));
        vault
            .0
            .page(0)
            .save_data(b"synthetic staged values")
            .unwrap();
        assert!(vault.0.load().unwrap().is_none());

        let fixture = "x".repeat(AWS_TRANSCRIBE_CREDENTIAL_MAX_BYTES);
        vault.0.save(&fixture).unwrap();
        assert_eq!(vault.0.load().unwrap().as_deref(), Some(fixture.as_str()));
        assert!(vault.0.save(&fixture).is_ok());
        assert!(vault.0.save("a different value").is_err());

        vault.0.delete().unwrap();
        assert!(vault.0.load().unwrap().is_none());
        for index in 0..MAX_PAGES {
            assert!(vault
                .0
                .page(index)
                .load_data(RECORD_LIMIT)
                .unwrap()
                .is_none());
        }
    }
}
