use super::{validate_record, OwnerLease};
use crate::chatgpt_subscription::{ChatGptPlanVault, ChatGptPlanVaultError, ChatGptStoredPlan};
use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Path, PathBuf, Prefix};
use std::{ptr, slice};
use uuid::Uuid;
use windows::core::{BOOL, HRESULT, PCWSTR, PWSTR};
use windows::Win32::{
    Foundation::{
        LocalFree, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, GENERIC_READ, GENERIC_WRITE, HANDLE, HLOCAL,
    },
    Security::{
        AclSizeInformation,
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
        },
        Cryptography::{
            CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
        },
        EqualSid, GetAce, GetAclInformation, GetSecurityDescriptorControl,
        GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, GetTokenInformation, TokenUser,
        ACE_HEADER, ACL, ACL_SIZE_INFORMATION, DACL_SECURITY_INFORMATION,
        OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
        SECURITY_MAX_SID_SIZE, SE_DACL_PROTECTED, TOKEN_QUERY, TOKEN_USER,
    },
    Storage::FileSystem::{
        CreateDirectoryW, CreateFileW, GetFileInformationByHandle, MoveFileExW,
        BY_HANDLE_FILE_INFORMATION, CREATE_NEW, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ, FILE_SHARE_WRITE, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        READ_CONTROL,
    },
    System::Threading::{GetCurrentProcess, OpenProcessToken},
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
    let mut information = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: The file remains alive and the information buffer is writable.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut information) }
        .map_err(|_| ChatGptPlanVaultError)?;
    if information.nNumberOfLinks != 1 {
        return Err(ChatGptPlanVaultError);
    }
    descriptor.validate(&file)?;
    Ok(Some(file))
}

pub(crate) fn prepare_private_directory(directory: &Path) -> Result<File, ChatGptPlanVaultError> {
    let parent = directory.parent().ok_or(ChatGptPlanVaultError)?;
    check_local_ancestors(parent, false)?;
    let path = wide_path(directory)?;
    let descriptor = PrivateDescriptor::new(&current_user_sid()?, "OICI")?;
    let attributes = descriptor.attributes();
    // SAFETY: The path and descriptor buffers outlive creation.
    if let Err(error) = unsafe { CreateDirectoryW(PCWSTR(path.as_ptr()), Some(&attributes)) } {
        if error.code() != HRESULT::from_win32(ERROR_ALREADY_EXISTS.0) {
            return Err(ChatGptPlanVaultError);
        }
    }

    open_private_directory(directory, &descriptor)
}

pub(crate) fn verify_private_directory(directory: &Path) -> Result<File, ChatGptPlanVaultError> {
    let parent = directory.parent().ok_or(ChatGptPlanVaultError)?;
    check_local_ancestors(parent, false)?;
    open_private_directory(
        directory,
        &PrivateDescriptor::new(&current_user_sid()?, "OICI")?,
    )
}

fn open_private_directory(
    directory: &Path,
    descriptor: &PrivateDescriptor,
) -> Result<File, ChatGptPlanVaultError> {
    let handle = OpenOptions::new()
        .read(true)
        .access_mode(READ_CONTROL.0 | FILE_READ_ATTRIBUTES.0)
        // Holding this non-inheritable handle without FILE_SHARE_DELETE keeps
        // the checked directory from being renamed during vault ownership.
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).0)
        .open(directory)
        .map_err(|_| ChatGptPlanVaultError)?;
    let metadata = handle.metadata().map_err(|_| ChatGptPlanVaultError)?;
    if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(ChatGptPlanVaultError);
    }
    descriptor.validate(&handle)?;
    Ok(handle)
}

pub(super) fn check_base_before_create(path: &Path) -> Result<(), ChatGptPlanVaultError> {
    check_local_ancestors(path, true)
}

fn check_local_ancestors(path: &Path, allow_missing: bool) -> Result<(), ChatGptPlanVaultError> {
    if !path.is_absolute()
        || !matches!(
            path.components().next(),
            Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        )
        || path.components().any(|part| part == Component::ParentDir)
    {
        return Err(ChatGptPlanVaultError);
    }
    // Check outward from the drive root before walking each next component.
    let ancestors: Vec<_> = path.ancestors().collect();
    for ancestor in ancestors.into_iter().rev() {
        let metadata = match fs::symlink_metadata(ancestor) {
            Ok(metadata) => metadata,
            Err(error) if allow_missing && error.kind() == ErrorKind::NotFound => continue,
            Err(_) => return Err(ChatGptPlanVaultError),
        };
        if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(ChatGptPlanVaultError);
        }
    }
    Ok(())
}

