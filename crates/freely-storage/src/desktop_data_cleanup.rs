use crate::desktop_settings::{WINDOWS_PANEL_POSITION_FILE, WINDOWS_PANEL_POSITION_STAGING};
use crate::PreferencesError;
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::fs;
#[cfg(not(target_os = "macos"))]
use std::fs::Metadata;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

#[cfg(target_os = "macos")]
#[path = "desktop_data_cleanup_macos.rs"]
mod macos;

pub const GROK_RUN_PROFILE_HEADER: &str = "---\nname: freely\ndescription: Freely meeting answers\npromptMode: full\nagentsMd: false\ndiscoverSkills: false\n---\n\n";
pub const MAC_GROK_MANAGED_WORKSPACES_DIRECTORY: &str = ".freely-managed-v1";
pub const MAC_GROK_GROUP_RECEIPTS_DIRECTORY: &str = "GrokGroupReceipts";

// The published Parakeet ONNX manifest is the only model asset with an
// export extension. Only its exact vocabulary bytes belong to the installer.
const PARAKEET_VOCAB_BYTES: usize = 93_939;
const PARAKEET_VOCAB_SHA256: [u8; 32] = [
    0xd5, 0x85, 0x44, 0x67, 0x9e, 0xa4, 0xbc, 0x6a, 0xc5, 0x63, 0xd1, 0xf5, 0x45, 0xeb, 0x7d, 0x47,
    0x4b, 0xd6, 0xcf, 0xa4, 0x67, 0xf0, 0xa6, 0xe2, 0xc1, 0xdc, 0x1c, 0x7d, 0x37, 0xe3, 0xc3, 0x5d,
];

const ROOT_FILES: &[&str] = &[
    "settings.json",
    ".settings.json.tmp",
    "display-share.json",
    "display-share-control-v1",
    WINDOWS_PANEL_POSITION_FILE,
    WINDOWS_PANEL_POSITION_STAGING,
];

/// Checks the Desktop path before the caller acquires the platform owner lease.
/// A missing data directory is a valid starting point.
pub fn validate_desktop_cleanup_root(root: &Path) -> Result<(), PreferencesError> {
    CleanupRoot::open(root).map(|_| ())
}

/// Checks every owned path while the caller holds the platform owner lease.
pub fn validate_desktop_cleanup_files(root: &Path) -> Result<(), PreferencesError> {
    validate_desktop_cleanup_files_excluding_grok_runs(root, &[])
}

/// Leave Grok run IDs assigned to a platform-specific owner out of validation.
pub fn validate_desktop_cleanup_files_excluding_grok_runs(
    root: &Path,
    excluded: &[Uuid],
) -> Result<(), PreferencesError> {
    if let Some(root) = CleanupRoot::open(root)? {
        cleanup_plan(&root, excluded)?;
    }
    Ok(())
}

