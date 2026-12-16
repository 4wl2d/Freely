//! Clear only Desktop-owned files while preserving user exports and locks.
//! Validation and removal use the same plan. The caller holds the process
//! lease across both steps, including any platform-specific credential cleanup.

mod filesystem;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(test)]
mod tests;

use crate::desktop_settings::{
    SETTINGS_FILE, SETTINGS_STAGING_FILE, WINDOWS_EXPANDED_POSITION_FILE,
    WINDOWS_EXPANDED_POSITION_STAGING, WINDOWS_PANEL_POSITION_FILE, WINDOWS_PANEL_POSITION_STAGING,
};
use crate::PreferencesError;
use filesystem::CleanupRoot;
use sha2::{Digest, Sha256};

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use uuid::Uuid;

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
    SETTINGS_FILE,
    SETTINGS_STAGING_FILE,
    crate::display_share::STATE_FILE,
    "display-share-control-v1",
    WINDOWS_PANEL_POSITION_FILE,
    WINDOWS_PANEL_POSITION_STAGING,
    WINDOWS_EXPANDED_POSITION_FILE,
    WINDOWS_EXPANDED_POSITION_STAGING,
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
