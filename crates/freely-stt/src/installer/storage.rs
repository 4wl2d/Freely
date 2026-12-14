//! Cross-process coordination and filesystem checks for the model cache.
//! Resume files receive stricter checks because the downloader can write to them.

use super::{ModelInstallError, ModelManifest};
use std::collections::HashSet;
use std::fs::{self, File, Metadata, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub(super) enum LockMode {
    Shared,
    Exclusive,
}

pub(super) struct InstallationLock(File);

impl Drop for InstallationLock {
    fn drop(&mut self) {
        // A concurrent fork can keep the same open-file description alive
        // until exec, even with CLOEXEC. Release the lock at the owner boundary.
        let _ = self.0.unlock();
    }
}

/// Keep the existing flock-compatible lock file on macOS. Windows uses LockFileEx.
pub(super) fn installation_lock(
    root: &Path,
    mode: LockMode,
) -> Result<InstallationLock, ModelInstallError> {
    let handle = nofollow_options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join(".install.lock"))
        .map_err(|_| ModelInstallError::StorageUnavailable)?;
    regular_file_metadata(&handle)?;
    let result = match mode {
        LockMode::Exclusive => handle.try_lock(),
        LockMode::Shared => handle.try_lock_shared(),
    };
    result.map_err(|error| match error {
        TryLockError::WouldBlock => ModelInstallError::Busy,
        TryLockError::Error(_) => ModelInstallError::StorageUnavailable,
    })?;
    Ok(InstallationLock(handle))
}

pub(super) fn remove_interrupted_staging(root: &Path) -> Result<(), ModelInstallError> {
    for entry in fs::read_dir(root).map_err(|_| ModelInstallError::StorageUnavailable)? {
        let entry = entry.map_err(|_| ModelInstallError::StorageUnavailable)?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str
            .strip_prefix(".install-")
            .is_some_and(|id| Uuid::parse_str(id).is_ok())
            && existing_directory(&entry.path())?
        {
            fs::remove_dir_all(entry.path()).map_err(|_| ModelInstallError::StorageUnavailable)?;
        }
    }
    Ok(())
}

pub(super) fn nofollow_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options
}

fn is_link(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

pub(super) fn regular_file_metadata(handle: &File) -> Result<Metadata, ModelInstallError> {
    let metadata = handle
        .metadata()
        .map_err(|_| ModelInstallError::UnsafeFile)?;
    if !metadata.is_file() || is_link(&metadata) {
        return Err(ModelInstallError::UnsafeFile);
    }
    Ok(metadata)
}

pub(super) fn resume_file_metadata(handle: &File) -> Result<Metadata, ModelInstallError> {
    let metadata = regular_file_metadata(handle)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(ModelInstallError::UnsafeFile);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the File owns the borrowed handle for the entire call and
        // the output points to a writable BY_HANDLE_FILE_INFORMATION.
        let valid = unsafe { GetFileInformationByHandle(handle.as_raw_handle(), &mut info) };
        if valid == 0 || info.nNumberOfLinks != 1 {
            return Err(ModelInstallError::UnsafeFile);
        }
    }
    Ok(metadata)
}

pub(super) fn resume_file_size(path: &Path, expected_size: u64) -> Result<u64, ModelInstallError> {
    let handle = match nofollow_options().read(true).open(path) {
        Ok(handle) => handle,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(0),
        Err(_) => return Err(ModelInstallError::UnsafeFile),
    };
    let size = resume_file_metadata(&handle)?.len();
    if size <= expected_size {
        return Ok(size);
    }
    drop(handle);
    fs::remove_file(path).map_err(|_| ModelInstallError::StorageUnavailable)?;
    Ok(0)
}

pub(super) fn existing_directory(path: &Path) -> Result<bool, ModelInstallError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !is_link(&metadata) => Ok(true),
        Ok(_) => Err(ModelInstallError::UnsafeFile),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(_) => Err(ModelInstallError::StorageUnavailable),
    }
}

