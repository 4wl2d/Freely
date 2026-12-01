use crate::PreferencesError;
use std::fs::{self, Metadata};
use std::io;
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

const ROOT_FILES: &[&str] = &[
    "settings.json",
    ".settings.json.tmp",
    "display-share.json",
    "display-share-control-v1",
];

/// Checks the Desktop path before the caller acquires the platform owner lease.
/// A missing data directory is a valid starting point.
pub fn validate_desktop_cleanup_root(root: &Path) -> Result<(), PreferencesError> {
    check_root(root).map(|_| ())
}

/// Checks every owned path while the caller holds the platform owner lease.
pub fn validate_desktop_cleanup_files(root: &Path) -> Result<(), PreferencesError> {
    cleanup_plan(root).map(|_| ())
}

/// Clears Desktop-owned files while the caller holds the platform owner lease.
/// Lock files stay in place so concurrent processes cannot replace a live lock.
pub fn clear_desktop_files(root: &Path) -> Result<(), PreferencesError> {
    for (path, kind) in cleanup_plan(root)? {
        let Some(parent) = path.parent() else {
            return Err(PreferencesError::StorageUnavailable);
        };
        if !check_root(root)? || (parent != root && !is_existing_directory(parent)?) {
            continue;
        }
        let result = match kind {
            EntryKind::File => fs::remove_file(path),
            EntryKind::Directory => fs::remove_dir_all(path),
        };
        match result {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err(PreferencesError::StorageUnavailable),
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum EntryKind {
    File,
    Directory,
}

type CleanupPlan = Vec<(PathBuf, EntryKind)>;

fn check_root(root: &Path) -> Result<bool, PreferencesError> {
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
    Ok(is_existing_directory(parent)? && is_existing_directory(root)?)
}

fn cleanup_plan(root: &Path) -> Result<CleanupPlan, PreferencesError> {
    let mut plan = Vec::new();
    if !check_root(root)? {
        return Ok(plan);
    }

    for name in ROOT_FILES {
        add_file(&mut plan, root.join(name))?;
    }
    for name in read_names(root)? {
        if name.to_str().is_some_and(is_display_share_staging) {
            add_file(&mut plan, root.join(name))?;
        }
    }

    let shell = root.join("Shell");
    if is_existing_directory(&shell)? {
        for name in ["shell-state.json", "shell-state.tmp"] {
            add_file(&mut plan, shell.join(name))?;
        }
    }
    let grok_account = root.join("GrokBuildAccount");
    if is_existing_directory(&grok_account)? {
        add_file(&mut plan, grok_account.join("auth.json"))?;
    }
    let chatgpt = root.join("ChatGptPlan");
    if is_existing_directory(&chatgpt)? {
        for name in read_names(&chatgpt)? {
            if name.to_str().is_some_and(is_chatgpt_record) {
                add_file(&mut plan, chatgpt.join(name))?;
            }
        }
    }

    let models = root.join("Models");
    if is_existing_directory(&models)? {
        add_file(&mut plan, models.join("active-model"))?;
        for name in read_names(&models)? {
            if name.to_str().is_some_and(is_desktop_model_directory) {
                let path = models.join(name);
                if is_existing_directory(&path)? {
                    check_tree(&path)?;
                    plan.push((path, EntryKind::Directory));
                }
            }
        }
    }
    let grok_runs = root.join("GrokRuns");
    if is_existing_directory(&grok_runs)? {
        for name in read_names(&grok_runs)? {
            if name.to_str().is_some_and(is_canonical_uuid) {
                let path = grok_runs.join(name);
                if is_existing_directory(&path)? {
                    check_tree(&path)?;
                    plan.push((path, EntryKind::Directory));
                }
            }
        }
    }
    Ok(plan)
}

fn read_names(path: &Path) -> Result<Vec<std::ffi::OsString>, PreferencesError> {
    fs::read_dir(path)
        .map_err(|_| PreferencesError::StorageUnavailable)?
        .map(|entry| {
            entry
                .map(|entry| entry.file_name())
                .map_err(|_| PreferencesError::StorageUnavailable)
        })
        .collect()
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
    Uuid::parse_str(text).is_ok_and(|id| !id.is_nil() && id.hyphenated().to_string() == text)
}

fn metadata(path: &Path) -> Result<Option<Metadata>, PreferencesError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(PreferencesError::StorageUnavailable),
    }
}

fn is_existing_directory(path: &Path) -> Result<bool, PreferencesError> {
    let Some(metadata) = metadata(path)? else {
        return Ok(false);
    };
    if entry_kind(&metadata)? != EntryKind::Directory {
        return Err(PreferencesError::StorageUnavailable);
    }
    Ok(true)
}

fn add_file(plan: &mut CleanupPlan, path: PathBuf) -> Result<(), PreferencesError> {
    if let Some(metadata) = metadata(&path)? {
        if entry_kind(&metadata)? != EntryKind::File {
            return Err(PreferencesError::StorageUnavailable);
        }
        plan.push((path, EntryKind::File));
    }
    Ok(())
}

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

fn check_tree(path: &Path) -> Result<(), PreferencesError> {
    let mut pending = vec![path.to_path_buf()];
    while let Some(directory) = pending.pop() {
        if !is_existing_directory(&directory)? {
            continue;
        }
        for name in read_names(&directory)? {
            let child = directory.join(name);
            let Some(info) = metadata(&child)? else {
                continue;
            };
            if entry_kind(&info)? == EntryKind::Directory {
                pending.push(child);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_fixture(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"synthetic").unwrap();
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
