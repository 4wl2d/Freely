//! A single writer stages the next document while readers see the last commit.
//! Readers that authorize work must use the revision from that same read.

use super::DesktopSettings;
use crate::private_file::{
    acquire_lock, create_private_dir, read_configuration, remove_file_if_present,
    replace_private_file, MAXIMUM_CONFIG_BYTES,
};
use crate::PreferencesError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::path::{Path, PathBuf};

pub(crate) const SETTINGS_FILE: &str = "settings.json";
pub(crate) const SETTINGS_STAGING_FILE: &str = ".settings.json.tmp";
const SETTINGS_LOCK_FILE: &str = ".settings.lock";
pub(crate) const WINDOWS_PANEL_POSITION_FILE: &str = "windows-panel-position-v1.json";
pub(crate) const WINDOWS_PANEL_POSITION_STAGING: &str = ".windows-panel-position-v1.tmp";
pub(crate) const WINDOWS_EXPANDED_POSITION_FILE: &str = "windows-expanded-position-v1.json";
pub(crate) const WINDOWS_EXPANDED_POSITION_STAGING: &str = ".windows-expanded-position-v1.tmp";

/// Panel origin in the Windows virtual desktop coordinate space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowsPanelPosition {
    pub x: i32,
    pub y: i32,
}

/// File-backed desktop settings. Acquire the writer first so another process
/// cannot commit between reading a snapshot and applying a single change.
///
/// ```
/// use freely_storage::{DesktopSettingsStore, InterfaceLanguage, PreferencesError};
/// # let directory = tempfile::tempdir().unwrap();
/// let store = DesktopSettingsStore::new(directory.path());
/// let mut writer = store.open_writer()?;
/// let mut settings = store.read_existing()?;
/// settings.interface_language = InterfaceLanguage::Russian;
/// writer.save(&settings)?;
/// # assert_eq!(store.read_existing()?, settings);
/// # Ok::<(), PreferencesError>(())
/// ```
pub struct DesktopSettingsStore {
    directory: PathBuf,
    file_path: PathBuf,
}

impl DesktopSettingsStore {
    pub fn default_directory() -> Result<PathBuf, PreferencesError> {
        dirs::data_local_dir()
            .map(|directory| directory.join("Freely").join("Desktop"))
            .ok_or(PreferencesError::StorageUnavailable)
    }

