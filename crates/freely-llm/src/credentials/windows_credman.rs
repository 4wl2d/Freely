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
            CredWriteW(&cred, 0).map_err(|e| CredentialStoreError::Platform { status: e.code().0 })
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