fn wide_path(path: &Path) -> Result<Vec<u16>, ChatGptPlanVaultError> {
    // Canonicalizing the checked parent supplies the long-path form without
    // resolving or following the final component.
    let parent = fs::canonicalize(path.parent().ok_or(ChatGptPlanVaultError)?)
        .map_err(|_| ChatGptPlanVaultError)?;
    let path = parent.join(path.file_name().ok_or(ChatGptPlanVaultError)?);
    let mut units: Vec<_> = path.as_os_str().encode_wide().collect();
    if units.contains(&0) {
        return Err(ChatGptPlanVaultError);
    }
    units.push(0);
    Ok(units)
}

fn current_user_sid() -> Result<String, ChatGptPlanVaultError> {
    let mut handle = HANDLE::default();
    // SAFETY: Uses the current process pseudo-handle and initializes an owned token handle.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut handle) }
        .map_err(|_| ChatGptPlanVaultError)?;
    // SAFETY: OpenProcessToken returned an owned handle.
    let token = unsafe { OwnedHandle::from_raw_handle(handle.0) };
    const SID_WORDS: usize =
        (size_of::<TOKEN_USER>() + SECURITY_MAX_SID_SIZE as usize).div_ceil(size_of::<usize>());
    let mut buffer = [0_usize; SID_WORDS];
    let mut size = 0;
    // SAFETY: The stack buffer is aligned for TOKEN_USER and large enough
    // for the complete SID returned with that structure.
    unsafe {
        GetTokenInformation(
            HANDLE(token.as_raw_handle()),
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            size_of::<[usize; SID_WORDS]>() as u32,
            &mut size,
        )
    }
    .map_err(|_| ChatGptPlanVaultError)?;
    if size < size_of::<TOKEN_USER>() as u32 {
        return Err(ChatGptPlanVaultError);
    }
    // SAFETY: On success, the aligned buffer begins with an initialized TOKEN_USER.
    let user = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
    if user.User.Sid.is_invalid() {
        return Err(ChatGptPlanVaultError);
    }
    let mut sid = PWSTR::null();
    // SAFETY: TokenUser's SID is valid while the output buffer remains live.
    unsafe { ConvertSidToStringSidW(user.User.Sid, &mut sid) }
        .map_err(|_| ChatGptPlanVaultError)?;
    if sid.0.is_null() {
        return Err(ChatGptPlanVaultError);
    }
    let _allocation = LocalAllocation(sid.0.cast());
    // SAFETY: ConvertSidToStringSidW returned a null-terminated allocation.
    unsafe { sid.to_string() }.map_err(|_| ChatGptPlanVaultError)
}

struct LocalAllocation(*mut c_void);

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Callers wrap allocations documented to be freed with LocalFree.
            unsafe { LocalFree(Some(HLOCAL(self.0))) };
        }
    }
}

struct PrivateDescriptor {
    allocation: LocalAllocation,
}

