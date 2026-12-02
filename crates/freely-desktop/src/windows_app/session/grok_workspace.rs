mod native;

use native::{ordinary_metadata, Directory};
use serde::{Deserialize, Serialize};
use std::ffi::{OsStr, OsString};
#[cfg(test)]
use std::fs;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::AsRawHandle;
#[cfg(test)]
use std::path::PathBuf;
use std::path::{Component, Path};
use uuid::Uuid;
use windows::Win32::Foundation::{FILETIME, HANDLE};
use windows::Win32::Storage::FileSystem::{
    FileDispositionInfo, FileIdInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
    SetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_DISPOSITION_INFO, FILE_ID_INFO,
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
    directory: Directory,
    root: WorkspaceRoot,
}

struct WorkspaceRoot {
    #[cfg(test)]
    path: PathBuf,
    directory: Directory,
    _profile: Vec<Directory>,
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
        let directory = root
            .directory
            .create_directory(OsStr::new(&id.to_string()), false)?;
        let proof = Receipt {
            id,
            directory: directory_identity(directory.file())?,
            panel: process_identity(unsafe { GetCurrentProcess() })?,
            uptime: unsafe { GetTickCount64() },
        };
        let mut receipt_file = open_receipt(&root.directory, &receipt_name(id), true)?;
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
            receipt_file,
            directory,
            root,
        } = self;
        drop(directory);
        root.remove_retired(&proof, receipt_file, false)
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
        let root = match WorkspaceRoot::open(profile, false) {
            Ok(root) => root,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error),
        };
        let excluded: Vec<_> = root
            .directory
            .names()?
            .into_iter()
            .filter_map(|name| receipt_id(&name))
            .collect();
        if excluded.is_empty() {
            return Ok(Self::default());
        }
        let uptime = unsafe { GetTickCount64() };
        let mut records = Vec::new();
        for &id in &excluded {
            let mut file = open_receipt(&root.directory, &receipt_name(id), false)?;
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

    pub(in crate::windows_app) fn reclaim_retired(&mut self) -> io::Result<()> {
        if let Some(root) = &self.root {
            for (retired, receipt, file) in self.records.drain(..) {
                root.remove_retired(&receipt, file, retired)?;
            }
        }
        Ok(())
    }
}

impl WorkspaceRoot {
    fn open(profile: &Path, create: bool) -> io::Result<Self> {
        if !profile.is_absolute()
            || profile
                .components()
                .any(|component| component == Component::ParentDir)
        {
            return Err(invalid_workspace());
        }
        let ancestors: Vec<_> = profile.ancestors().collect();
        let mut ancestors = ancestors.into_iter().rev();
        let anchor = ancestors.next().ok_or_else(invalid_workspace)?;
        let mut profile_handles = vec![Directory::open_anchor(anchor)?];
        for ancestor in ancestors {
            let parent = profile_handles.last().expect("the profile root is open");
            let name = ancestor.file_name().ok_or_else(invalid_workspace)?;
            profile_handles.push(parent.open_directory(name, false)?);
        }
        let profile_directory = profile_handles
            .last()
            .expect("the profile directory is open");
        let name = OsStr::new("GrokRuns");
        let directory = if create {
            profile_directory.create_directory(name, true)?
        } else {
            profile_directory.open_directory(name, false)?
        };
        Ok(Self {
            directory,
            _profile: profile_handles,
            #[cfg(test)]
            path: profile.join(name),
        })
    }

    #[cfg(test)]
    fn workspace(&self, id: Uuid) -> PathBuf {
        self.path.join(id.to_string())
    }

    #[cfg(test)]
    fn receipt(&self, id: Uuid) -> PathBuf {
        self.path.join(receipt_name(id))
    }

