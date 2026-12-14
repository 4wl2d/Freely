//! Protected Windows files shared by desktop credentials and CLI workspaces.
//! Each caller chooses the ACL for its role. Keep the DACL construction, SID
//! allocation and path checks independent from provider- and vault-specific errors.

use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Path, Prefix};
use std::{ptr, slice};
use windows::core::{BOOL, HRESULT, PCWSTR, PWSTR};
use windows::Win32::{
    Foundation::{LocalFree, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, HANDLE, HLOCAL},
    Security::{
        AclSizeInformation,
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
        },
        EqualSid, GetAce, GetAclInformation, GetSecurityDescriptorControl,
        GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, GetTokenInformation, TokenUser,
        ACE_HEADER, ACL, ACL_SIZE_INFORMATION, DACL_SECURITY_INFORMATION,
        OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
        SECURITY_MAX_SID_SIZE, SE_DACL_PROTECTED, TOKEN_QUERY, TOKEN_USER,
    },
    Storage::FileSystem::{
        CreateDirectoryW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, READ_CONTROL,
    },
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

#[derive(Debug)]
pub(crate) struct PrivateFileError;

/// Only open the file for attributes. Its contents belong to the CLI.
pub(crate) fn verify_unshared_file(path: &Path) -> Result<(), PrivateFileError> {
    let file = OpenOptions::new()
        .read(true)
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
        .map_err(|_| PrivateFileError)?;
    verify_single_link(&file)
}

pub(crate) fn verify_single_link(file: &File) -> Result<(), PrivateFileError> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: The borrowed handle and writable buffer stay valid for this call.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(|_| PrivateFileError)?;
    if info.nNumberOfLinks != 1 || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(PrivateFileError);
    }
    Ok(())
}

/// Request workspaces use a user-only ACL and must be newly created.
/// A preexisting directory is always an error.
pub(crate) fn create_temporary_directory(directory: &Path) -> Result<(), PrivateFileError> {
    let sid = current_user_sid()?;
    let descriptor = PrivateDescriptor::parse(&format!("D:P(A;OICI;FA;;;{sid})"))?;
    let attributes = descriptor.attributes();
    let path = wide_path(directory)?;
    // SAFETY: The path and descriptor buffers live through directory creation.
    unsafe { CreateDirectoryW(PCWSTR(path.as_ptr()), Some(&attributes)) }
        .map_err(|_| PrivateFileError)
}

pub(crate) fn prepare_private_directory(directory: &Path) -> Result<File, PrivateFileError> {
    let parent = directory.parent().ok_or(PrivateFileError)?;
    check_local_ancestors(parent, false)?;
    let path = wide_path(directory)?;
    let descriptor = PrivateDescriptor::new(&current_user_sid()?, "OICI")?;
    let attributes = descriptor.attributes();
    // SAFETY: The path and descriptor buffers outlive creation.
    if let Err(error) = unsafe { CreateDirectoryW(PCWSTR(path.as_ptr()), Some(&attributes)) } {
        if error.code() != HRESULT::from_win32(ERROR_ALREADY_EXISTS.0) {
            return Err(PrivateFileError);
        }
    }

    open_private_directory(directory, &descriptor)
}

pub(crate) fn verify_private_directory(directory: &Path) -> Result<File, PrivateFileError> {
    let parent = directory.parent().ok_or(PrivateFileError)?;
    check_local_ancestors(parent, false)?;
    open_private_directory(
        directory,
        &PrivateDescriptor::new(&current_user_sid()?, "OICI")?,
    )
}

fn open_private_directory(
    directory: &Path,
    descriptor: &PrivateDescriptor,
) -> Result<File, PrivateFileError> {
    let handle = OpenOptions::new()
        .read(true)
        .access_mode(READ_CONTROL.0 | FILE_READ_ATTRIBUTES.0)
        // Holding this non-inheritable handle without FILE_SHARE_DELETE keeps
        // the checked directory from being renamed during vault ownership.
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).0)
        .open(directory)
        .map_err(|_| PrivateFileError)?;
    let metadata = handle.metadata().map_err(|_| PrivateFileError)?;
    if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(PrivateFileError);
    }
    descriptor.validate(&handle)?;
    Ok(handle)
}

pub(crate) fn check_base_before_create(path: &Path) -> Result<(), PrivateFileError> {
    check_local_ancestors(path, true)
}

fn check_local_ancestors(path: &Path, allow_missing: bool) -> Result<(), PrivateFileError> {
    if !path.is_absolute()
        || !matches!(
            path.components().next(),
            Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        )
        || path.components().any(|part| part == Component::ParentDir)
    {
        return Err(PrivateFileError);
    }
    // Check outward from the drive root before walking each next component.
    let ancestors: Vec<_> = path.ancestors().collect();
    for ancestor in ancestors.into_iter().rev() {
        let metadata = match fs::symlink_metadata(ancestor) {
            Ok(metadata) => metadata,
            Err(error) if allow_missing && error.kind() == ErrorKind::NotFound => continue,
            Err(_) => return Err(PrivateFileError),
        };
        if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(PrivateFileError);
        }
    }
    Ok(())
}

