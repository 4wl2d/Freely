use crate::store::{create_private_dir, replace_private_file};
use crate::PreferencesError;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;

const OWNER_FILE: &str = "display-share-owner.lock";
const STATE_FILE: &str = "display-share.json";
const MAX_STATE_BYTES: usize = 512;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplayShareMode {
    #[default]
    Inactive,
    Active,
    AwaitingShow,
}

impl DisplayShareMode {
    pub fn is_hidden(self) -> bool {
        self != Self::Inactive
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredMode {
    version: u8,
    mode: DisplayShareMode,
}

/// One live owner reads its saved privacy mode before creating any windows.
/// Native visibility and capture teardown are acknowledged separately.
pub struct DisplayShareStore {
    owner_lock: File,
    state: DisplayShareState,
}

impl DisplayShareStore {
    pub fn open(directory: &Path) -> Result<Self, PreferencesError> {
        let owner_lock = Self::acquire_owner_lock(directory)?;
        Ok(Self {
            owner_lock,
            state: DisplayShareState::load(directory)?,
        })
    }

    /// Exclude other Desktop processes without reading saved display-share state.
    /// Keep the returned file open and retain its path while the lease is held.
    pub fn acquire_owner_lock(directory: &Path) -> Result<File, PreferencesError> {
        create_private_dir(directory)?;
        let owner_path = directory.join(OWNER_FILE);
        check_file_or_missing(&owner_path)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        options.mode(0o600);
        let owner_lock = options
            .open(owner_path)
            .map_err(|_| PreferencesError::StorageUnavailable)?;
        match owner_lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(PreferencesError::SettingsInUse),
            Err(TryLockError::Error(_)) => return Err(PreferencesError::StorageUnavailable),
        }
        Ok(owner_lock)
    }

    /// Refresh after the exact delegated panel and its owned processes exit.
    pub fn reload(&mut self) -> Result<(), PreferencesError> {
        self.state.mode = read_mode(&self.state.directory.join(STATE_FILE))?;
        Ok(())
    }

    pub fn mode(&self) -> DisplayShareMode {
        self.state.mode()
    }

    pub fn begin(&mut self) -> Result<bool, PreferencesError> {
        self.state.begin()
    }

    pub fn unlock(&mut self) -> Result<bool, PreferencesError> {
        self.state.unlock()
    }

    pub fn show(&mut self) -> Result<bool, PreferencesError> {
        self.state.show()
    }
}

/// The display state used by the lease holder, or by its sole authenticated
/// panel while the host retains the lease and delegates all mode writes.
pub struct DisplayShareState {
    directory: PathBuf,
    mode: DisplayShareMode,
}

impl DisplayShareState {
    pub fn load(directory: &Path) -> Result<Self, PreferencesError> {
        Ok(Self {
            directory: directory.to_owned(),
            mode: read_mode(&directory.join(STATE_FILE))?,
        })
    }

    pub fn mode(&self) -> DisplayShareMode {
        self.mode
    }

    pub fn begin(&mut self) -> Result<bool, PreferencesError> {
        self.transition(DisplayShareMode::Inactive, DisplayShareMode::Active)
    }

    pub fn unlock(&mut self) -> Result<bool, PreferencesError> {
        self.transition(DisplayShareMode::Active, DisplayShareMode::AwaitingShow)
    }

    pub fn show(&mut self) -> Result<bool, PreferencesError> {
        self.transition(DisplayShareMode::AwaitingShow, DisplayShareMode::Inactive)
    }

