use super::{validate_record, OwnerLease};
use crate::chatgpt_subscription::{ChatGptPlanVault, ChatGptPlanVaultError, ChatGptStoredPlan};
use crate::credentials::windows_private::{
    current_user_sid, verify_single_link, wide_path, PrivateDescriptor,
};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::FromRawHandle;
use std::path::{Path, PathBuf};
use std::slice;
use uuid::Uuid;
use windows::core::PCWSTR;
use windows::Win32::{
    Foundation::{LocalFree, GENERIC_READ, GENERIC_WRITE, HLOCAL},
    Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    },
    Storage::FileSystem::{
        CreateFileW, MoveFileExW, CREATE_NEW, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, READ_CONTROL,
    },
};

const MAX_CIPHERTEXT_BYTES: usize = ChatGptStoredPlan::MAXIMUM_RECORD_BYTES * 2;
const ENTROPY_SCOPE: &[u8] = b"Freely/Desktop/ChatGptPlan/v1\0";

/// Current-user DPAPI storage scoped to one Desktop account.
pub struct WindowsChatGptPlanVault {
    record: PathBuf,
    staging: PathBuf,
    user_sid: String,
    entropy: Vec<u8>,
    _owner: OwnerLease,
}

impl WindowsChatGptPlanVault {
    pub fn open(app_data_dir: &Path, account_id: Uuid) -> Result<Self, ChatGptPlanVaultError> {
        let owner = OwnerLease::acquire(app_data_dir, account_id)?;
        let vault = Self {
            record: owner.directory().join(format!("{account_id}.dpapi")),
            staging: owner.directory().join(format!("{account_id}.staging")),
            user_sid: current_user_sid()?,
            entropy: [ENTROPY_SCOPE, account_id.as_bytes()].concat(),
            _owner: owner,
        };
        // Resume only the committed record. A crash before replacing it can
        // leave an encrypted stage, which is never treated as authorization.
        let descriptor = PrivateDescriptor::new(&vault.user_sid, "")?;
        if let Some(stage) = open_record(&vault.staging, &descriptor)? {
            drop(stage);
            fs::remove_file(&vault.staging).map_err(|_| ChatGptPlanVaultError)?;
        }
        Ok(vault)
    }
}

impl ChatGptPlanVault for WindowsChatGptPlanVault {
    fn load(&self) -> Result<Option<Vec<u8>>, ChatGptPlanVaultError> {
        let descriptor = PrivateDescriptor::new(&self.user_sid, "")?;
        let Some(file) = open_record(&self.record, &descriptor)? else {
            return Ok(None);
        };
        let mut ciphertext = Vec::new();
        file.take((MAX_CIPHERTEXT_BYTES + 1) as u64)
            .read_to_end(&mut ciphertext)
            .map_err(|_| ChatGptPlanVaultError)?;
        if ciphertext.is_empty() || ciphertext.len() > MAX_CIPHERTEXT_BYTES {
            return Err(ChatGptPlanVaultError);
        }
        let plaintext = unprotect(&ciphertext, &self.entropy)?;
        let bytes = plaintext.bytes(ChatGptStoredPlan::MAXIMUM_RECORD_BYTES)?;
        validate_record(bytes)?;
        Ok(Some(bytes.to_vec()))
    }

    fn replace(&mut self, record: &[u8]) -> Result<(), ChatGptPlanVaultError> {
        validate_record(record)?;
        let ciphertext = protect(record, &self.entropy)?;
        let bytes = ciphertext.bytes(MAX_CIPHERTEXT_BYTES)?;
        let descriptor = PrivateDescriptor::new(&self.user_sid, "")?;
        // Existing records must have the same private ACL as created records.
        drop(open_record(&self.record, &descriptor)?);

        let stage_name = wide_path(&self.staging)?;
        let record_name = wide_path(&self.record)?;
        let attributes = descriptor.attributes();
        // SAFETY: Both buffers outlive the call. CREATE_NEW will refuse an
        // existing stage rather than writing through it.
        let handle = unsafe {
            CreateFileW(
                PCWSTR(stage_name.as_ptr()),
                GENERIC_WRITE.0,
                FILE_SHARE_READ,
                Some(&attributes),
                CREATE_NEW,
                FILE_FLAG_OPEN_REPARSE_POINT,
                None,
            )
        }
        .map_err(|_| ChatGptPlanVaultError)?;
        let mut stage = StagedRecord {
            path: &self.staging,
            committed: false,
        };
        // SAFETY: CreateFileW returned an owned file handle.
        let mut file = unsafe { File::from_raw_handle(handle.0) };
        file.write_all(bytes).map_err(|_| ChatGptPlanVaultError)?;
        file.sync_all().map_err(|_| ChatGptPlanVaultError)?;
        drop(file);

        // SAFETY: Paths are null-terminated and refer to the same pinned
        // private directory. This operation does not copy across volumes.
        unsafe {
            MoveFileExW(
                PCWSTR(stage_name.as_ptr()),
                PCWSTR(record_name.as_ptr()),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        }
        .map_err(|_| ChatGptPlanVaultError)?;
        stage.committed = true;
        Ok(())
    }
}

struct StagedRecord<'a> {
    path: &'a Path,
    committed: bool,
}

