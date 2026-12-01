use super::{missing, wipe_credential_blob, CredentialStoreError, WindowsCredentialStore};
use crate::credentials::desktop_scopes::is_windows_desktop_target;
use std::ptr::{self, NonNull};
use windows::{
    core::{w, HRESULT, PCWSTR},
    Win32::{
        Foundation::ERROR_INVALID_DATA,
        Security::Credentials::{CredEnumerateW, CredFree, CREDENTIALW, CRED_TYPE_GENERIC},
    },
};

/// Removes the current user's recognized Freely Desktop generic credentials.
pub fn delete_desktop_credentials() -> Result<(), CredentialStoreError> {
    let mut count = 0;
    let mut entries = ptr::null_mut();
    // SAFETY: The filter is NUL-terminated and both output pointers are writable.
    let result = unsafe { CredEnumerateW(w!("Freely/Desktop/*"), None, &mut count, &mut entries) };
    if let Err(error) = result {
        if missing(error.code()) {
            return Ok(());
        }
        return Err(CredentialStoreError::Platform {
            status: error.code().0,
        });
    }
    let Some(entries) = NonNull::new(entries) else {
        return if count == 0 {
            Ok(())
        } else {
            Err(invalid_data())
        };
    };
    let entries = CredentialList {
        entries,
        count: count as usize,
    };

    let mut first_error = None;
    for &credential in entries.as_slice() {
        // SAFETY: Each pointer belongs to the native allocation held by entries.
        let Some(credential) = (unsafe { credential.as_ref() }) else {
            first_error.get_or_insert_with(invalid_data);
            continue;
        };
        if credential.Type != CRED_TYPE_GENERIC {
            continue;
        }
        let target = PCWSTR(credential.TargetName.0);
        if target.is_null() {
            first_error.get_or_insert_with(invalid_data);
            continue;
        }
        // SAFETY: Credential Manager keeps the NUL-terminated target name alive
        // with the credential array. Target names alone select the records to delete.
        let Ok(target) = (unsafe { target.to_string() }) else {
            continue;
        };
        if is_windows_desktop_target(&target) {
            if let Err(error) = WindowsCredentialStore::new(target).delete_data() {
                first_error.get_or_insert(error);
            }
        }
    }
    first_error.map_or(Ok(()), Err)
}

fn invalid_data() -> CredentialStoreError {
    CredentialStoreError::Platform {
        status: HRESULT::from_win32(ERROR_INVALID_DATA.0).0,
    }
}

struct CredentialList {
    entries: NonNull<*mut CREDENTIALW>,
    count: usize,
}

impl CredentialList {
    fn as_slice(&self) -> &[*mut CREDENTIALW] {
        // SAFETY: Successful enumeration returned an allocation with count pointers.
        unsafe { std::slice::from_raw_parts(self.entries.as_ptr(), self.count) }
    }
}

impl Drop for CredentialList {
    fn drop(&mut self) {
        // SAFETY: CredEnumerateW owns every returned credential until CredFree.
        // Wipe the generic credential buffers before freeing the array at its base.
        unsafe {
            for &credential in self.as_slice() {
                if let Some(credential) = credential
                    .as_ref()
                    .filter(|entry| entry.Type == CRED_TYPE_GENERIC)
                {
                    wipe_credential_blob(credential);
                }
            }
            CredFree(self.entries.as_ptr().cast());
        }
    }
}