impl PrivateDescriptor {
    fn new(user_sid: &str, inheritable: &str) -> Result<Self, ChatGptPlanVaultError> {
        let descriptor =
            format!("O:{user_sid}D:P(A;{inheritable};FA;;;{user_sid})(A;{inheritable};FA;;;SY)");
        let mut wide: Vec<_> = descriptor.encode_utf16().collect();
        wide.push(0);
        let mut security = PSECURITY_DESCRIPTOR::default();
        // SAFETY: The descriptor string is null-terminated and the output is writable.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(wide.as_ptr()),
                SDDL_REVISION_1,
                &mut security,
                None,
            )
        }
        .map_err(|_| ChatGptPlanVaultError)?;
        if security.is_invalid() {
            return Err(ChatGptPlanVaultError);
        }
        Ok(Self {
            allocation: LocalAllocation(security.0),
        })
    }

    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.allocation.0,
            bInheritHandle: BOOL(0),
        }
    }

    fn validate(&self, file: &File) -> Result<(), ChatGptPlanVaultError> {
        let expected = PSECURITY_DESCRIPTOR(self.allocation.0);
        let mut expected_owner = PSID::default();
        let mut defaulted = BOOL(0);
        let mut present = BOOL(0);
        let mut expected_dacl = ptr::null_mut();
        // SAFETY: All pointers point to live outputs or the owned descriptor.
        unsafe {
            GetSecurityDescriptorOwner(expected, &mut expected_owner, &mut defaulted).and_then(
                |_| {
                    GetSecurityDescriptorDacl(
                        expected,
                        &mut present,
                        &mut expected_dacl,
                        &mut defaulted,
                    )
                },
            )
        }
        .map_err(|_| ChatGptPlanVaultError)?;
        if !present.as_bool() {
            return Err(ChatGptPlanVaultError);
        }

        let mut actual = PSECURITY_DESCRIPTOR::default();
        let mut owner = PSID::default();
        let mut dacl = ptr::null_mut();
        // SAFETY: The file handle and output pointers remain valid through this call.
        let status = unsafe {
            GetSecurityInfo(
                HANDLE(file.as_raw_handle()),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                Some(&mut owner),
                None,
                Some(&mut dacl),
                None,
                Some(&mut actual),
            )
        };
        if status != ERROR_SUCCESS || actual.is_invalid() {
            return Err(ChatGptPlanVaultError);
        }
        let _allocation = LocalAllocation(actual.0);
        if owner.is_invalid() || expected_owner.is_invalid() {
            return Err(ChatGptPlanVaultError);
        }
        let mut control = 0;
        let mut revision = 0;
        // SAFETY: On success GetSecurityInfo returns owner and ACL pointers
        // borrowed from the actual descriptor, kept alive by the allocation.
        unsafe {
            GetSecurityDescriptorControl(actual, &mut control, &mut revision)
                .and_then(|_| EqualSid(owner, expected_owner))
        }
        .map_err(|_| ChatGptPlanVaultError)?;
        if control & SE_DACL_PROTECTED.0 == 0 || ace_bytes(dacl)? != ace_bytes(expected_dacl)? {
            return Err(ChatGptPlanVaultError);
        }
        Ok(())
    }
}

fn ace_bytes(acl: *const ACL) -> Result<Vec<Vec<u8>>, ChatGptPlanVaultError> {
    if acl.is_null() {
        return Err(ChatGptPlanVaultError);
    }
    let mut information = ACL_SIZE_INFORMATION::default();
    // SAFETY: The caller keeps the native descriptor backing this ACL alive.
    unsafe {
        GetAclInformation(
            acl,
            ptr::from_mut(&mut information).cast(),
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    }
    .map_err(|_| ChatGptPlanVaultError)?;
    if information.AceCount != 2 {
        return Err(ChatGptPlanVaultError);
    }
    let mut aces = Vec::new();
    for index in 0..information.AceCount {
        let mut ace = ptr::null_mut();
        // SAFETY: Index is within the validated ACL's ACE count.
        unsafe { GetAce(acl, index, &mut ace) }.map_err(|_| ChatGptPlanVaultError)?;
        let offset = (ace as usize)
            .checked_sub(acl as usize)
            .ok_or(ChatGptPlanVaultError)?;
        let remaining = (information.AclBytesInUse as usize)
            .checked_sub(offset)
            .ok_or(ChatGptPlanVaultError)?;
        if ace.is_null() || remaining < size_of::<ACE_HEADER>() {
            return Err(ChatGptPlanVaultError);
        }
        // SAFETY: GetAce initialized the ACE header and the offset is within the ACL.
        let length = unsafe { (*ace.cast::<ACE_HEADER>()).AceSize } as usize;
        if length < size_of::<ACE_HEADER>() || length > remaining {
            return Err(ChatGptPlanVaultError);
        }
        // SAFETY: The range is contained in the ACL owned by the caller.
        aces.push(unsafe { slice::from_raw_parts(ace.cast::<u8>(), length) }.to_vec());
    }
    aces.sort_unstable();
    Ok(aces)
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