impl Drop for StagedRecord<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(self.path);
        }
    }
}

fn open_record(
    path: &Path,
    descriptor: &PrivateDescriptor,
) -> Result<Option<File>, ChatGptPlanVaultError> {
    let file = match OpenOptions::new()
        .read(true)
        .access_mode(READ_CONTROL.0 | FILE_READ_ATTRIBUTES.0 | GENERIC_READ.0)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(ChatGptPlanVaultError),
    };
    let metadata = file.metadata().map_err(|_| ChatGptPlanVaultError)?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(ChatGptPlanVaultError);
    }
    verify_single_link(&file)?;
    descriptor.validate(&file)?;
    Ok(Some(file))
}

struct DpapiOutput {
    blob: CRYPT_INTEGER_BLOB,
    wipe: bool,
}

impl DpapiOutput {
    fn new(wipe: bool) -> Self {
        Self {
            blob: CRYPT_INTEGER_BLOB::default(),
            wipe,
        }
    }

    fn bytes(&self, maximum: usize) -> Result<&[u8], ChatGptPlanVaultError> {
        let length = self.blob.cbData as usize;
        if self.blob.pbData.is_null() || length == 0 || length > maximum {
            return Err(ChatGptPlanVaultError);
        }
        // SAFETY: DPAPI returns an allocation of cbData bytes and self owns it.
        Ok(unsafe { slice::from_raw_parts(self.blob.pbData, length) })
    }
}

impl Drop for DpapiOutput {
    fn drop(&mut self) {
        if !self.blob.pbData.is_null() {
            if self.wipe {
                for offset in 0..self.blob.cbData as usize {
                    // SAFETY: The plaintext allocation is uniquely owned until LocalFree.
                    unsafe { self.blob.pbData.add(offset).write_volatile(0) };
                }
            }
            // SAFETY: DPAPI's output is allocated with LocalAlloc.
            unsafe { LocalFree(Some(HLOCAL(self.blob.pbData.cast()))) };
        }
    }
}

fn input_blob(bytes: &[u8]) -> Result<CRYPT_INTEGER_BLOB, ChatGptPlanVaultError> {
    Ok(CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(bytes.len()).map_err(|_| ChatGptPlanVaultError)?,
        // These are native input buffers. The DPAPI calls do not mutate them.
        pbData: bytes.as_ptr().cast_mut(),
    })
}

fn protect(plaintext: &[u8], entropy: &[u8]) -> Result<DpapiOutput, ChatGptPlanVaultError> {
    let input = input_blob(plaintext)?;
    let entropy = input_blob(entropy)?;
    let mut output = DpapiOutput::new(false);
    // SAFETY: Input slices and structures stay alive for the native call.
    unsafe {
        CryptProtectData(
            &input,
            PCWSTR::null(),
            Some(&entropy),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output.blob,
        )
    }
    .map_err(|_| ChatGptPlanVaultError)?;
    Ok(output)
}

fn unprotect(ciphertext: &[u8], entropy: &[u8]) -> Result<DpapiOutput, ChatGptPlanVaultError> {
    let input = input_blob(ciphertext)?;
    let entropy = input_blob(entropy)?;
    let mut output = DpapiOutput::new(true);
    // SAFETY: Input slices and structures stay alive for the native call.
    unsafe {
        CryptUnprotectData(
            &input,
            None,
            Some(&entropy),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output.blob,
        )
    }
    .map_err(|_| ChatGptPlanVaultError)?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "native DPAPI with synthetic data in an isolated Windows temp directory"]
    fn dpapi_vault_reopens_and_rejects_cross_account_ciphertext() {
        let base = tempfile::tempdir().unwrap();
        let primary_id = Uuid::new_v4();
        let secondary_id = Uuid::new_v4();
        let mut primary = WindowsChatGptPlanVault::open(base.path(), primary_id).unwrap();
        assert!(primary.load().unwrap().is_none());
        assert!(WindowsChatGptPlanVault::open(base.path(), primary_id).is_err());
        let record = vec![b'x'; 48 * 1_024];
        primary.replace(&record).unwrap();
        let ciphertext = fs::read(&primary.record).unwrap();
        assert_ne!(ciphertext, record);
        drop(primary);

        let mut reopened = WindowsChatGptPlanVault::open(base.path(), primary_id).unwrap();
        assert_eq!(reopened.load().unwrap(), Some(record));
        let mut other = WindowsChatGptPlanVault::open(base.path(), secondary_id).unwrap();
        other.replace(b"synthetic other account").unwrap();
        // Leave the expected private ACL in place so the DPAPI binding is tested.
        fs::write(&other.record, &ciphertext).unwrap();
        assert!(other.load().is_err());
        reopened.replace(b"synthetic updated record").unwrap();
        assert_eq!(
            reopened.load().unwrap().as_deref(),
            Some(b"synthetic updated record".as_slice())
        );
    }
}