    fn reclaim(&self, panel: Option<&ProcessIdentity>) {
        let Ok(names) = self.directory.names() else {
            return;
        };
        let uptime = unsafe { GetTickCount64() };
        for name in names {
            let Some(id) = receipt_id(&name) else {
                continue;
            };
            // The creator holds an exclusive, non-inherited receipt handle
            // until its active workspace is retired or its process exits.
            let Ok(mut file) = open_receipt(&self.directory, &name, false) else {
                continue;
            };
            let Ok((retired, receipt)) = read_receipt(&mut file) else {
                continue;
            };
            if receipt.id == id
                && receipt.can_reclaim(retired, uptime, panel)
                && self.remove_retired(&receipt, file, retired).is_err()
            {
                tracing::warn!("Could not recover a retired Grok Build meeting workspace.");
            }
        }
    }

    fn remove_retired(&self, receipt: &Receipt, mut record: File, retired: bool) -> io::Result<()> {
        if !retired {
            mark_retired(&mut record)?;
        }
        let name = receipt.id.to_string();
        let workspace = match self.directory.open_directory(OsStr::new(&name), true) {
            Ok(directory) => {
                if directory_identity(directory.file())? != receipt.directory {
                    return Err(invalid_workspace());
                }
                remove_tree(directory)?
            }
            // An absent leaf offers no handle to guard against replacement.
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        // The exact workspace is delete-pending and its name remains occupied
        // until this handle closes. Retire the external record under that pin.
        delete_by_handle(&record)?;
        drop(record);
        drop(workspace);
        Ok(())
    }
}

impl Receipt {
    fn can_reclaim(&self, retired: bool, uptime: u64, panel: Option<&ProcessIdentity>) -> bool {
        // Kernel uptime only proves a restart when it is strictly lower.
        retired || uptime < self.uptime || panel == Some(&self.panel)
    }
}

fn receipt_name(id: Uuid) -> OsString {
    OsString::from(format!("{RECEIPT_PREFIX}{id}"))
}

fn receipt_id(name: &OsStr) -> Option<Uuid> {
    let text = name.to_str()?.strip_prefix(RECEIPT_PREFIX)?;
    let id = Uuid::parse_str(text).ok()?;
    (id.get_version_num() == 4 && id.to_string() == text).then_some(id)
}

fn open_receipt(root: &Directory, name: &OsStr, create: bool) -> io::Result<File> {
    let file = root.open_receipt(name, create)?;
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

fn remove_tree(directory: Directory) -> io::Result<Directory> {
    let mut directories = vec![(directory.names()?.into_iter(), directory)];
    loop {
        let (names, directory) = directories.last_mut().expect("the directory is open");
        if let Some(name) = names.next() {
            let child = directory.open_for_deletion(&name)?;
            if ordinary_metadata(&child)?.is_dir() {
                let child = Directory::from_file(child)?;
                directories.push((child.names()?.into_iter(), child));
            } else {
                delete_by_handle(&child)?;
            }
        } else {
            let (_, directory) = directories.pop().expect("the directory is open");
            delete_by_handle(directory.file())?;
            if directories.is_empty() {
                return Ok(directory);
            }
        }
    }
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
    fn desktop_cleanup_reports_replacement_and_retries_under_the_same_receipt() {
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().join("Freely/Desktop");
        fs::create_dir_all(&profile).unwrap();
        let mut workspace = GrokWorkspace::create(&profile).unwrap();
        let id = workspace.id();
        let path = workspace.root.workspace(id);
        let receipt = workspace.root.receipt(id);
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
        let original = directory.path().join("original");
        fs::rename(&path, &original).unwrap();
        fs::create_dir(&path).unwrap();
        let replacement = path.join("private.bin");
        fs::write(&replacement, "keep").unwrap();

        assert!(scope.reclaim_retired().is_err());
        assert_eq!(scope.excluded(), &[id]);
        assert!(receipt.is_file());
        assert_eq!(fs::read(&replacement).unwrap(), b"keep");
        drop(scope);

        let preserved = directory.path().join("replacement");
        fs::rename(&path, &preserved).unwrap();
        fs::rename(original, &path).unwrap();
        let mut retry = GrokDataCleanup::prepare(&profile).unwrap();
        assert_eq!(retry.excluded(), &[id]);
        retry.reclaim_retired().unwrap();
        assert!(!path.exists());
        assert!(!receipt.exists());
        assert_eq!(fs::read(preserved.join("private.bin")).unwrap(), b"keep");
    }
}
