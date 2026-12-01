use super::KeychainCredentialStore;
use crate::credentials::desktop_scopes::is_macos_desktop_item;
use crate::CredentialStoreError;
use objc2_core_foundation::{CFArray, CFBoolean, CFDictionary, CFRetained, CFString, CFType};
use objc2_security::{
    errSecDecode, errSecItemNotFound, errSecSuccess, kSecAttrAccount, kSecAttrService,
    kSecAttrSynchronizable, kSecClass, kSecClassGenericPassword, kSecMatchLimit, kSecMatchLimitAll,
    kSecReturnAttributes, SecItemCopyMatching,
};
use std::ptr::{self, NonNull};

const INVALID_ATTRIBUTES: CredentialStoreError = CredentialStoreError::Platform {
    status: errSecDecode,
};

/// Delete local Keychain records in the Desktop credential namespace. The caller
/// must hold the Desktop owner leases to prevent concurrent credential writes.
pub fn delete_desktop_credentials() -> Result<(), CredentialStoreError> {
    let scopes = desktop_scopes()?;
    let mut first_error = None;
    for (service, account) in scopes {
        if let Err(error) = KeychainCredentialStore::new(service, account).delete_data() {
            first_error.get_or_insert(error);
        }
    }
    first_error.map_or(Ok(()), Err)
}

fn desktop_scopes() -> Result<Vec<(String, String)>, CredentialStoreError> {
    let sync_false = CFBoolean::new(false);
    let ret_true = CFBoolean::new(true);
    // Custom endpoints have a fingerprint in the service name. Inspect only
    // attributes so these and orphaned account IDs can be found without keys.
    let query: CFRetained<CFDictionary<CFString, CFType>> = unsafe {
        CFDictionary::from_slices(
            &[
                kSecClass,
                kSecAttrSynchronizable,
                kSecReturnAttributes,
                kSecMatchLimit,
            ],
            &[
                kSecClassGenericPassword.as_ref(),
                sync_false.as_ref(),
                ret_true.as_ref(),
                kSecMatchLimitAll.as_ref(),
            ],
        )
    };

    let mut out: *const CFType = ptr::null();
    // The query uses Security's class, synchronization and return-type keys.
    let status = unsafe { SecItemCopyMatching(query.as_opaque(), &mut out) };
    if status == errSecItemNotFound {
        return Ok(Vec::new());
    }
    if status != errSecSuccess {
        return Err(CredentialStoreError::Platform { status });
    }
    let out = NonNull::new(out.cast_mut()).ok_or(INVALID_ATTRIBUTES)?;
    // A successful copy returns one retained object. Match-all returns an array.
    let retained = unsafe { CFRetained::from_raw(out) };
    let array = retained
        .downcast::<CFArray>()
        .map_err(|_| INVALID_ATTRIBUTES)?;
    // Security returns Core Foundation attribute dictionaries in this array.
    let array = unsafe { array.cast_unchecked::<CFType>() };
    let mut scopes = Vec::new();
    for item in array.iter() {
        let attributes = item
            .downcast_ref::<CFDictionary>()
            .ok_or(INVALID_ATTRIBUTES)?;
        // Security's attribute dictionaries have CFString keys and CFType values.
        let attributes = unsafe { attributes.cast_unchecked::<CFString, CFType>() };
        let Some(service) = string_attribute(attributes, unsafe { kSecAttrService }) else {
            continue;
        };
        let Some(account) = string_attribute(attributes, unsafe { kSecAttrAccount }) else {
            continue;
        };
        if is_macos_desktop_item(&service, &account) {
            scopes.push((service, account));
        }
    }
    scopes.sort_unstable();
    scopes.dedup();
    Ok(scopes)
}

fn string_attribute(attributes: &CFDictionary<CFString, CFType>, key: &CFString) -> Option<String> {
    let value = attributes.get(key)?;
    value.downcast_ref::<CFString>().map(ToString::to_string)
}
