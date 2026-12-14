//! File operations for the cleanup plan. macOS pins the directory and file
//! identities. Other targets recheck parent types before every removal.

#[cfg(target_os = "macos")]
use super::macos;
use super::{Entry, EntryKind};
use crate::PreferencesError;
use std::ffi::OsString;
#[cfg(not(target_os = "macos"))]
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path};

fn cleanup_parent(root: &Path) -> Result<&Path, PreferencesError> {
    let parent = root.parent().ok_or(PreferencesError::StorageUnavailable)?;
    if !root.is_absolute()
        || root
            .components()
            .any(|component| component == Component::ParentDir)
        || root.file_name().and_then(|name| name.to_str()) != Some("Desktop")
        || parent.file_name().and_then(|name| name.to_str()) != Some("Freely")
    {
        return Err(PreferencesError::StorageUnavailable);
    }
    Ok(parent)
}

#[cfg(not(target_os = "macos"))]
fn parents_present(root: &Path, path: &Path) -> Result<bool, PreferencesError> {
    let relative = path
        .strip_prefix(root)
        .ok()
        .and_then(Path::parent)
        .ok_or(PreferencesError::StorageUnavailable)?;
    let mut directory = root.to_path_buf();
    for component in relative.components() {
        directory.push(component.as_os_str());
        if !is_directory(path_metadata(&directory)?)? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) struct CleanupRoot<'a> {
    pub(super) path: &'a Path,
    #[cfg(target_os = "macos")]
    anchored: macos::Root,
}

impl<'a> CleanupRoot<'a> {
    pub(super) fn open(path: &'a Path) -> Result<Option<Self>, PreferencesError> {
        let parent = cleanup_parent(path)?;
        #[cfg(target_os = "macos")]
        {
            Ok(macos::Root::open(parent)
                .map_err(|_| PreferencesError::StorageUnavailable)?
                .map(|anchored| Self { path, anchored }))
        }
        #[cfg(not(target_os = "macos"))]
        {
            let present =
                is_directory(path_metadata(parent)?)? && is_directory(path_metadata(path)?)?;
            Ok(present.then_some(Self { path }))
        }
    }

    #[cfg(target_os = "macos")]
    fn relative<'p>(&self, path: &'p Path) -> Result<&'p Path, PreferencesError> {
        path.strip_prefix(self.path)
            .map_err(|_| PreferencesError::StorageUnavailable)
    }

    pub(super) fn metadata(&self, path: &Path) -> Result<Option<Entry>, PreferencesError> {
        #[cfg(target_os = "macos")]
        {
            self.anchored
                .metadata(self.relative(path)?)
                .map_err(|_| PreferencesError::StorageUnavailable)
        }
        #[cfg(not(target_os = "macos"))]
        {
            path_metadata(path)
        }
    }

    pub(super) fn is_directory(&self, path: &Path) -> Result<bool, PreferencesError> {
        is_directory(self.metadata(path)?)
    }

    pub(super) fn read_names(&self, path: &Path) -> Result<Vec<OsString>, PreferencesError> {
        #[cfg(target_os = "macos")]
        {
            self.anchored
                .read_names(self.relative(path)?)
                .map_err(|_| PreferencesError::StorageUnavailable)
        }
        #[cfg(not(target_os = "macos"))]
        {
            fs::read_dir(path)
                .map_err(|_| PreferencesError::StorageUnavailable)?
                .map(|entry| {
                    entry
                        .map(|entry| entry.file_name())
                        .map_err(|_| PreferencesError::StorageUnavailable)
                })
                .collect()
        }
    }

    pub(super) fn read_prefix(
        &self,
        path: &Path,
        entry: Entry,
        limit: usize,
    ) -> Result<Vec<u8>, PreferencesError> {
        #[cfg(target_os = "macos")]
        let file = self
            .anchored
            .open_file(self.relative(path)?, entry)
            .map_err(|_| PreferencesError::StorageUnavailable)?;
        #[cfg(not(target_os = "macos"))]
        let file = {
            let _ = entry;
            crate::private_file::open_regular_file(path)?
        };
        let mut bytes = Vec::new();
        file.take(limit as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| PreferencesError::StorageUnavailable)?;
        Ok(bytes)
    }

    pub(super) fn remove(&self, path: &Path, entry: Entry) -> Result<(), PreferencesError> {
        #[cfg(target_os = "macos")]
        let result = self.anchored.remove(self.relative(path)?, entry);
        #[cfg(not(target_os = "macos"))]
        let result = {
            let parent = cleanup_parent(self.path)?;
            if !is_directory(path_metadata(parent)?)?
                || !is_directory(path_metadata(self.path)?)?
                || !parents_present(self.path, path)?
            {
                return Ok(());
            }
            match entry.kind {
                EntryKind::File => fs::remove_file(path),
                EntryKind::Directory => fs::remove_dir(path),
            }
        };
        match result {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error)
                if entry.kind == EntryKind::Directory
                    && error.kind() == io::ErrorKind::DirectoryNotEmpty =>
            {
                // A child export is kept in place with its original ancestors.
                Ok(())
            }
            Err(_) => Err(PreferencesError::StorageUnavailable),
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn path_metadata(path: &Path) -> Result<Option<Entry>, PreferencesError> {
    let Some(metadata) = crate::private_file::metadata(path)? else {
        return Ok(None);
    };
    let kind = if metadata.is_file() {
        EntryKind::File
    } else if metadata.is_dir() {
        EntryKind::Directory
    } else {
        return Err(PreferencesError::StorageUnavailable);
    };
    Ok(Some(Entry {
        kind,
        len: metadata.len(),
    }))
}

fn is_directory(entry: Option<Entry>) -> Result<bool, PreferencesError> {
    let Some(entry) = entry else {
        return Ok(false);
    };
    if entry.kind != EntryKind::Directory {
        return Err(PreferencesError::StorageUnavailable);
    }
    Ok(true)
}
