use crate::private_file::{
    acquire_lock, check_file_or_missing, create_private_dir, read_bounded, replace_private_file,
};
use crate::PreferencesError;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::path::{Path, PathBuf};
use uuid::Uuid;

const OWNER_FILE: &str = "display-share-owner.lock";
pub(crate) const STATE_FILE: &str = "display-share.json";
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
        acquire_lock(&directory.join(OWNER_FILE), MAX_STATE_BYTES)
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
        check_file_or_missing(&path, MAX_STATE_BYTES)?;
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

fn read_mode(path: &Path) -> Result<DisplayShareMode, PreferencesError> {
    let Some(bytes) = read_bounded(path, MAX_STATE_BYTES)? else {
        return Ok(DisplayShareMode::default());
    };
    let state: StoredMode =
        serde_json::from_slice(&bytes).map_err(|_| PreferencesError::CorruptConfiguration)?;
    if state.version != 1 {
        return Err(PreferencesError::CorruptConfiguration);
    }
    Ok(state.mode)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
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
