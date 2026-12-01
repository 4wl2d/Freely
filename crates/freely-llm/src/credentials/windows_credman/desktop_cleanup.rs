use super::{missing, CredentialStoreError, WindowsCredentialStore};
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
    let Some(entries) = NonNull::new(entries).map(CredentialList) else {
        return if count == 0 {
            Ok(())
        } else {
            Err(invalid_data())
        };
    };

    let mut first_error = None;
    // SAFETY: On success the returned allocation contains count credential pointers.
    let credentials = unsafe { std::slice::from_raw_parts(entries.0.as_ptr(), count as usize) };
    for &credential in credentials {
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
        // with the credential array. No credential blob is accessed.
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

struct CredentialList(NonNull<*mut CREDENTIALW>);

impl Drop for CredentialList {
    fn drop(&mut self) {
        // SAFETY: CredEnumerateW owns all entries in one allocation. Only its
        // original array pointer is passed to CredFree.
        unsafe { CredFree(self.0.as_ptr().cast()) };
    }
}
