//! Legacy Swift preferences and local text import. The Desktop application
//! reads its own document through [crate::DesktopSettingsStore].

mod legacy;
pub use legacy::LegacyDataMigration;

use crate::preferences::{AppPreferences, PreferencesError, CURRENT_SCHEMA_VERSION};
use crate::private_file::{
    create_private_dir, read_configuration, remove_file_if_present, replace_private_file,
    MAXIMUM_CONFIG_BYTES,
};
use serde::Deserialize;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub const MAXIMUM_IMPORT_BYTES: usize = 131_072;

pub struct PreferencesStore {
    directory: PathBuf,
    file_path: PathBuf,
    state: LoadState,
}

enum LoadState {
    Unloaded,
    Ready,
    RequiresReset,
}

impl PreferencesStore {
    pub fn default_directory() -> PathBuf {
        #[cfg(target_os = "macos")]
        {
            if let Some(home) = dirs::home_dir() {
                return home.join("Library/Application Support/Freely");
            }
        }
        #[cfg(target_os = "windows")]
        {
            if let Some(local) = dirs::data_local_dir() {
                return local.join("Freely");
            }
        }
        dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Freely")
    }

    pub fn new(directory: impl Into<PathBuf>) -> Self {
        let directory = directory.into();
        let file_path = directory.join("preferences.json");
        Self {
            directory,
            file_path,
            state: LoadState::Unloaded,
        }
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn file_path(&self) -> &Path {
        &self.file_path
    }

    pub fn load(&mut self) -> Result<AppPreferences, PreferencesError> {
        let result = self.read_with_legacy_migration();
        self.state = if result.is_ok() {
            LoadState::Ready
        } else {
            LoadState::RequiresReset
        };
        result
    }

    fn read_with_legacy_migration(&self) -> Result<AppPreferences, PreferencesError> {
        let default_dir = Self::default_directory();
        if self.directory == default_dir {
            if let Some(parent) = self.directory.parent() {
                let legacy = parent.join("MeetingCopilot");
                let _ = LegacyDataMigration::copy_if_needed(&self.directory, &legacy)?;
            }
        }
        self.read_existing()
    }

    /// Read the current configuration without running migration or writing to the store.
    pub fn read_existing(&self) -> Result<AppPreferences, PreferencesError> {
        let Some(data) = read_configuration(&self.file_path)? else {
            return Ok(AppPreferences::default());
        };

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Header {
            schema_version: u32,
        }
        let header: Header =
            serde_json::from_slice(&data).map_err(|_| PreferencesError::CorruptConfiguration)?;
        if !(1..=CURRENT_SCHEMA_VERSION).contains(&header.schema_version) {
            return Err(PreferencesError::UnsupportedVersion(header.schema_version));
        }
        let prefs: AppPreferences =
            serde_json::from_slice(&data).map_err(|_| PreferencesError::CorruptConfiguration)?;
        prefs.validated()
    }

    pub fn save(&mut self, preferences: &AppPreferences) -> Result<(), PreferencesError> {
        match self.state {
            LoadState::Unloaded => {
                self.load()?;
            }
            LoadState::Ready => {
                // A different app version can replace the file after we load it.
                self.read_existing()?;
            }
            LoadState::RequiresReset => return Err(PreferencesError::CorruptConfiguration),
        }
        preferences.validate_legacy()?;
        let data = serde_json::to_vec_pretty(preferences)
            .map_err(|_| PreferencesError::InvalidConfiguration)?;
        if data.len() > MAXIMUM_CONFIG_BYTES {
            return Err(PreferencesError::ProfileTooLarge);
        }
        create_private_dir(&self.directory)?;
        atomic_write_private(&self.file_path, &data)?;
        Ok(())
    }

    pub fn clear_configuration(&mut self) -> Result<(), PreferencesError> {
        remove_file_if_present(&self.file_path)?;
        self.state = LoadState::Ready;
        Ok(())
    }
}

pub struct ProfileTextImporter;

impl ProfileTextImporter {
    /// Reads a derivative into memory and never moves, rewrites or deletes the selected source file.
    pub fn read(path: &Path) -> Result<String, PreferencesError> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase());
        if !matches!(ext.as_deref(), Some("txt" | "md" | "markdown")) {
            return Err(PreferencesError::UnsupportedImport);
        }
        let metadata =
            fs::symlink_metadata(path).map_err(|_| PreferencesError::StorageUnavailable)?;
        if !metadata.is_file() || crate::private_file::is_link(&metadata) {
            return Err(PreferencesError::UnsupportedImport);
        }
        if metadata.len() > MAXIMUM_IMPORT_BYTES as u64 {
            return Err(PreferencesError::ImportTooLarge);
        }
        let file = crate::private_file::open_regular_file(path)?;
        let mut data = Vec::new();
        file.take((MAXIMUM_IMPORT_BYTES + 1) as u64)
            .read_to_end(&mut data)
            .map_err(|_| PreferencesError::StorageUnavailable)?;
        if data.len() > MAXIMUM_IMPORT_BYTES {
            return Err(PreferencesError::ImportTooLarge);
        }
        let mut text =
            String::from_utf8(data).map_err(|_| PreferencesError::InvalidTextEncoding)?;
        if text.contains('\0') {
            return Err(PreferencesError::InvalidTextEncoding);
        }
        if text.starts_with('\u{feff}') {
            text.remove(0);
        }
        if text.trim().is_empty() {
            return Err(PreferencesError::EmptyImport);
        }
        Ok(text)
    }
}

fn atomic_write_private(target: &Path, bytes: &[u8]) -> Result<(), PreferencesError> {
    let parent = target
        .parent()
        .ok_or(PreferencesError::StorageUnavailable)?;
    let tmp = parent.join(format!(".tmp-{}", Uuid::new_v4()));
    replace_private_file(target, &tmp, bytes)
}
