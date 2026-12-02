use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use uuid::Uuid;
use windows::Win32::Foundation::{FILETIME, GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{
    FileDispositionInfo, FileIdInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
    SetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO,
    FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessId, GetProcessTimes};

const RECEIPT_PREFIX: &str = ".freely-meeting-v1-";
const MAX_RECEIPT_BYTES: u64 = 1024;

#[derive(Debug, thiserror::Error)]
#[error("The meeting stopped. Its temporary Grok Build files could not be removed.")]
pub(super) struct GrokCleanupFailed;

/// One exact meeting Job's private request workspace.
pub(super) struct GrokWorkspace {
    proof: Receipt,
    receipt_file: File,
    directory: File,
    root: WorkspaceRoot,
}

struct WorkspaceRoot {
    path: PathBuf,
    _root: File,
    _profile: Vec<File>,
}

#[derive(Default)]
pub(in crate::windows_app) struct GrokDataCleanup {
    root: Option<WorkspaceRoot>,
    excluded: Vec<Uuid>,
    records: Vec<(bool, Receipt, File)>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    id: Uuid,
    directory: DirectoryIdentity,
    panel: ProcessIdentity,
    uptime: u64,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectoryIdentity {
    volume: u64,
    file: [u8; 16],
    created: u64,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProcessIdentity {
    pid: u32,
    created: u64,
}

impl GrokWorkspace {
    pub(super) fn create(profile: &Path) -> io::Result<Self> {
        let root = WorkspaceRoot::open(profile, true)?;
        root.reclaim(None);
        let id = Uuid::new_v4();
        let path = root.workspace(id);
        fs::create_dir(&path)?;
        let directory = open_directory(&path, false)?;
        let proof = Receipt {
            id,
            directory: directory_identity(&directory)?,
            panel: process_identity(unsafe { GetCurrentProcess() })?,
            uptime: unsafe { GetTickCount64() },
        };
        let mut receipt_file = open_receipt(&root.receipt(id), true)?;
        receipt_file.write_all(b"P")?;
        serde_json::to_writer(&mut receipt_file, &proof)?;
        // A child can receive this workspace only after its receipt is durable.
        receipt_file.sync_all()?;
        Ok(Self {
            proof,
            receipt_file,
            directory,
            root,
        })
    }

    pub(super) fn id(&self) -> Uuid {
        self.proof.id
    }

    /// Call only once the exact meeting Job is empty or the child was never admitted.
    pub(super) fn remove(self) -> Result<(), GrokCleanupFailed> {
        let Self {
            proof,
            mut receipt_file,
            directory,
            root,
        } = self;
        drop(directory);
        root.remove_retired(&proof, &mut receipt_file, false)
            .map_err(|_| {
                tracing::warn!("Could not remove the temporary Grok Build meeting workspace.");
                GrokCleanupFailed
            })
    }
}

/// Supply the retained panel handle only after the outer Job is verified empty.
pub(in crate::windows_app) fn reclaim(profile: &Path, retired_panel: Option<HANDLE>) {
    let panel = retired_panel.and_then(|handle| process_identity(handle).ok());
    if let Ok(root) = WorkspaceRoot::open(profile, false) {
        root.reclaim(panel.as_ref());
    }
}

impl GrokDataCleanup {
    /// The caller has validated the profile root and holds its owner lease.
    pub(in crate::windows_app) fn prepare(profile: &Path) -> io::Result<Self> {
        let path = profile.join("GrokRuns");
        match fs::symlink_metadata(&path) {
            Ok(metadata)
                if metadata.is_dir()
                    && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0 => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error),
            _ => return Err(invalid_workspace()),
        }
        let mut excluded = Vec::new();
        for entry in fs::read_dir(path)? {
            if let Some(id) = receipt_id(&entry?.file_name()) {
                excluded.push(id);
            }
        }
        if excluded.is_empty() {
            return Ok(Self::default());
        }
        let root = WorkspaceRoot::open(profile, false)?;
        let uptime = unsafe { GetTickCount64() };
        let mut records = Vec::new();
        for &id in &excluded {
            let mut file = open_receipt(&root.receipt(id), false)?;
            let (retired, receipt) = read_receipt(&mut file)?;
            if receipt.id != id || !receipt.can_reclaim(retired, uptime, None) {
                return Err(invalid_workspace());
            }
            records.push((retired, receipt, file));
        }
        Ok(Self {
            root: Some(root),
            excluded,
            records,
        })
    }

    pub(in crate::windows_app) fn excluded(&self) -> &[Uuid] {
        &self.excluded
    }

    pub(in crate::windows_app) fn reclaim_retired(&mut self) {
        if let Some(root) = &self.root {
            for (retired, receipt, file) in &mut self.records {
                if root.remove_retired(receipt, file, *retired).is_err() {
                    tracing::warn!("Could not recover a retired Grok Build meeting workspace.");
                }
            }
        }
    }
}

impl WorkspaceRoot {
    fn open(profile: &Path, create: bool) -> io::Result<Self> {
        if !profile.is_absolute() {
            return Err(invalid_workspace());
        }
        let ancestors: Vec<_> = profile.ancestors().collect();
        let profile_handles = ancestors
            .into_iter()
            .rev()
            .map(|path| open_directory(path, false))
            .collect::<io::Result<_>>()?;
        let path = profile.join("GrokRuns");
        if create {
            match fs::create_dir(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Ok(Self {
            _root: open_directory(&path, false)?,
            _profile: profile_handles,
            path,
        })
    }

    fn workspace(&self, id: Uuid) -> PathBuf {
        self.path.join(id.to_string())
    }

    fn receipt(&self, id: Uuid) -> PathBuf {
        self.path.join(format!("{RECEIPT_PREFIX}{id}"))
    }

    fn reclaim(&self, panel: Option<&ProcessIdentity>) {
        let Ok(entries) = fs::read_dir(&self.path) else {
            return;
        };
        let uptime = unsafe { GetTickCount64() };
        for entry in entries.flatten() {
            let Some(id) = receipt_id(&entry.file_name()) else {
                continue;
            };
            // The creator holds an exclusive, non-inherited receipt handle
            // until its active workspace is retired or its process exits.
            let Ok(mut file) = open_receipt(&entry.path(), false) else {
                continue;
            };
            let Ok((retired, receipt)) = read_receipt(&mut file) else {
                continue;
            };
            if receipt.id == id
                && receipt.can_reclaim(retired, uptime, panel)
                && self.remove_retired(&receipt, &mut file, retired).is_err()
            {
                tracing::warn!("Could not recover a retired Grok Build meeting workspace.");
            }
        }
    }

    fn remove_retired(
        &self,
        receipt: &Receipt,
        record: &mut File,
        retired: bool,
    ) -> io::Result<()> {
        if !retired {
            mark_retired(record)?;
        }
        let path = self.workspace(receipt.id);
        match open_directory(&path, true) {
            Ok(directory) => {
                if directory_identity(&directory)? != receipt.directory {
                    return Err(invalid_workspace());
                }
                remove_tree(&path, directory)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        // Keep the external proof if deletion errors or is interrupted.
        delete_by_handle(record)
    }
}

impl Receipt {
    fn can_reclaim(&self, retired: bool, uptime: u64, panel: Option<&ProcessIdentity>) -> bool {
        // Kernel uptime only proves a restart when it is strictly lower.
        retired || uptime < self.uptime || panel == Some(&self.panel)
    }
}

fn receipt_id(name: &std::ffi::OsStr) -> Option<Uuid> {
    let text = name.to_str()?.strip_prefix(RECEIPT_PREFIX)?;
    let id = Uuid::parse_str(text).ok()?;
    (id.get_version_num() == 4 && id.to_string() == text).then_some(id)
}

fn open_receipt(path: &Path, create: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(create)
        .access_mode(GENERIC_READ.0 | GENERIC_WRITE.0 | DELETE.0)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    if ordinary_metadata(&file)?.is_dir() {
        return Err(invalid_workspace());
    }
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(io::Error::other)?;
    if info.nNumberOfLinks != 1 {
        return Err(invalid_workspace());
    }
    Ok(file)
}

fn read_receipt(file: &mut File) -> io::Result<(bool, Receipt)> {
    let mut bytes = Vec::new();
    file.take(MAX_RECEIPT_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_RECEIPT_BYTES {
        return Err(invalid_workspace());
    }
    let (phase, data) = bytes.split_first().ok_or_else(invalid_workspace)?;
    let retired = match phase {
        b'P' => false,
        b'R' => true,
        _ => return Err(invalid_workspace()),
    };
    Ok((retired, serde_json::from_slice(data)?))
}

fn mark_retired(file: &mut File) -> io::Result<()> {
    // The first byte is the durable phase. The exact workspace and
    // owner identities are written once before the job can run.
    file.seek(SeekFrom::Start(0))?;
    file.write_all(b"R")?;
    file.sync_all()
}

fn open_directory(path: &Path, deleting: bool) -> io::Result<File> {
    let file = open_entry(path, deleting)?;
    if !ordinary_metadata(&file)?.is_dir() {
        return Err(invalid_workspace());
    }
    Ok(file)
}

fn open_entry(path: &Path, deleting: bool) -> io::Result<File> {
    let access = FILE_READ_ATTRIBUTES | FILE_LIST_DIRECTORY;
    let access = if deleting { access | DELETE } else { access };
    // Pin the checked path without granting rename or deletion to another handle.
    OpenOptions::new()
        .access_mode(access.0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .open(path)
}

fn ordinary_metadata(file: &File) -> io::Result<fs::Metadata> {
    let metadata = file.metadata()?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(invalid_workspace());
    }
    Ok(metadata)
}

fn directory_identity(file: &File) -> io::Result<DirectoryIdentity> {
    let created = ordinary_metadata(file)?.creation_time();
    let mut info = FILE_ID_INFO::default();
    unsafe {
        GetFileInformationByHandleEx(
            HANDLE(file.as_raw_handle()),
            FileIdInfo,
            std::ptr::from_mut(&mut info).cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    }
    .map_err(io::Error::other)?;
    if info.FileId.Identifier == [0; 16] || created == 0 {
        return Err(invalid_workspace());
    }
    Ok(DirectoryIdentity {
        volume: info.VolumeSerialNumber,
        file: info.FileId.Identifier,
        created,
    })
}

fn process_identity(handle: HANDLE) -> io::Result<ProcessIdentity> {
    let pid = unsafe { GetProcessId(handle) };
    if pid == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) }
        .map_err(io::Error::other)?;
    let created = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    Ok(ProcessIdentity { pid, created })
}

fn remove_tree(path: &Path, directory: File) -> io::Result<()> {
    let mut directories = vec![(fs::read_dir(path)?, directory)];
    while let Some((entries, _)) = directories.last_mut() {
        if let Some(entry) = entries.next() {
            let path = entry?.path();
            let child = open_entry(&path, true)?;
            if ordinary_metadata(&child)?.is_dir() {
                directories.push((fs::read_dir(path)?, child));
            } else {
                delete_by_handle(&child)?;
            }
        } else {
            let (entries, handle) = directories.pop().expect("the directory is open");
            drop(entries);
            delete_by_handle(&handle)?;
        }
    }
    Ok(())
}

fn delete_by_handle(file: &File) -> io::Result<()> {
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    unsafe {
        SetFileInformationByHandle(
            HANDLE(file.as_raw_handle()),
            FileDispositionInfo,
            std::ptr::from_ref(&disposition).cast(),
            std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    }
    .map_err(io::Error::other)
}

fn invalid_workspace() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Invalid Grok Build meeting workspace",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_exact_retired_panel_reclaims_pending_receipts() {
        let profile = tempfile::tempdir().unwrap();
        let workspace = GrokWorkspace::create(profile.path()).unwrap();
        let path = workspace.root.workspace(workspace.id());
        let legacy = workspace.root.workspace(Uuid::new_v4());
        fs::create_dir(&legacy).unwrap();
        fs::write(legacy.join("personal.txt"), "keep").unwrap();
        fs::write(path.join("request"), "fixture").unwrap();
        drop(workspace);

        let root = WorkspaceRoot::open(profile.path(), false).unwrap();
        root.reclaim(Some(&ProcessIdentity { pid: 0, created: 0 }));
        assert!(path.is_dir());
        let panel = process_identity(unsafe { GetCurrentProcess() }).unwrap();
        root.reclaim(Some(&panel));
        assert!(!path.exists());
        assert_eq!(fs::read(legacy.join("personal.txt")).unwrap(), b"keep");
    }

    #[test]
    fn retirement_proof_does_not_authorize_a_replacement_directory() {
        let profile = tempfile::tempdir().unwrap();
        let workspace = GrokWorkspace::create(profile.path()).unwrap();
        let path = workspace.root.workspace(workspace.id());
        let receipt = workspace.root.receipt(workspace.id());
        drop(workspace);
        fs::rename(&path, profile.path().join("original")).unwrap();
        fs::create_dir(&path).unwrap();
        fs::write(path.join("personal.txt"), "keep").unwrap();

        let panel = process_identity(unsafe { GetCurrentProcess() }).unwrap();
        let root = WorkspaceRoot::open(profile.path(), false).unwrap();
        root.reclaim(Some(&panel));
        assert!(receipt.is_file());
        assert_eq!(fs::read(path.join("personal.txt")).unwrap(), b"keep");
    }

    #[test]
    fn desktop_cleanup_keeps_replaced_marked_paths_excluded_after_native_reclaim() {
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().join("Freely/Desktop");
        fs::create_dir_all(&profile).unwrap();
        let mut workspace = GrokWorkspace::create(&profile).unwrap();
        let id = workspace.id();
        let path = workspace.root.workspace(workspace.id());
        assert!(GrokDataCleanup::prepare(&profile).is_err());
        mark_retired(&mut workspace.receipt_file).unwrap();
        drop(workspace);

        let mut scope = GrokDataCleanup::prepare(&profile).unwrap();
        assert_eq!(scope.excluded(), &[id]);
        freely_storage::validate_desktop_cleanup_files_excluding_grok_runs(
            &profile,
            scope.excluded(),
        )
        .unwrap();
        fs::rename(&path, directory.path().join("original")).unwrap();
        fs::create_dir(&path).unwrap();
        let replacement = path.join("private.bin");
        fs::write(&replacement, "keep").unwrap();

        scope.reclaim_retired();
        freely_storage::clear_desktop_files_excluding_grok_runs(&profile, scope.excluded())
            .unwrap();
        assert_eq!(fs::read(replacement).unwrap(), b"keep");
    }
}