pub(crate) fn wide_path(path: &Path) -> Result<Vec<u16>, PrivateFileError> {
    // Canonicalizing the checked parent supplies the long-path form without
    // resolving or following the final component.
    let parent =
        fs::canonicalize(path.parent().ok_or(PrivateFileError)?).map_err(|_| PrivateFileError)?;
    let path = parent.join(path.file_name().ok_or(PrivateFileError)?);
    let mut units: Vec<_> = path.as_os_str().encode_wide().collect();
    if units.contains(&0) {
        return Err(PrivateFileError);
    }
    units.push(0);
    Ok(units)
}

pub(crate) fn current_user_sid() -> Result<String, PrivateFileError> {
    let mut handle = HANDLE::default();
    // SAFETY: Uses the current process pseudo-handle and initializes an owned token handle.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut handle) }
        .map_err(|_| PrivateFileError)?;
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
    .map_err(|_| PrivateFileError)?;
    if size < size_of::<TOKEN_USER>() as u32 {
        return Err(PrivateFileError);
    }
    // SAFETY: On success, the aligned buffer begins with an initialized TOKEN_USER.
    let user = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
    if user.User.Sid.is_invalid() {
        return Err(PrivateFileError);
    }
    let mut sid = PWSTR::null();
    // SAFETY: TokenUser's SID is valid while the output buffer remains live.
    unsafe { ConvertSidToStringSidW(user.User.Sid, &mut sid) }.map_err(|_| PrivateFileError)?;
    if sid.0.is_null() {
        return Err(PrivateFileError);
    }
    let _allocation = LocalAllocation(sid.0.cast());
    // SAFETY: ConvertSidToStringSidW returned a null-terminated allocation.
    unsafe { sid.to_string() }.map_err(|_| PrivateFileError)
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

pub(crate) struct PrivateDescriptor {
    allocation: LocalAllocation,
}

impl PrivateDescriptor {
    pub(crate) fn new(user_sid: &str, inheritable: &str) -> Result<Self, PrivateFileError> {
        let descriptor =
            format!("O:{user_sid}D:P(A;{inheritable};FA;;;{user_sid})(A;{inheritable};FA;;;SY)");
        Self::parse(&descriptor)
    }

    fn parse(descriptor: &str) -> Result<Self, PrivateFileError> {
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
        .map_err(|_| PrivateFileError)?;
        if security.is_invalid() {
            return Err(PrivateFileError);
        }
        Ok(Self {
            allocation: LocalAllocation(security.0),
        })
    }

    pub(crate) fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.allocation.0,
            bInheritHandle: BOOL(0),
        }
    }

    pub(crate) fn validate(&self, file: &File) -> Result<(), PrivateFileError> {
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
        .map_err(|_| PrivateFileError)?;
        if !present.as_bool() {
            return Err(PrivateFileError);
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
            return Err(PrivateFileError);
        }
        let _allocation = LocalAllocation(actual.0);
        if owner.is_invalid() || expected_owner.is_invalid() {
            return Err(PrivateFileError);
        }
        let mut control = 0;
        let mut revision = 0;
        // SAFETY: On success GetSecurityInfo returns owner and ACL pointers
        // borrowed from the actual descriptor, kept alive by the allocation.
        unsafe {
            GetSecurityDescriptorControl(actual, &mut control, &mut revision)
                .and_then(|_| EqualSid(owner, expected_owner))
        }
        .map_err(|_| PrivateFileError)?;
        if control & SE_DACL_PROTECTED.0 == 0 || ace_bytes(dacl)? != ace_bytes(expected_dacl)? {
            return Err(PrivateFileError);
        }
        Ok(())
    }
}

fn ace_bytes(acl: *const ACL) -> Result<Vec<Vec<u8>>, PrivateFileError> {
    if acl.is_null() {
        return Err(PrivateFileError);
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
    .map_err(|_| PrivateFileError)?;
    if information.AceCount != 2 {
        return Err(PrivateFileError);
    }
    let mut aces = Vec::new();
    for index in 0..information.AceCount {
        let mut ace = ptr::null_mut();
        // SAFETY: Index is within the validated ACL's ACE count.
        unsafe { GetAce(acl, index, &mut ace) }.map_err(|_| PrivateFileError)?;
        let offset = (ace as usize)
            .checked_sub(acl as usize)
            .ok_or(PrivateFileError)?;
        let remaining = (information.AclBytesInUse as usize)
            .checked_sub(offset)
            .ok_or(PrivateFileError)?;
        if ace.is_null() || remaining < size_of::<ACE_HEADER>() {
            return Err(PrivateFileError);
        }
        // SAFETY: GetAce initialized the ACE header and the offset is within the ACL.
        let length = unsafe { (*ace.cast::<ACE_HEADER>()).AceSize } as usize;
        if length < size_of::<ACE_HEADER>() || length > remaining {
            return Err(PrivateFileError);
        }
        // SAFETY: The range is contained in the ACL owned by the caller.
        aces.push(unsafe { slice::from_raw_parts(ace.cast::<u8>(), length) }.to_vec());
    }
    aces.sort_unstable();
    Ok(aces)
}