    fn transition(
        &mut self,
        from: DisplayShareMode,
        to: DisplayShareMode,
    ) -> Result<bool, PreferencesError> {
        if self.mode != from {
            return Ok(false);
        }
        let path = self.directory.join(STATE_FILE);
        check_file_or_missing(&path)?;
        let staging = self
            .directory
            .join(format!(".display-share-{}", Uuid::new_v4()));
        let bytes = serde_json::to_vec(&StoredMode {
            version: 1,
            mode: to,
        })
        .map_err(|_| PreferencesError::StorageUnavailable)?;
        replace_private_file(&path, &staging, &bytes)?;
        self.mode = to;
        Ok(true)
    }
}

impl Drop for DisplayShareStore {
    fn drop(&mut self) {
        let _ = self.owner_lock.unlock();
    }
}

fn check_file_or_missing(path: &Path) -> Result<bool, PreferencesError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(PreferencesError::StorageUnavailable),
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Reparse points are unsafe for the persistent owner and visibility files.
        const REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & REPARSE_POINT != 0 {
            return Err(PreferencesError::CorruptConfiguration);
        }
    }
    if !metadata.is_file() || metadata.len() > MAX_STATE_BYTES as u64 {
        return Err(PreferencesError::CorruptConfiguration);
    }
    Ok(true)
}

fn read_mode(path: &Path) -> Result<DisplayShareMode, PreferencesError> {
    if !check_file_or_missing(path)? {
        return Ok(DisplayShareMode::default());
    }
    let file = File::open(path).map_err(|_| PreferencesError::StorageUnavailable)?;
    let mut bytes = Vec::new();
    file.take((MAX_STATE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| PreferencesError::StorageUnavailable)?;
    let state: StoredMode =
        serde_json::from_slice(&bytes).map_err(|_| PreferencesError::CorruptConfiguration)?;
    if bytes.len() > MAX_STATE_BYTES || state.version != 1 {
        return Err(PreferencesError::CorruptConfiguration);
    }
    Ok(state.mode)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn the_lock_survives_owner_restart_and_show_requires_explicit_unlock() {
        let directory = TempDir::new().unwrap();
        {
            let mut first = DisplayShareStore::open(directory.path()).unwrap();
            assert!(!first.mode().is_hidden());
            assert!(matches!(
                DisplayShareStore::open(directory.path()),
                Err(PreferencesError::SettingsInUse)
            ));
            assert_eq!(first.begin(), Ok(true));
            assert_eq!(first.show(), Ok(false));
        }
        {
            let mut second = DisplayShareStore::open(directory.path()).unwrap();
            assert_eq!(second.mode(), DisplayShareMode::Active);
            assert_eq!(second.unlock(), Ok(true));
            assert!(second.mode().is_hidden());
        }
        let mut third = DisplayShareStore::open(directory.path()).unwrap();
        assert_eq!(third.mode(), DisplayShareMode::AwaitingShow);
        assert_eq!(third.show(), Ok(true));
        assert!(!third.mode().is_hidden());
    }

    #[test]
    fn a_host_keeps_its_lease_while_the_delegated_panel_changes_mode() {
        let directory = TempDir::new().unwrap();
        let mut host = DisplayShareStore::open(directory.path()).unwrap();
        {
            let mut panel = DisplayShareState::load(directory.path()).unwrap();
            assert_eq!(panel.begin(), Ok(true));
            assert!(matches!(
                DisplayShareStore::open(directory.path()),
                Err(PreferencesError::SettingsInUse)
            ));
        }
        host.reload().unwrap();
        assert_eq!(host.mode(), DisplayShareMode::Active);
        assert_eq!(host.unlock(), Ok(true));
        let replacement = DisplayShareState::load(directory.path()).unwrap();
        assert_eq!(replacement.mode(), DisplayShareMode::AwaitingShow);
    }

    #[test]
    fn invalid_persistent_state_cannot_be_treated_as_visible() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(STATE_FILE);
        let original = br#"{"version":1,"mode":"unknown"}"#;
        fs::write(&path, original).unwrap();
        assert!(matches!(
            DisplayShareStore::open(directory.path()),
            Err(PreferencesError::CorruptConfiguration)
        ));
        let lease = DisplayShareStore::acquire_owner_lock(directory.path()).unwrap();
        assert!(matches!(
            DisplayShareStore::open(directory.path()),
            Err(PreferencesError::SettingsInUse)
        ));
        drop(lease);
        assert_eq!(fs::read(path).unwrap(), original);
    }
}