    /// Opens the Desktop settings path in the supplied data directory.
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        let directory = directory.into();
        let file_path = directory.join(SETTINGS_FILE);
        Self {
            directory,
            file_path,
        }
    }

    pub fn file_path(&self) -> &Path {
        &self.file_path
    }

    /// Save only the requested lock, retaining concurrent changes to other controls.
    pub fn save_panel_position_lock(&self, locked: bool) -> Result<(), PreferencesError> {
        let mut writer = self.open_writer()?;
        let mut settings = self.read_existing()?;
        if settings.preferences.panel.position_locked != locked {
            settings.preferences.panel.position_locked = locked;
            writer.save(&settings)?;
        }
        Ok(())
    }

    pub fn read_windows_panel_position(
        &self,
    ) -> Result<Option<WindowsPanelPosition>, PreferencesError> {
        self.read_position(WINDOWS_PANEL_POSITION_FILE)
    }

    pub fn read_windows_expanded_position(
        &self,
    ) -> Result<Option<WindowsPanelPosition>, PreferencesError> {
        self.read_position(WINDOWS_EXPANDED_POSITION_FILE)
    }

    fn read_position(&self, name: &str) -> Result<Option<WindowsPanelPosition>, PreferencesError> {
        read_configuration(&self.directory.join(name))?
            .map(|bytes| {
                serde_json::from_slice(&bytes).map_err(|_| PreferencesError::CorruptConfiguration)
            })
            .transpose()
    }

    /// The Windows display owner serializes these writes. The separate file
    /// keeps panel movement independent of the meeting's settings revision.
    pub fn save_windows_panel_position(
        &self,
        position: WindowsPanelPosition,
    ) -> Result<(), PreferencesError> {
        self.save_position(
            WINDOWS_PANEL_POSITION_FILE,
            WINDOWS_PANEL_POSITION_STAGING,
            position,
        )
    }

    pub fn save_windows_expanded_position(
        &self,
        position: WindowsPanelPosition,
    ) -> Result<(), PreferencesError> {
        self.save_position(
            WINDOWS_EXPANDED_POSITION_FILE,
            WINDOWS_EXPANDED_POSITION_STAGING,
            position,
        )
    }

    fn save_position(
        &self,
        name: &str,
        staging_name: &str,
        position: WindowsPanelPosition,
    ) -> Result<(), PreferencesError> {
        create_private_dir(&self.directory)?;
        let target = self.directory.join(name);
        crate::private_file::check_file_or_missing(&target, MAXIMUM_CONFIG_BYTES)?;
        let staging = self.directory.join(staging_name);
        remove_file_if_present(&staging)?;
        let data =
            serde_json::to_vec(&position).map_err(|_| PreferencesError::InvalidConfiguration)?;
        replace_private_file(&target, &staging, &data)
    }

    /// Readers may inspect the last committed document while the host writes.
    pub fn read_existing(&self) -> Result<DesktopSettings, PreferencesError> {
        let Some(data) = read_configuration(&self.file_path)? else {
            return Ok(DesktopSettings::default());
        };
        DesktopSettings::parse_document(&data)
    }

    /// Bind a decoded snapshot to the exact committed bytes from the same read.
    pub fn read_with_revision(
        &self,
    ) -> Result<(DesktopSettings, Option<[u8; 32]>), PreferencesError> {
        let Some(data) = read_configuration(&self.file_path)? else {
            return Ok((DesktopSettings::default(), None));
        };
        let settings = DesktopSettings::parse_document(&data)?;
        Ok((settings, Some(Sha256::digest(&data).into())))
    }

    /// Acquire the single writer without blocking. A competing writer returns
    /// [PreferencesError::SettingsInUse]. Dropping the writer releases the lock.
    pub fn open_writer(&self) -> Result<DesktopSettingsWriter<'_>, PreferencesError> {
        create_private_dir(&self.directory)?;
        let lock = acquire_lock(&self.directory.join(SETTINGS_LOCK_FILE), usize::MAX)?;

        let writer = DesktopSettingsWriter {
            store: self,
            staging: self.directory.join(SETTINGS_STAGING_FILE),
            lock,
        };
        // Any staged bytes remaining after the previous writer exited were
        // never published. Keep the complete committed file and discard them.
        remove_file_if_present(&writer.staging)?;
        Ok(writer)
    }
}

pub struct DesktopSettingsWriter<'a> {
    store: &'a DesktopSettingsStore,
    staging: PathBuf,
    lock: File,
}

impl Drop for DesktopSettingsWriter<'_> {
    fn drop(&mut self) {
        // An inherited descriptor can retain the same open-file lock on Unix.
        let _ = self.lock.unlock();
    }
}

impl DesktopSettingsWriter<'_> {
    /// Publish the validated settings and sync their directory on Unix. A
    /// directory sync error can follow a successful rename. Callers managing
    /// vault entries should read back the document while holding the lock and
    /// keep any credential that might still be referenced.
    pub fn save(&mut self, settings: &DesktopSettings) -> Result<(), PreferencesError> {
        settings.validate()?;
        // Check the current document before replacing it so a future version
        // or a damaged configuration stays recoverable.
        self.store.read_existing()?;
        // Some settings writers assign route fields directly. Drop approval
        // before publishing so switching back cannot resurrect a prior grant.
        let mut normalized;
        let settings = if settings.needs_automatic_reset() {
            normalized = settings.clone();
            normalized.disable_automatic_answers();
            &normalized
        } else {
            settings
        };
        let data = serde_json::to_vec_pretty(settings)
            .map_err(|_| PreferencesError::InvalidConfiguration)?;
        if data.len() > MAXIMUM_CONFIG_BYTES {
            return Err(PreferencesError::ProfileTooLarge);
        }
        replace_private_file(&self.store.file_path, &self.staging, &data)?;
        self.sync_directory()
    }

    /// Clear the Desktop settings only after explicit user confirmation.
    pub fn clear_configuration(&mut self) -> Result<(), PreferencesError> {
        remove_file_if_present(&self.store.file_path)?;
        self.sync_directory()
    }

    fn sync_directory(&self) -> Result<(), PreferencesError> {
        #[cfg(unix)]
        File::open(&self.store.directory)
            .and_then(|directory| directory.sync_all())
            .map_err(|_| PreferencesError::StorageUnavailable)?;
        Ok(())
    }
}
