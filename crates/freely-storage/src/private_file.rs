//! Shared filesystem operations for the legacy store, Desktop settings and
//! display-share state. Only a genuinely absent file means "use defaults".

use crate::PreferencesError;
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::path::Path;

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};

pub(crate) const MAXIMUM_CONFIG_BYTES: usize = 4 * 1_024 * 1_024;

/// Read an entry without following links or Windows reparse points.
pub(crate) fn metadata(path: &Path) -> Result<Option<Metadata>, PreferencesError> {
    let metadata = match path.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(PreferencesError::StorageUnavailable),
    };
    if is_link(&metadata) {
        return Err(PreferencesError::StorageUnavailable);
    }
    Ok(Some(metadata))
}

#[cfg(windows)]
pub(crate) fn is_link(metadata: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
pub(crate) fn is_link(metadata: &Metadata) -> bool {
    metadata.is_symlink()
}

pub(crate) fn check_directory(directory: &Path) -> Result<(), PreferencesError> {
    // System prefixes can contain aliases. Check the app-owned directories
    // without imposing a no-links rule on arbitrary parent directories.
    if directory.ends_with("Freely/Desktop") {
        let parent = directory
            .parent()
            .ok_or(PreferencesError::StorageUnavailable)?;
        if metadata(parent)?.is_some_and(|value| !value.is_dir()) {
            return Err(PreferencesError::StorageUnavailable);
        }
    }
    if metadata(directory)?.is_some_and(|value| !value.is_dir()) {
        return Err(PreferencesError::StorageUnavailable);
    }
    Ok(())
}

pub(crate) fn create_private_dir(dir: &Path) -> Result<(), PreferencesError> {
    check_directory(dir)?;
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder
        .create(dir)
        .map_err(|_| PreferencesError::StorageUnavailable)?;
    #[cfg(unix)]
    {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(target_os = "macos")]
        options.custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY);
        options
            .open(dir)
            .and_then(|directory| directory.set_permissions(fs::Permissions::from_mode(0o700)))
            .map_err(|_| PreferencesError::StorageUnavailable)?;
    }
    Ok(())
}

/// A product file may be absent, but a link, directory or special file must
/// never be interpreted as a configuration, lock, or recoverable staging file.
pub(crate) fn check_file_or_missing(path: &Path, maximum: usize) -> Result<bool, PreferencesError> {
    let directory = path.parent().ok_or(PreferencesError::StorageUnavailable)?;
    check_directory(directory)?;
    let Some(metadata) = metadata(path)? else {
        return Ok(false);
    };
    if !metadata.is_file() {
        return Err(PreferencesError::StorageUnavailable);
    }
    if metadata.len() > maximum as u64 {
        return Err(PreferencesError::CorruptConfiguration);
    }
    Ok(true)
}

fn file_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "macos")]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options
}

fn verify_file(file: &File) -> Result<(), PreferencesError> {
    let metadata = file
        .metadata()
        .map_err(|_| PreferencesError::StorageUnavailable)?;
    if !metadata.is_file() || is_link(&metadata) {
        return Err(PreferencesError::StorageUnavailable);
    }
    Ok(())
}

pub(crate) fn open_regular_file(path: &Path) -> Result<File, PreferencesError> {
    let file = file_options()
        .open(path)
        .map_err(|_| PreferencesError::StorageUnavailable)?;
    verify_file(&file)?;
    Ok(file)
}

pub(crate) fn acquire_lock(path: &Path, maximum: usize) -> Result<File, PreferencesError> {
    check_file_or_missing(path, maximum)?;
    let mut options = file_options();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    options.mode(0o600);
    let lock = options
        .open(path)
        .map_err(|_| PreferencesError::StorageUnavailable)?;
    verify_file(&lock)?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(TryLockError::WouldBlock) => Err(PreferencesError::SettingsInUse),
        Err(TryLockError::Error(_)) => Err(PreferencesError::StorageUnavailable),
    }
}

pub(crate) fn read_configuration(path: &Path) -> Result<Option<Vec<u8>>, PreferencesError> {
    read_bounded(path, MAXIMUM_CONFIG_BYTES)
}

pub(crate) fn read_bounded(
    path: &Path,
    maximum: usize,
) -> Result<Option<Vec<u8>>, PreferencesError> {
    if !check_file_or_missing(path, maximum)? {
        return Ok(None);
    }
    let file = open_regular_file(path)?;
    let mut data = Vec::new();
    file.take((maximum as u64).saturating_add(1))
        .read_to_end(&mut data)
        .map_err(|_| PreferencesError::StorageUnavailable)?;
    if data.len() > maximum {
        return Err(PreferencesError::CorruptConfiguration);
    }
    Ok(Some(data))
}

pub(crate) fn replace_private_file(
    target: &Path,
    staging: &Path,
    bytes: &[u8],
) -> Result<(), PreferencesError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options
        .open(staging)
        .map_err(|_| PreferencesError::StorageUnavailable)?;
    let result = (|| {
        #[cfg(unix)]
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        file.write_all(bytes)?;
        file.sync_all()
    })();
    drop(file);
    result
        .and_then(|_| fs::rename(staging, target))
        .map_err(|_| {
            let _ = fs::remove_file(staging);
            PreferencesError::StorageUnavailable
        })
}

pub(crate) fn remove_file_if_present(path: &Path) -> Result<(), PreferencesError> {
    if !check_file_or_missing(path, usize::MAX)? {
        return Ok(());
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(PreferencesError::StorageUnavailable),
    }
}
