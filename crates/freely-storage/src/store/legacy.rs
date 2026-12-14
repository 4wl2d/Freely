//! One-time copy from the former app. Only a complete import writes the
//! marker. A retry must preserve both the source and newer destination data.

use super::atomic_write_private;
use crate::private_file::{check_directory, check_file_or_missing, create_private_dir, is_link};
use crate::PreferencesError;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::{fs, io};
use uuid::Uuid;

pub struct LegacyDataMigration;

impl LegacyDataMigration {
    pub const MARKER: &'static str = ".legacy-import-complete";

    pub fn copy_if_needed(destination: &Path, legacy: &Path) -> Result<bool, PreferencesError> {
        let marker_path = destination.join(Self::MARKER);
        if check_file_or_missing(&marker_path, usize::MAX)? {
            return Ok(false);
        }
        // A broken legacy directory is different from a first installation.
        // Leave the marker absent so a later attempt can recover its data.
        check_directory(legacy)?;
        create_private_dir(destination)?;
        let mut copied = false;
        for name in ["preferences.json", "Models"] {
            let source = legacy.join(name);
            let target = destination.join(name);
            if target
                .try_exists()
                .map_err(|_| PreferencesError::StorageUnavailable)?
            {
                continue;
            }
            let meta = match fs::symlink_metadata(&source) {
                Ok(meta) if is_link(&meta) => continue,
                Ok(meta) => meta,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => return Err(PreferencesError::StorageUnavailable),
            };
            if !(meta.is_file() && name == "preferences.json" || meta.is_dir() && name == "Models")
            {
                continue;
            }
            let staged = destination.join(format!(".import-{}", Uuid::new_v4()));
            let result = copy_recursive(&source, &staged)
                .and_then(|_| publish_legacy_item(&staged, &target, meta.is_file()));
            match result {
                Ok(published) => {
                    remove_path(&staged)?;
                    copied |= published;
                }
                Err(error) => {
                    let _ = remove_path(&staged);
                    return Err(error);
                }
            }
        }
        atomic_write_private(&marker_path, &[])?;
        Ok(copied)
    }
}

fn publish_legacy_item(
    staged: &Path,
    target: &Path,
    is_file: bool,
) -> Result<bool, PreferencesError> {
    let result = if is_file {
        #[cfg(unix)]
        fs::set_permissions(staged, fs::Permissions::from_mode(0o600))
            .map_err(|_| PreferencesError::StorageUnavailable)?;
        // Link the completed copy without replacing a configuration created while copying.
        fs::hard_link(staged, target)
    } else {
        fs::rename(staged, target)
    };
    match result {
        Ok(()) => Ok(true),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::AlreadyExists | io::ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Ok(false)
        }
        Err(_) => Err(PreferencesError::StorageUnavailable),
    }
}

fn copy_recursive(src: &Path, dst: &Path) -> Result<(), PreferencesError> {
    let meta = fs::symlink_metadata(src).map_err(|_| PreferencesError::StorageUnavailable)?;
    if is_link(&meta) {
        return Ok(());
    }
    if meta.is_dir() {
        fs::create_dir_all(dst).map_err(|_| PreferencesError::StorageUnavailable)?;
        for entry in fs::read_dir(src).map_err(|_| PreferencesError::StorageUnavailable)? {
            let entry = entry.map_err(|_| PreferencesError::StorageUnavailable)?;
            copy_recursive(&entry.path(), &dst.join(entry.file_name()))?;
        }
    } else if meta.is_file() {
        fs::copy(src, dst).map_err(|_| PreferencesError::StorageUnavailable)?;
    }
    Ok(())
}

fn remove_path(path: &Path) -> Result<(), PreferencesError> {
    if !path
        .try_exists()
        .map_err(|_| PreferencesError::StorageUnavailable)?
    {
        return Ok(());
    }
    if path.is_dir() {
        fs::remove_dir_all(path).map_err(|_| PreferencesError::StorageUnavailable)
    } else {
        fs::remove_file(path).map_err(|_| PreferencesError::StorageUnavailable)
    }
}