/// Meeting exports must outlive installer replacements and transient CLI workspaces.
pub fn export_destination_is_managed(root: &Path, path: &Path) -> io::Result<bool> {
    let parent = path
        .parent()
        .filter(|_| path.is_absolute())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected an absolute export path",
            )
        })?;
    let root = match root.canonicalize() {
        Ok(root) => root,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if is_managed_export_tree(&root, &parent.canonicalize()?) {
        return Ok(true);
    }
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(is_managed_export_tree(&root, &path.canonicalize()?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn is_managed_export_tree(root: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    let mut parts = relative.components();
    let Some(tree) = parts.next() else {
        return false;
    };
    if tree
        .as_os_str()
        .eq_ignore_ascii_case(MAC_GROK_GROUP_RECEIPTS_DIRECTORY)
    {
        return true;
    }
    let Some(name) = parts.next() else {
        return false;
    };
    let Some(name) = name.as_os_str().to_str().map(str::to_ascii_lowercase) else {
        return false;
    };
    if tree.as_os_str().eq_ignore_ascii_case("Models") {
        is_desktop_model_directory(&name)
    } else if tree.as_os_str().eq_ignore_ascii_case("GrokRuns") {
        is_canonical_uuid(&name) || name == MAC_GROK_MANAGED_WORKSPACES_DIRECTORY
    } else {
        false
    }
}

/// Clears Desktop-owned files while the caller holds the platform owner lease.
/// Meeting exports and lock files stay at their original paths.
pub fn clear_desktop_files(root: &Path) -> Result<(), PreferencesError> {
    clear_desktop_files_excluding_grok_runs(root, &[])
}

/// Apply the same Grok run exclusions supplied during validation.
pub fn clear_desktop_files_excluding_grok_runs(
    root: &Path,
    excluded: &[Uuid],
) -> Result<(), PreferencesError> {
    let Some(root) = CleanupRoot::open(root)? else {
        return Ok(());
    };
    for (path, entry) in cleanup_plan(&root, excluded)? {
        root.remove(&path, entry)?;
    }
    Ok(())
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum EntryKind {
    File,
    Directory,
}

#[derive(Clone, Copy)]
struct Entry {
    kind: EntryKind,
    len: u64,
    #[cfg(target_os = "macos")]
    identity: macos::Identity,
}

type CleanupPlan = Vec<(PathBuf, Entry)>;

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

struct CleanupRoot<'a> {
    path: &'a Path,
    #[cfg(target_os = "macos")]
    anchored: macos::Root,
}

impl<'a> CleanupRoot<'a> {
    fn open(path: &'a Path) -> Result<Option<Self>, PreferencesError> {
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

    fn metadata(&self, path: &Path) -> Result<Option<Entry>, PreferencesError> {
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

    fn is_directory(&self, path: &Path) -> Result<bool, PreferencesError> {
        is_directory(self.metadata(path)?)
    }

    fn read_names(&self, path: &Path) -> Result<Vec<OsString>, PreferencesError> {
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

    fn read_prefix(
        &self,
        path: &Path,
        entry: Entry,
        limit: usize,
    ) -> Result<Vec<u8>, PreferencesError> {
        #[cfg(target_os = "macos")]
        let file = self.anchored.open_file(self.relative(path)?, entry);
        #[cfg(not(target_os = "macos"))]
        let file = {
            let _ = entry;
            fs::File::open(path)
        };
        let mut bytes = Vec::new();
        file.and_then(|file| file.take(limit as u64).read_to_end(&mut bytes))
            .map_err(|_| PreferencesError::StorageUnavailable)?;
        Ok(bytes)
    }

    fn remove(&self, path: &Path, entry: Entry) -> Result<(), PreferencesError> {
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

fn cleanup_plan(
    filesystem: &CleanupRoot<'_>,
    excluded_grok_runs: &[Uuid],
) -> Result<CleanupPlan, PreferencesError> {
    let root = filesystem.path;
    let mut plan = Vec::new();

    for name in ROOT_FILES {
        add_file(filesystem, &mut plan, root.join(name))?;
    }
    for name in filesystem.read_names(root)? {
        if name.to_str().is_some_and(is_display_share_staging) {
            add_file(filesystem, &mut plan, root.join(name))?;
        }
    }

    let shell = root.join("Shell");
    if filesystem.is_directory(&shell)? {
        for name in ["shell-state.json", "shell-state.tmp"] {
            add_file(filesystem, &mut plan, shell.join(name))?;
        }
    }
    let grok_account = root.join("GrokBuildAccount");
    if filesystem.is_directory(&grok_account)? {
        add_file(filesystem, &mut plan, grok_account.join("auth.json"))?;
    }
    let chatgpt = root.join("ChatGptPlan");
    if filesystem.is_directory(&chatgpt)? {
        for name in filesystem.read_names(&chatgpt)? {
            if name.to_str().is_some_and(is_chatgpt_record) {
                add_file(filesystem, &mut plan, chatgpt.join(name))?;
            }
        }
    }

    let models = root.join("Models");
    if filesystem.is_directory(&models)? {
        add_file(filesystem, &mut plan, models.join("active-model"))?;
        for name in filesystem.read_names(&models)? {
            if name.to_str().is_some_and(is_desktop_model_directory) {
                add_tree(filesystem, &mut plan, models.join(name), TreeKind::Model)?;
            }
        }
    }
    let grok_runs = root.join("GrokRuns");
    if filesystem.is_directory(&grok_runs)? {
        for name in filesystem.read_names(&grok_runs)? {
            if name
                .to_str()
                .and_then(canonical_uuid)
                .is_some_and(|id| !excluded_grok_runs.contains(&id))
            {
                add_tree(
                    filesystem,
                    &mut plan,
                    grok_runs.join(name),
                    TreeKind::GrokRun,
                )?;
            }
        }
    }
    Ok(plan)
}

fn is_display_share_staging(name: &str) -> bool {
    if name
        .strip_prefix(".display-share-")
        .is_some_and(is_canonical_uuid)
    {
        return true;
    }
    name.strip_prefix(".display-share-control-v1-")
        .and_then(|name| name.strip_suffix(".tmp"))
        .is_some_and(|nonce| lower_hex(nonce, 32))
}

fn is_desktop_model_directory(name: &str) -> bool {
    if let Some(id) = name.strip_prefix(".install-") {
        return is_canonical_uuid(id);
    }
    if let Some(fingerprint) = name.strip_prefix(".download-") {
        return lower_hex(fingerprint, 64);
    }
    let installation = name.strip_prefix(".previous-").unwrap_or(name);
    let Some((model, revision)) = installation.rsplit_once('-') else {
        return false;
    };
    if !lower_hex(revision, 40) {
        return false;
    }
    matches!(
        model,
        "parakeet-tdt-v3-int8" | "parakeet-tdt-v3-sherpa-onnx-int8" | "nemo128-onnx"
    ) || model.strip_prefix("whisper-").is_some_and(|variant| {
        let profile = ["-q5_0", "-q5_1", "-q8_0"]
            .into_iter()
            .find_map(|precision| variant.strip_suffix(precision))
            .unwrap_or(variant);
        matches!(profile, "base" | "small" | "medium" | "large-v3-turbo")
    })
}

fn lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_chatgpt_record(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(account, extension)| {
        matches!(extension, "dpapi" | "staging") && is_canonical_uuid(account)
    })
}

fn is_canonical_uuid(text: &str) -> bool {
    canonical_uuid(text).is_some()
}

fn canonical_uuid(text: &str) -> Option<Uuid> {
    Uuid::parse_str(text)
        .ok()
        .filter(|id| !id.is_nil() && id.hyphenated().to_string() == text)
}

#[cfg(not(target_os = "macos"))]
fn path_metadata(path: &Path) -> Result<Option<Entry>, PreferencesError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(Entry {
            kind: entry_kind(&metadata)?,
            len: metadata.len(),
        })),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(PreferencesError::StorageUnavailable),
    }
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

fn add_file(
    filesystem: &CleanupRoot<'_>,
    plan: &mut CleanupPlan,
    path: PathBuf,
) -> Result<(), PreferencesError> {
    if let Some(entry) = filesystem.metadata(&path)? {
        if entry.kind != EntryKind::File {
            return Err(PreferencesError::StorageUnavailable);
        }
        plan.push((path, entry));
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn entry_kind(metadata: &Metadata) -> Result<EntryKind, PreferencesError> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & REPARSE_POINT != 0 {
            return Err(PreferencesError::StorageUnavailable);
        }
    }
    match metadata.file_type() {
        kind if kind.is_file() => Ok(EntryKind::File),
        kind if kind.is_dir() => Ok(EntryKind::Directory),
        _ => Err(PreferencesError::StorageUnavailable),
    }
}

#[derive(Clone, Copy)]
enum TreeKind {
    Model,
    GrokRun,
}

fn add_tree(
    filesystem: &CleanupRoot<'_>,
    plan: &mut CleanupPlan,
    root: PathBuf,
    tree: TreeKind,
) -> Result<(), PreferencesError> {
    let mut pending = vec![root.clone()];
    let mut directories = Vec::new();
    while let Some(directory) = pending.pop() {
        let Some(entry) = filesystem.metadata(&directory)? else {
            continue;
        };
        if entry.kind != EntryKind::Directory {
            return Err(PreferencesError::StorageUnavailable);
        }
        for name in filesystem.read_names(&directory)? {
            let child = directory.join(name);
            let Some(info) = filesystem.metadata(&child)? else {
                continue;
            };
            match info.kind {
                EntryKind::Directory => pending.push(child),
                EntryKind::File => {
                    if !is_saved_export(filesystem, &child, &root, tree, info)? {
                        plan.push((child, info));
                    }
                }
            }
        }
        directories.push((directory, entry));
    }
    plan.extend(directories.into_iter().rev());
    Ok(())
}

fn is_saved_export(
    filesystem: &CleanupRoot<'_>,
    path: &Path,
    root: &Path,
    tree: TreeKind,
    entry: Entry,
) -> Result<bool, PreferencesError> {
    let Some(extension) = path.extension().and_then(|value| value.to_str()) else {
        return Ok(false);
    };
    if !extension.eq_ignore_ascii_case("txt") && !extension.eq_ignore_ascii_case("md") {
        return Ok(false);
    }
    let relative = path
        .strip_prefix(root)
        .map_err(|_| PreferencesError::StorageUnavailable)?;
    match tree {
        TreeKind::GrokRun
            if relative.file_name().is_some_and(|name| name == "freely.md")
                && relative.parent().is_some_and(|parent| {
                    parent.as_os_str().is_empty() || parent.to_str().is_some_and(is_canonical_uuid)
                }) =>
        {
            let header = GROK_RUN_PROFILE_HEADER.as_bytes();
            Ok(filesystem.read_prefix(path, entry, header.len())? != header)
        }
        TreeKind::Model
            if relative == Path::new("tokens.txt") && entry.len == PARAKEET_VOCAB_BYTES as u64 =>
        {
            let bytes = filesystem.read_prefix(path, entry, PARAKEET_VOCAB_BYTES + 1)?;
            let digest: [u8; 32] = Sha256::digest(bytes).into();
            Ok(digest != PARAKEET_VOCAB_SHA256)
        }
        _ => Ok(true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_fixture(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"synthetic").unwrap();
    }

    #[test]
    fn cleanup_keeps_platform_grok_paths_excluded_after_validation() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("Freely/Desktop");
        let excluded = Uuid::new_v4();
        let run = root.join("GrokRuns").join(excluded.to_string());
        let legacy = root.join("GrokRuns").join(Uuid::new_v4().to_string());
        let cache = run.join("work/cache");
        let legacy_cache = legacy.join("work/cache");
        write_fixture(&cache);
        write_fixture(&legacy_cache);
        validate_desktop_cleanup_files_excluding_grok_runs(&root, &[excluded]).unwrap();

        fs::rename(&run, directory.path().join("original")).unwrap();
        fs::create_dir_all(cache.parent().unwrap()).unwrap();
        fs::write(&cache, b"replacement").unwrap();
        clear_desktop_files_excluding_grok_runs(&root, &[excluded]).unwrap();
        assert_eq!(fs::read(&cache).unwrap(), b"replacement");
        assert!(!legacy_cache.exists());
    }

    #[test]
    fn export_rejects_installer_and_cli_workspaces_but_keeps_other_folders_available() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Freely/Desktop");
        for managed in [
            "Models/.install-36d93a35-0789-4ce7-aeae-655dd68b6ec6",
            "Models/whisper-base-q5_1-5359861c739e955e79d9a303bcbc70fb988958b1",
            "GrokRuns/36d93a35-0789-4ce7-aeae-655dd68b6ec6/work",
            "GrokRuns/.freely-managed-v1/36d93a35-0789-4ce7-aeae-655dd68b6ec6/work",
            "GrokGroupReceipts",
            "GrokGroupReceipts/QuarantineV2/36d93a35-0789-4ce7-aeae-655dd68b6ec6",
        ] {
            let managed = root.join(managed);
            fs::create_dir_all(&managed).unwrap();
            assert!(export_destination_is_managed(&root, &managed.join("meeting.md")).unwrap());
        }
        let other = root.join("Models/User reports");
        fs::create_dir_all(&other).unwrap();
        assert!(!export_destination_is_managed(&root, &other.join("meeting.md")).unwrap());
        assert!(!export_destination_is_managed(&root, &dir.path().join("meeting.txt")).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn export_rejects_a_link_into_a_managed_model_installation() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Freely/Desktop");
        let model = root.join("Models/.install-36d93a35-0789-4ce7-aeae-655dd68b6ec6");
        let written = model.join("meeting.txt");
        write_fixture(&written);
        let directory_link = dir.path().join("model-folder");
        let file_link = dir.path().join("meeting.txt");
        symlink(&model, &directory_link).unwrap();
        symlink(&written, &file_link).unwrap();
        assert!(export_destination_is_managed(&root, &directory_link.join("new.txt")).unwrap());
        assert!(export_destination_is_managed(&root, &file_link).unwrap());
    }

    #[test]
    fn clears_owned_files_without_parsing_settings_and_preserves_other_data() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Freely/Desktop");
        let owned = [
            "settings.json",
            ".settings.json.tmp",
            "Shell/shell-state.json",
            "Shell/shell-state.tmp",
            "Models/active-model",
            "Models/whisper-base-q5_1-5359861c739e955e79d9a303bcbc70fb988958b1/model",
            "Models/.download-ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad/part",
            "Models/.install-36d93a35-0789-4ce7-aeae-655dd68b6ec6/part",
            "Models/.previous-nemo128-onnx-8f23f0c03c8761650bdb5b40aaf3e40d2c15f1ce/model",
            "GrokBuildAccount/auth.json",
            "GrokRuns/36d93a35-0789-4ce7-aeae-655dd68b6ec6/work/cache",
            "ChatGptPlan/36d93a35-0789-4ce7-aeae-655dd68b6ec6.dpapi",
            "ChatGptPlan/36d93a35-0789-4ce7-aeae-655dd68b6ec6.staging",
            "display-share.json",
            "display-share-control-v1",
            WINDOWS_PANEL_POSITION_FILE,
            WINDOWS_PANEL_POSITION_STAGING,
            ".display-share-36d93a35-0789-4ce7-aeae-655dd68b6ec6",
            ".display-share-control-v1-0123456789abcdef0123456789abcdef.tmp",
        ];
        for path in owned {
            write_fixture(&root.join(path));
        }
        let preserved = [
            root.join("export.md"),
            root.join("Shell/export.md"),
            root.join("GrokBuildAccount/export.md"),
            root.join("GrokRuns/other/export.md"),
            root.join("ChatGptPlan/export.dpapi"),
            root.join("ChatGptPlan/36d93a35-0789-4ce7-aeae-655dd68b6ec6.lock"),
            root.join("Models/.install.lock"),
            root.join("Models/export.md"),
            root.join("Models/unknown/model"),
            root.join(".settings.lock"),
            root.join("display-share-owner.lock"),
            root.join(".display-share-unrelated"),
            dir.path().join("Freely/preferences.json"),
            dir.path().join("Freely/Models/legacy"),
            dir.path().join("MeetingCopilot/preferences.json"),
            dir.path().join("Downloads/meeting.md"),
        ];
        for path in &preserved {
            write_fixture(path);
        }

        validate_desktop_cleanup_root(&root).unwrap();
        validate_desktop_cleanup_files(&root).unwrap();
        clear_desktop_files(&root).unwrap();
        clear_desktop_files(&root).unwrap();

        for path in owned {
            assert!(!root.join(path).exists(), "{path}");
        }
        for path in preserved {
            assert_eq!(fs::read(path).unwrap(), b"synthetic");
        }
    }

    #[test]
    fn keeps_nested_meeting_exports_in_place_and_removes_private_grok_scratch() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Freely/Desktop");
        let model = root.join("Models/whisper-base-q5_1-5359861c739e955e79d9a303bcbc70fb988958b1");
        let run = root.join("GrokRuns/36d93a35-0789-4ce7-aeae-655dd68b6ec6");
        let other_run = root.join("GrokRuns/c9d319eb-e42b-432e-bad9-ffb747f954ba");
        let owned_request = other_run.join("27cef73a-3635-45b4-85e5-1349b9b84222");

        let exports = [
            model.join("nested/Transcript.TXT"),
            model.join("tokens.txt"),
            run.join("work/summary.MD"),
            run.join("work/nested/freely.md"),
            other_run.join("freely.md"),
            owned_request.join("work/summary.md"),
        ];
        for path in &exports {
            write_fixture(path);
        }
        let same_size_token_export = vec![b'x'; PARAKEET_VOCAB_BYTES];
        fs::write(model.join("tokens.txt"), &same_size_token_export).unwrap();

        let owned = [
            model.join("model.bin"),
            model.join("unused/metadata.json"),
            run.join("home/config.toml"),
            run.join("prompt.json"),
            run.join("freely.md"),
            owned_request.join("freely.md"),
        ];
        for path in &owned {
            write_fixture(path);
        }
        for directory in [&run, &owned_request] {
            fs::write(
                directory.join("freely.md"),
                format!("{GROK_RUN_PROFILE_HEADER}private scratch"),
            )
            .unwrap();
        }

        clear_desktop_files(&root).unwrap();
        clear_desktop_files(&root).unwrap();

        for path in exports {
            let data = fs::read(&path).unwrap();
            let expected: &[u8] = if path.ends_with("tokens.txt") {
                &same_size_token_export
            } else {
                b"synthetic"
            };
            assert_eq!(data, expected, "{}", path.display());
        }
        for path in owned {
            assert!(!path.exists(), "{}", path.display());
        }
        assert!(!model.join("unused").exists());
        assert!(!run.join("home").exists());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_linked_root_or_owned_tree_without_deleting_any_files() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Freely/Desktop");
        let external = dir.path().join("external");
        write_fixture(&external.join("settings.json"));
        fs::create_dir_all(root.parent().unwrap()).unwrap();
        symlink(&external, &root).unwrap();
        assert!(validate_desktop_cleanup_root(&root).is_err());
        assert!(clear_desktop_files(&root).is_err());

        fs::remove_file(&root).unwrap();
        write_fixture(&root.join("settings.json"));
        let model =
            root.join("Models/parakeet-tdt-v3-int8-7dd20fe6b1797d35f5e3307e8b1732d9a178edfe");
        fs::create_dir_all(&model).unwrap();
        symlink(&external, model.join("linked")).unwrap();
        assert!(validate_desktop_cleanup_files(&root).is_err());
        assert!(clear_desktop_files(&root).is_err());
        assert!(root.join("settings.json").exists());
        assert!(external.join("settings.json").exists());
    }
}