pub(super) fn validate_resumable_stage(
    stage: &Path,
    manifest: &ModelManifest,
) -> Result<(), ModelInstallError> {
    let files: HashSet<PathBuf> = manifest
        .files
        .iter()
        .map(|file| stage.join(&file.path))
        .collect();
    let directories: HashSet<&Path> = files
        .iter()
        .flat_map(|file| file.ancestors().skip(1).take_while(|path| *path != stage))
        .collect();
    let mut pending = vec![stage.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory).map_err(|_| ModelInstallError::StorageUnavailable)? {
            let entry = entry.map_err(|_| ModelInstallError::StorageUnavailable)?;
            let path = entry.path();
            let metadata =
                fs::symlink_metadata(&path).map_err(|_| ModelInstallError::StorageUnavailable)?;
            if is_link(&metadata) {
                return Err(ModelInstallError::UnsafeFile);
            }
            if metadata.is_dir() && directories.contains(path.as_path()) {
                pending.push(path);
            } else if !metadata.is_file() || !files.contains(&path) {
                return Err(ModelInstallError::UnsafeFile);
            }
        }
    }
    Ok(())
}

pub(super) fn check_model_file_parents(
    root: &Path,
    file_path: &str,
    create_missing: bool,
) -> Result<(), ModelInstallError> {
    if !existing_directory(root)? {
        return Err(ModelInstallError::UnsafeFile);
    }
    let Some((parents, _)) = file_path.rsplit_once('/') else {
        return Ok(());
    };
    let mut directory = root.to_path_buf();
    for component in parents.split('/') {
        directory.push(component);
        if !existing_directory(&directory)? {
            if !create_missing {
                return Err(ModelInstallError::UnsafeFile);
            }
            fs::create_dir(&directory).map_err(|_| ModelInstallError::StorageUnavailable)?;
        }
    }
    Ok(())
}

pub(super) fn default_disk_capacity(path: &Path) -> Result<u64, ModelInstallError> {
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let cpath = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| ModelInstallError::StorageUnavailable)?;
        let mut stats = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
        // SAFETY: cpath is NUL-terminated and stats owns the output storage.
        if unsafe { libc::statvfs(cpath.as_ptr(), stats.as_mut_ptr()) } != 0 {
            return Err(ModelInstallError::StorageUnavailable);
        }
        // SAFETY: statvfs initializes the structure on success.
        let stats = unsafe { stats.assume_init() };
        // libc uses different integer widths for block counts and sizes across Unix targets.
        let bytes = u128::from(stats.f_bavail) * u128::from(stats.f_frsize);
        Ok(u64::try_from(bytes).unwrap_or(u64::MAX))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let mut path: Vec<u16> = path.as_os_str().encode_wide().collect();
        if path.contains(&0) {
            return Err(ModelInstallError::StorageUnavailable);
        }
        path.push(0);
        let mut available = 0;
        // SAFETY: path is NUL-terminated, available is writable, and the
        // two unused output arguments are optional.
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                path.as_ptr(),
                &mut available,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(ModelInstallError::StorageUnavailable);
        }
        Ok(available)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Err(ModelInstallError::StorageUnavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(unix, windows))]
    #[test]
    fn capacity_probe_reads_the_cache_volume_and_rejects_an_invalid_path() {
        let root = tempfile::tempdir().unwrap();
        default_disk_capacity(root.path()).expect("read free space on the fixture volume");
        assert_eq!(
            default_disk_capacity(&root.path().join("invalid\0path")),
            Err(ModelInstallError::StorageUnavailable),
        );
    }

    #[cfg(unix)]
    #[test]
    fn dropping_a_lock_releases_it_even_when_a_child_inherited_the_descriptor() {
        let root = tempfile::tempdir().unwrap();
        let lock = installation_lock(root.path(), LockMode::Exclusive).unwrap();
        // A concurrent fork inherits the same open-file description until exec
        // closes its CLOEXEC descriptor. A duplicate models the inheritance until then.
        let inherited = lock.0.try_clone().unwrap();
        drop(lock);
        assert!(installation_lock(root.path(), LockMode::Exclusive).is_ok());
        drop(inherited);
    }
}
