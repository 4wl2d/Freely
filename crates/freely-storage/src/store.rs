use crate::preferences::{AppPreferences, PreferencesError, CURRENT_SCHEMA_VERSION};
use serde::Deserialize;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};

pub(crate) const MAXIMUM_CONFIG_BYTES: usize = 4 * 1_024 * 1_024;
pub const MAXIMUM_IMPORT_BYTES: usize = 131_072;

pub struct LegacyDataMigration;

impl LegacyDataMigration {
    pub const MARKER: &'static str = ".legacy-import-complete";

    pub fn copy_if_needed(destination: &Path, legacy: &Path) -> Result<bool, PreferencesError> {
        let marker_path = destination.join(Self::MARKER);
        if marker_path.exists() {
            return Ok(false);
        }
        create_private_dir(destination)?;
        let mut copied = false;
        for name in ["preferences.json", "Models"] {
            let source = legacy.join(name);
            let target = destination.join(name);
            if !source.exists() || target.exists() {
                continue;
            }
            let meta =
                fs::symlink_metadata(&source).map_err(|_| PreferencesError::StorageUnavailable)?;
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

pub struct PreferencesStore {
    directory: PathBuf,
    file_path: PathBuf,
    has_loaded: bool,
    requires_reset: bool,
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
            has_loaded: false,
            requires_reset: false,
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
        self.has_loaded = true;
        self.requires_reset = result.is_err();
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
        if !self.has_loaded {
            let _ = self.load()?;
        }
        if self.requires_reset {
            return Err(PreferencesError::CorruptConfiguration);
        }
        let valid = preferences.clone().validated()?;
        let data = serde_json::to_vec_pretty(&valid)
            .map_err(|_| PreferencesError::InvalidConfiguration)?;
        if data.len() > MAXIMUM_CONFIG_BYTES {
            return Err(PreferencesError::ProfileTooLarge);
        }
        create_private_dir(&self.directory)?;
        atomic_write_private(&self.file_path, &data)?;
        Ok(())
    }

    pub fn clear_configuration(&mut self) -> Result<(), PreferencesError> {
        if self.file_path.exists() {
            fs::remove_file(&self.file_path).map_err(|_| PreferencesError::StorageUnavailable)?;
        }
        self.has_loaded = true;
        self.requires_reset = false;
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
        if !metadata.is_file() {
            return Err(PreferencesError::UnsupportedImport);
        }
        if metadata.len() > MAXIMUM_IMPORT_BYTES as u64 {
            return Err(PreferencesError::ImportTooLarge);
        }
        let mut file = File::open(path).map_err(|_| PreferencesError::StorageUnavailable)?;
        if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
            return Err(PreferencesError::UnsupportedImport);
        }
        let mut data = Vec::new();
        Read::by_ref(&mut file)
            .take((MAXIMUM_IMPORT_BYTES + 1) as u64)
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
        if let Some(stripped) = text.strip_prefix('\u{feff}') {
            text = stripped.to_string();
        }
        if text.trim().is_empty() {
            return Err(PreferencesError::EmptyImport);
        }
        Ok(text)
    }
}

pub(crate) fn read_configuration(path: &Path) -> Result<Option<Vec<u8>>, PreferencesError> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(PreferencesError::StorageUnavailable),
    };
    let mut data = Vec::new();
    Read::by_ref(&mut file)
        .take((MAXIMUM_CONFIG_BYTES + 1) as u64)
        .read_to_end(&mut data)
        .map_err(|_| PreferencesError::StorageUnavailable)?;
    if data.len() > MAXIMUM_CONFIG_BYTES {
        return Err(PreferencesError::CorruptConfiguration);
    }
    Ok(Some(data))
}

pub(crate) fn create_private_dir(dir: &Path) -> Result<(), PreferencesError> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder
        .create(dir)
        .map_err(|_| PreferencesError::StorageUnavailable)?;
    #[cfg(unix)]
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
        .map_err(|_| PreferencesError::StorageUnavailable)?;
    Ok(())
}

fn atomic_write_private(target: &Path, bytes: &[u8]) -> Result<(), PreferencesError> {
    let parent = target
        .parent()
        .ok_or(PreferencesError::StorageUnavailable)?;
    let tmp = parent.join(format!(".tmp-{}", Uuid::new_v4()));
    replace_private_file(target, &tmp, bytes)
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
    if meta.file_type().is_symlink() {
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
    if !path.exists() {
        return Ok(());
    }
    if path.is_dir() {
        fs::remove_dir_all(path).map_err(|_| PreferencesError::StorageUnavailable)
    } else {
        fs::remove_file(path).map_err(|_| PreferencesError::StorageUnavailable)
    }
}
