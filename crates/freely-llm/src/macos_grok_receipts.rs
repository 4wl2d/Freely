use freely_storage::{
    MAC_GROK_GROUP_RECEIPTS_DIRECTORY as RECEIPT_DIRECTORY, MAC_GROK_MANAGED_WORKSPACES_DIRECTORY,
};
use std::ffi::{CStr, CString, OsStr};
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use uuid::Uuid;

const RECEIPT_PREFIX: &str = "v1.";
const WORKSPACE_PREFIX: &str = "workspace.v2.";
const LEGACY_WORKSPACE_PREFIX: &str = "workspace.v1.";
const QUARANTINE_DIRECTORY: &str = "QuarantineV2";

pub(crate) fn managed_workspace_root(profile: &Path) -> PathBuf {
    profile
        .join("GrokRuns")
        .join(MAC_GROK_MANAGED_WORKSPACES_DIRECTORY)
}

/// This file deliberately outlives an owner that never proves group retirement.
pub(crate) struct MacGrokReceipt {
    path: PathBuf,
    file: File,
}

impl MacGrokReceipt {
    pub(crate) fn record(profile: &Path, group: libc::pid_t, cookie: Uuid) -> io::Result<Self> {
        Self::create(receipt_path(&receipt_directory(profile)?, group, cookie)?)
    }

    fn create(path: PathBuf) -> io::Result<Self> {
        // An empty, exclusive file publishes the complete record atomically.
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)?;
        validate_file(&file.metadata()?)?;
        Ok(Self { path, file })
    }

    pub(crate) fn verify(profile: &Path, group: libc::pid_t, cookie: Uuid) -> io::Result<()> {
        validate_directory(profile)?;
        let root = profile.join(RECEIPT_DIRECTORY);
        validate_directory(&root)?;
        let path = receipt_path(&root, group, cookie)?;
        validate_file(&fs::symlink_metadata(path)?)
    }

    pub(crate) fn forget(self) -> io::Result<()> {
        remove_proven_receipt(&self.path, &self.file.metadata()?)
    }
}

/// Published before the first file in a new Desktop Grok request workspace.
pub(crate) struct MacGrokWorkspace {
    pub(crate) id: Uuid,
    profile: PathBuf,
    identity: WorkspaceIdentity,
    receipt: MacGrokReceipt,
    directory: File,
}

impl MacGrokWorkspace {
    pub(crate) fn create(profile: &Path, id: Uuid) -> io::Result<(PathBuf, Self)> {
        let base = open_directory(profile)?;
        let runs = create_private_child(&base, c"GrokRuns", false)?;
        let managed = create_private_child(&runs, &managed_directory_name()?, false)?;
        let name = CString::new(id.to_string()).map_err(|_| invalid_receipt())?;
        let workspace = create_private_child(&managed, &name, true)?;
        let identity = WorkspaceIdentity::read(&workspace.metadata()?)?;
        let path = managed_workspace_root(profile)
            .canonicalize()?
            .join(id.to_string());
        if workspace_identity(profile, id, &path)? != identity {
            return Err(invalid_receipt());
        }
        let root = receipt_directory(profile)?;
        let receipt = MacGrokReceipt::create(identity.receipt_path(&root, id, WORKSPACE_PREFIX))?;
        // Persist the owner before allowing any payload to reach this path.
        receipt.file.sync_all()?;
        sync_directory(&root)?;
        sync_directory(profile)?;
        Ok((
            path,
            Self {
                id,
                profile: profile.to_path_buf(),
                identity,
                receipt,
                directory: workspace,
            },
        ))
    }

    pub(crate) fn prepare(&self, config: &[u8]) -> io::Result<File> {
        let home = create_private_child(&self.directory, c"home", true)?;
        let work = create_private_child(&self.directory, c"work", true)?;
        write_private_child(&home, c"config.toml", config)?;
        Ok(work)
    }

    pub(crate) fn write_payload(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        if Path::new(name).file_name() != Some(OsStr::new(name)) {
            return Err(invalid_receipt());
        }
        let name = CString::new(name).map_err(|_| invalid_receipt())?;
        write_private_child(&self.directory, &name, bytes)
    }

    pub(crate) fn verify_working_directory(
        profile: &Path,
        id: Uuid,
        work_path: &Path,
    ) -> io::Result<()> {
        if work_path.file_name() != Some(OsStr::new("work")) {
            return Err(invalid_receipt());
        }
        let path = work_path.parent().ok_or_else(invalid_receipt)?;
        let identity = workspace_identity(profile, id, path)?;
        let base = open_directory(profile)?;
        let managed = open_managed_root(&base)?.ok_or_else(invalid_receipt)?;
        let name = CString::new(id.to_string()).map_err(|_| invalid_receipt())?;
        let workspace = open_child_directory(&managed, &name)?;
        if !identity.matches(&workspace.metadata()?)? {
            return Err(invalid_receipt());
        }
        let expected = open_child_directory(&workspace, c"work")?;
        let actual = open_directory(Path::new("."))?;
        if !WorkspaceIdentity::read(&expected.metadata()?)?.matches(&actual.metadata()?)? {
            return Err(invalid_receipt());
        }
        let root = profile.join(RECEIPT_DIRECTORY);
        validate_directory(&root)?;
        validate_file(&fs::symlink_metadata(identity.receipt_path(
            &root,
            id,
            WORKSPACE_PREFIX,
        ))?)
    }

    pub(crate) fn reclaim(self) -> io::Result<()> {
        if !self.identity.remove(&self.profile, self.id)? {
            return Err(invalid_receipt());
        }
        self.receipt.forget()
    }
}

fn write_private_child(parent: &File, name: &CStr, bytes: &[u8]) -> io::Result<()> {
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_int,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut file = unsafe { File::from_raw_fd(fd) };
    file.write_all(bytes)
}

#[derive(PartialEq, Eq)]
struct WorkspaceIdentity {
    device: u64,
    inode: u64,
    birth_ns: u128,
}

impl WorkspaceIdentity {
    fn read(metadata: &Metadata) -> io::Result<Self> {
        let birth_ns = metadata
            .created()?
            .duration_since(UNIX_EPOCH)
            .map_err(|_| invalid_receipt())?
            .as_nanos();
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            birth_ns,
        })
    }

    fn receipt_path(&self, root: &Path, id: Uuid, prefix: &str) -> PathBuf {
        root.join(format!(
            "{prefix}{id}.{}.{}.{}",
            self.device, self.inode, self.birth_ns
        ))
    }

    fn remove(&self, profile: &Path, id: Uuid) -> io::Result<bool> {
        let profile = open_directory(profile)?;
        let receipts_name = CString::new(RECEIPT_DIRECTORY).map_err(|_| invalid_receipt())?;
        let receipts = open_child_directory(&profile, &receipts_name)?;
        let quarantine = quarantine_directory(&receipts)?;
        let runs = open_managed_root(&profile)?;
        let name = CString::new(id.to_string()).map_err(|_| invalid_receipt())?;
        if let Some(result) = self.retire_quarantined(&quarantine, runs.as_ref(), &name)? {
            return Ok(result);
        }
        let Some(runs) = runs else {
            profile.sync_all()?;
            return Ok(true);
        };
        let workspace = match open_child_directory(&runs, &name) {
            Ok(workspace) => workspace,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                runs.sync_all()?;
                return Ok(true);
            }
            Err(error) if matches!(error.raw_os_error(), Some(libc::ENOTDIR | libc::ELOOP)) => {
                return Ok(false);
            }
            Err(error) => return Err(error),
        };
        if !self.matches(&workspace.metadata()?)? {
            return Ok(false);
        }
        // A rename may move a different inode after the source was opened.
        // Only the actual destination is allowed to authorize deletion.
        match rename_exclusive(&runs, &name, &quarantine, &name) {
            Ok(()) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::AlreadyExists | io::ErrorKind::NotFound
                ) =>
            {
                return Ok(false);
            }
            Err(error) => return Err(error),
        }
        self.retire_quarantined(&quarantine, Some(&runs), &name)
            .map(|result| result.unwrap_or(false))
    }

    fn retire_quarantined(
        &self,
        quarantine: &File,
        runs: Option<&File>,
        name: &CStr,
    ) -> io::Result<Option<bool>> {
        let moved = match open_child_directory(quarantine, name) {
            Ok(moved) => Some(moved),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) if matches!(error.raw_os_error(), Some(libc::ENOTDIR | libc::ELOOP)) => None,
            Err(error) => return Err(error),
        };
        if let Some(moved) = moved {
            if self.matches(&moved.metadata()?)? {
                // Keep the move recoverable before removing any files.
                quarantine.sync_all()?;
                if let Some(runs) = runs {
                    runs.sync_all()?;
                }
                // Workspace writers have retired and the ordinary path no
                // longer reaches this reserved quarantine tree.
                clear_directory(&moved, self.device)?;
                unlink_child(quarantine, name, libc::AT_REMOVEDIR)?;
                quarantine.sync_all()?;
                return Ok(Some(true));
            }
        }
        if let Some(runs) = runs {
            if rename_exclusive(quarantine, name, runs, name).is_ok() {
                runs.sync_all()?;
                quarantine.sync_all()?;
            }
        }
        Ok(Some(false))
    }

    fn matches(&self, metadata: &Metadata) -> io::Result<bool> {
        Ok(metadata.is_dir() && private_mode(metadata, 0o700) && *self == Self::read(metadata)?)
    }
}

fn open_managed_root(profile: &File) -> io::Result<Option<File>> {
    let name = managed_directory_name()?;
    let result = open_child_directory(profile, c"GrokRuns").and_then(|runs| {
        if !private_mode(&runs.metadata()?, 0o700) {
            return Err(invalid_receipt());
        }
        open_child_directory(&runs, &name)
    });
    match result {
        Ok(managed) if private_mode(&managed.metadata()?, 0o700) => Ok(Some(managed)),
        Ok(_) => Err(invalid_receipt()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn managed_directory_name() -> io::Result<CString> {
    CString::new(MAC_GROK_MANAGED_WORKSPACES_DIRECTORY).map_err(|_| invalid_receipt())
}

fn quarantine_directory(receipts: &File) -> io::Result<File> {
    let name = CString::new(QUARANTINE_DIRECTORY).map_err(|_| invalid_receipt())?;
    create_private_child(receipts, &name, false)
}

fn create_private_child(parent: &File, name: &CStr, exclusive: bool) -> io::Result<File> {
    if !private_mode(&parent.metadata()?, 0o700) {
        return Err(invalid_receipt());
    }
    let created = unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) };
    if created != 0 {
        let error = io::Error::last_os_error();
        if exclusive || error.kind() != io::ErrorKind::AlreadyExists {
            return Err(error);
        }
    }
    let directory = open_child_directory(parent, name)?;
    if !private_mode(&directory.metadata()?, 0o700) {
        return Err(invalid_receipt());
    }
    if created == 0 {
        parent.sync_all()?;
    }
    Ok(directory)
}

fn rename_exclusive(from: &File, source: &CStr, to: &File, target: &CStr) -> io::Result<()> {
    if unsafe {
        libc::renameatx_np(
            from.as_raw_fd(),
            source.as_ptr(),
            to.as_raw_fd(),
            target.as_ptr(),
            libc::RENAME_EXCL,
        )
    } == 0
    {
        return Ok(());
    }
    Err(io::Error::last_os_error())
}

fn open_directory(path: &Path) -> io::Result<File> {
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)?;
    if !private_mode(&directory.metadata()?, 0o700) {
        return Err(invalid_receipt());
    }
    Ok(directory)
}

fn sync_directory(path: &Path) -> io::Result<()> {
    open_directory(path)?.sync_all()
}

fn open_child_directory(parent: &File, name: &CStr) -> io::Result<File> {
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

struct DirectoryStream(*mut libc::DIR);

impl Drop for DirectoryStream {
    fn drop(&mut self) {
        unsafe { libc::closedir(self.0) };
    }
}

fn clear_directory(directory: &File, device: u64) -> io::Result<()> {
    let fd = directory.try_clone()?;
    let stream = unsafe { libc::fdopendir(fd.as_raw_fd()) };
    if stream.is_null() {
        return Err(io::Error::last_os_error());
    }
    let _ = fd.into_raw_fd(); // closedir now owns the duplicate.
    let stream = DirectoryStream(stream);
    loop {
        let entry = unsafe {
            *libc::__error() = 0;
            libc::readdir(stream.0)
        };
        if entry.is_null() {
            let error = unsafe { *libc::__error() };
            return if error == 0 {
                Ok(())
            } else {
                Err(io::Error::from_raw_os_error(error))
            };
        }
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        if name == c"." || name == c".." {
            continue;
        }
        match open_child_directory(directory, name) {
            Ok(child) => {
                if child.metadata()?.dev() != device {
                    return Err(invalid_receipt());
                }
                clear_directory(&child, device)?;
                unlink_child(directory, name, libc::AT_REMOVEDIR)?;
            }
            Err(error) if matches!(error.raw_os_error(), Some(libc::ENOTDIR | libc::ELOOP)) => {
                unlink_child(directory, name, 0)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
}

fn unlink_child(parent: &File, name: &CStr, flags: libc::c_int) -> io::Result<()> {
    if unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), flags) } == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::NotFound {
        return Ok(());
    }
    Err(error)
}

fn workspace_identity(profile: &Path, id: Uuid, path: &Path) -> io::Result<WorkspaceIdentity> {
    validate_directory(profile)?;
    validate_directory(&profile.join("GrokRuns"))?;
    let managed = managed_workspace_root(profile);
    validate_directory(&managed)?;
    if id.get_version_num() != 4 || managed.canonicalize()?.join(id.to_string()) != path {
        return Err(invalid_receipt());
    }
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || !private_mode(&metadata, 0o700) {
        return Err(invalid_receipt());
    }
    WorkspaceIdentity::read(&metadata)
}

fn receipt_directory(profile: &Path) -> io::Result<PathBuf> {
    validate_directory(profile)?;
    let path = profile.join(RECEIPT_DIRECTORY);
    match DirBuilder::new().mode(0o700).create(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    validate_directory(&path)?;
    Ok(path)
}

fn receipt_path(root: &Path, group: libc::pid_t, cookie: Uuid) -> io::Result<PathBuf> {
    if group <= 1 || cookie.get_version_num() != 4 {
        return Err(invalid_receipt());
    }
    let boot = boot_session()?;
    Ok(root.join(format!("{RECEIPT_PREFIX}{boot}.{group}.{cookie}")))
}

/// Resolve group receipts under the Desktop Session or Grok Settings role lease.
pub fn mac_grok_receipts_clear(profile: &Path) -> io::Result<bool> {
    mac_grok_cleanup_exclusions(profile).map(|result| result.is_some())
}

/// Recover exact workspaces and retain their IDs for the caller's cleanup plan.
/// A potentially live group prevents explicit data cleanup.
pub fn mac_grok_cleanup_exclusions(profile: &Path) -> io::Result<Option<Vec<Uuid>>> {
    if !directory_exists(profile)? {
        return Ok(Some(Vec::new()));
    }
    let root = profile.join(RECEIPT_DIRECTORY);
    if !directory_exists(&root)? {
        return Ok(Some(Vec::new()));
    }
    let boot = boot_session()?;
    reclaim_retired_workspaces(profile, &root, boot, group_exists)
}

fn reclaim_retired_workspaces(
    profile: &Path,
    root: &Path,
    boot: Uuid,
    group_exists: impl FnMut(libc::pid_t) -> io::Result<bool>,
) -> io::Result<Option<Vec<Uuid>>> {
    if !receipts_clear(root, boot, group_exists)? {
        return Ok(None);
    }
    reclaim_workspaces(profile, root).map(Some)
}

fn reclaim_workspaces(profile: &Path, root: &Path) -> io::Result<Vec<Uuid>> {
    let mut legacy_exclusions = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let Some((prefix, id, identity)) = parse_workspace_receipt(&entry.file_name())? else {
            continue;
        };
        let receipt = entry.path();
        if receipt != identity.receipt_path(root, id, prefix) {
            return Err(invalid_receipt());
        }
        let metadata = fs::symlink_metadata(&receipt)?;
        validate_file(&metadata)?;
        if prefix == LEGACY_WORKSPACE_PREFIX {
            // Keep prior markers for the top-level UUID layout out of the
            // generic reset. New workspaces are independently isolated.
            legacy_exclusions.push(id);
        } else if identity.remove(profile, id)? {
            remove_proven_receipt(&receipt, &metadata)?;
        }
    }
    Ok(legacy_exclusions)
}

fn parse_workspace_receipt(
    name: &OsStr,
) -> io::Result<Option<(&'static str, Uuid, WorkspaceIdentity)>> {
    let Some((prefix, fields)) = [WORKSPACE_PREFIX, LEGACY_WORKSPACE_PREFIX]
        .into_iter()
        .find_map(|prefix| {
            name.as_bytes()
                .strip_prefix(prefix.as_bytes())
                .map(|fields| (prefix, fields))
        })
    else {
        return Ok(None);
    };
    let fields = std::str::from_utf8(fields).map_err(|_| invalid_receipt())?;
    let (id, fields) = fields.split_once('.').ok_or_else(invalid_receipt)?;
    let (device, fields) = fields.split_once('.').ok_or_else(invalid_receipt)?;
    let (inode, birth_ns) = fields.split_once('.').ok_or_else(invalid_receipt)?;
    let id = parse_uuid(id)?;
    if id.get_version_num() != 4 {
        return Err(invalid_receipt());
    }
    let identity = WorkspaceIdentity {
        device: device.parse().map_err(|_| invalid_receipt())?,
        inode: inode.parse().map_err(|_| invalid_receipt())?,
        birth_ns: birth_ns.parse().map_err(|_| invalid_receipt())?,
    };
    Ok(Some((prefix, id, identity)))
}

fn receipts_clear(
    root: &Path,
    boot: Uuid,
    mut group_exists: impl FnMut(libc::pid_t) -> io::Result<bool>,
) -> io::Result<bool> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let Some((receipt_boot, group)) = parse_receipt(&entry.file_name())? else {
            continue;
        };
        let path = entry.path();
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        validate_file(&metadata)?;
        if receipt_boot == boot && group_exists(group)? {
            return Ok(false);
        }
        remove_proven_receipt(&path, &metadata)?;
    }
    Ok(true)
}

fn remove_proven_receipt(path: &Path, observed: &Metadata) -> io::Result<()> {
    let actual = fs::symlink_metadata(path)?;
    validate_file(&actual)?;
    if (actual.dev(), actual.ino()) != (observed.dev(), observed.ino()) {
        return Err(invalid_receipt());
    }
    fs::remove_file(path)
}

fn parse_receipt(name: &OsStr) -> io::Result<Option<(Uuid, libc::pid_t)>> {
    let Some(fields) = name.as_bytes().strip_prefix(RECEIPT_PREFIX.as_bytes()) else {
        return Ok(None);
    };
    let fields = std::str::from_utf8(fields).map_err(|_| invalid_receipt())?;
    let (boot, fields) = fields.split_once('.').ok_or_else(invalid_receipt)?;
    let (group, receipt) = fields.split_once('.').ok_or_else(invalid_receipt)?;
    let boot = parse_uuid(boot)?;
    let receipt = parse_uuid(receipt)?;
    let id = group
        .parse::<libc::pid_t>()
        .map_err(|_| invalid_receipt())?;
    if id <= 1 || id.to_string() != group || receipt.get_version_num() != 4 {
        return Err(invalid_receipt());
    }
    Ok(Some((boot, id)))
}

fn parse_uuid(text: &str) -> io::Result<Uuid> {
    let id = Uuid::parse_str(text).map_err(|_| invalid_receipt())?;
    if id.is_nil() || !id.hyphenated().to_string().eq_ignore_ascii_case(text) {
        return Err(invalid_receipt());
    }
    Ok(id)
}

fn boot_session() -> io::Result<Uuid> {
    // Darwin exports kern.bootsessionuuid as a read-only NUL-terminated string.
    let mut bytes = [0u8; 37];
    let mut length = bytes.len();
    let result = unsafe {
        libc::sysctlbyname(
            c"kern.bootsessionuuid".as_ptr(),
            bytes.as_mut_ptr().cast(),
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    if length != bytes.len() || bytes[36] != 0 {
        return Err(invalid_receipt());
    }
    let text = std::str::from_utf8(&bytes[..36]).map_err(|_| invalid_receipt())?;
    parse_uuid(text)
}

fn group_exists(group: libc::pid_t) -> io::Result<bool> {
    // Zero only queries group existence. A recycled group may conservatively
    // delay recovery, but an existing group cannot yield ESRCH.
    if unsafe { libc::kill(-group, 0) } == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::ESRCH) => Ok(false),
        Some(libc::EPERM) => Ok(true),
        _ => Err(error),
    }
}

fn directory_exists(path: &Path) -> io::Result<bool> {
    match validate_directory(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn validate_directory(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || !private_mode(&metadata, 0o700) {
        return Err(invalid_receipt());
    }
    Ok(())
}

fn validate_file(metadata: &Metadata) -> io::Result<()> {
    if !metadata.is_file()
        || !private_mode(metadata, 0o600)
        || metadata.len() != 0
        || metadata.nlink() != 1
    {
        return Err(invalid_receipt());
    }
    Ok(())
}

fn private_mode(metadata: &Metadata, mode: u32) -> bool {
    metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & 0o7777 == mode
}

fn invalid_receipt() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Invalid Grok group receipt")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn private_test_profile(directory: &tempfile::TempDir) -> PathBuf {
        let profile = directory.path().join("Freely").join("Desktop");
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&profile)
            .unwrap();
        profile.canonicalize().unwrap()
    }

    fn quarantine_fixture(profile: &Path) -> (MacGrokWorkspace, PathBuf, File, File) {
        let runs = managed_workspace_root(profile);
        let (workspace, owner) = MacGrokWorkspace::create(profile, Uuid::new_v4()).unwrap();
        let receipts = open_directory(&profile.join(RECEIPT_DIRECTORY)).unwrap();
        let quarantine = quarantine_directory(&receipts).unwrap();
        (owner, workspace, open_directory(&runs).unwrap(), quarantine)
    }

    #[test]
    fn creating_managed_workspaces_refuses_symlink_parents_without_creating_children() {
        for managed_link in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let profile = private_test_profile(&dir);
            let outside = dir.path().join("unrelated");
            fs::create_dir(&outside).unwrap();
            let runs = profile.join("GrokRuns");
            let alias = if managed_link {
                DirBuilder::new().mode(0o700).create(&runs).unwrap();
                managed_workspace_root(&profile)
            } else {
                runs
            };
            std::os::unix::fs::symlink(&outside, alias).unwrap();

            assert!(MacGrokWorkspace::create(&profile, Uuid::new_v4()).is_err());
            assert!(fs::read_dir(outside).unwrap().next().is_none());
            assert!(!profile.join(RECEIPT_DIRECTORY).exists());
        }
    }

    #[test]
    fn staging_writes_only_to_the_held_workspace_after_path_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let profile = private_test_profile(&dir);
        let (path, owner) = MacGrokWorkspace::create(&profile, Uuid::new_v4()).unwrap();
        let moved = path.with_file_name("actual-owned-directory");
        fs::rename(&path, &moved).unwrap();
        let outside = dir.path().join("unrelated");
        fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, &path).unwrap();

        let work = owner.prepare(b"config contents").unwrap();
        owner
            .write_payload("freely.md", b"private instructions")
            .unwrap();
        assert_eq!(
            fs::read(moved.join("home/config.toml")).unwrap(),
            b"config contents"
        );
        assert_eq!(
            fs::read(moved.join("freely.md")).unwrap(),
            b"private instructions"
        );
        assert_eq!(
            work.metadata().unwrap().ino(),
            fs::metadata(moved.join("work")).unwrap().ino()
        );
        assert!(fs::read_dir(&outside).unwrap().next().is_none());

        let outside_file = outside.join("personal.json");
        fs::write(&outside_file, b"unrelated data").unwrap();
        std::os::unix::fs::symlink(&outside_file, moved.join("prompt.json")).unwrap();
        assert!(owner
            .write_payload("prompt.json", b"private request")
            .is_err());
        assert_eq!(fs::read(outside_file).unwrap(), b"unrelated data");
    }

    #[test]
    fn recovery_preserves_replaced_uuid_across_an_interrupted_explicit_reset() {
        let dir = tempfile::tempdir().unwrap();
        let profile = private_test_profile(&dir);
        let (owner, workspace, runs, quarantine) = quarantine_fixture(&profile);
        let id = owner.id;
        let name = CString::new(id.to_string()).unwrap();
        let receipt = owner.receipt.path.clone();
        fs::write(workspace.join("prompt.json"), b"prior private payload").unwrap();
        rename_exclusive(&runs, &name, &quarantine, &name).unwrap();
        let legacy_runs = profile.join("GrokRuns");
        let legacy = legacy_runs.join(Uuid::new_v4().to_string());
        fs::create_dir_all(legacy.join("work")).unwrap();
        fs::write(legacy.join("work/cache.json"), b"legacy data").unwrap();
        let prior_id = Uuid::new_v4();
        let prior = legacy_runs.join(prior_id.to_string());
        DirBuilder::new().mode(0o700).create(&prior).unwrap();
        fs::write(prior.join("personal.json"), b"earlier marked data").unwrap();
        let prior_identity =
            WorkspaceIdentity::read(&fs::symlink_metadata(&prior).unwrap()).unwrap();
        MacGrokReceipt::create(prior_identity.receipt_path(
            &profile.join(RECEIPT_DIRECTORY),
            prior_id,
            LEGACY_WORKSPACE_PREFIX,
        ))
        .unwrap();
        drop(owner);

        let first_reset = mac_grok_cleanup_exclusions(&profile).unwrap().unwrap();
        assert_eq!(first_reset, [prior_id]);
        drop(first_reset); // The first cleanup stops before applying its plan.
        assert!(!receipt.exists());
        assert!(!profile
            .join(RECEIPT_DIRECTORY)
            .join(QUARANTINE_DIRECTORY)
            .join(id.to_string())
            .exists());
        // The name was vacant when the receipt was removed.
        DirBuilder::new().mode(0o700).create(&workspace).unwrap();
        fs::write(workspace.join("personal.json"), b"replacement").unwrap();
        let retry = mac_grok_cleanup_exclusions(&profile).unwrap().unwrap();
        assert_eq!(retry, [prior_id]);
        freely_storage::validate_desktop_cleanup_files_excluding_grok_runs(&profile, &retry)
            .unwrap();
        freely_storage::clear_desktop_files_excluding_grok_runs(&profile, &retry).unwrap();
        assert_eq!(
            fs::read(workspace.join("personal.json")).unwrap(),
            b"replacement"
        );
        assert_eq!(
            fs::read(prior.join("personal.json")).unwrap(),
            b"earlier marked data"
        );
        assert!(!legacy.join("work/cache.json").exists());
    }

    #[test]
    fn mismatched_move_is_restored_only_without_clobbering() {
        for occupied in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let profile = private_test_profile(&dir);
            let (owner, workspace, runs, quarantine) = quarantine_fixture(&profile);
            let name = CString::new(owner.id.to_string()).unwrap();
            let original = workspace.with_file_name("moved-original");
            fs::rename(&workspace, &original).unwrap();
            DirBuilder::new().mode(0o700).create(&workspace).unwrap();
            fs::write(workspace.join("personal.txt"), b"raced replacement").unwrap();
            // Model a replacement between validating the original and rename.
            rename_exclusive(&runs, &name, &quarantine, &name).unwrap();
            if occupied {
                DirBuilder::new().mode(0o700).create(&workspace).unwrap();
                fs::write(workspace.join("new.txt"), b"new racing path").unwrap();
            }

            assert!(!owner.identity.remove(&profile, owner.id).unwrap());
            assert!(original.is_dir());
            if occupied {
                let staged = profile
                    .join(RECEIPT_DIRECTORY)
                    .join(QUARANTINE_DIRECTORY)
                    .join(owner.id.to_string());
                assert!(staged.join("personal.txt").is_file());
                assert!(workspace.join("new.txt").is_file());
            } else {
                assert!(workspace.join("personal.txt").is_file());
            }
        }
    }

    #[test]
    fn removal_uses_the_verified_open_directory_after_rename() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("candidate");
        let moved = root.path().join("moved");
        DirBuilder::new().mode(0o700).create(&path).unwrap();
        fs::write(path.join("prompt.json"), b"private test payload").unwrap();
        let owned = open_directory(&path).unwrap();
        let device = owned.metadata().unwrap().dev();
        fs::rename(&path, &moved).unwrap();
        DirBuilder::new().mode(0o700).create(&path).unwrap();
        fs::write(path.join("personal.txt"), b"preserve").unwrap();
        clear_directory(&owned, device).unwrap();
        assert!(!moved.join("prompt.json").exists());
        assert!(path.join("personal.txt").is_file());
    }

    #[test]
    fn recovery_reclaims_only_retired_and_still_owned_workspaces() {
        let directory = tempfile::tempdir().unwrap();
        let profile = private_test_profile(&directory);
        let runs = managed_workspace_root(&profile);
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&runs)
            .unwrap();
        let make_workspace = || {
            let id = Uuid::new_v4();
            let path = runs.join(id.to_string());
            DirBuilder::new().mode(0o700).create(&path).unwrap();
            (id, path)
        };

        let owned_id = Uuid::new_v4();
        let (owned, _) = MacGrokWorkspace::create(&profile, owned_id).unwrap();
        fs::write(owned.join("prompt.json"), b"private test payload").unwrap();
        let (staged, _) = MacGrokWorkspace::create(&profile, Uuid::new_v4()).unwrap();
        fs::write(staged.join("freely.md"), b"staged before launch").unwrap();
        let (_, legacy) = make_workspace();
        fs::write(legacy.join("freely.md"), b"unmarked").unwrap();
        std::os::unix::fs::symlink(&legacy, owned.join("outside")).unwrap();

        let (replaced, _) = MacGrokWorkspace::create(&profile, Uuid::new_v4()).unwrap();
        let moved = runs.join("moved");
        fs::rename(&replaced, moved).unwrap();
        DirBuilder::new().mode(0o700).create(&replaced).unwrap();
        fs::write(replaced.join("personal.txt"), b"preserve").unwrap();

        let (symlink, _) = MacGrokWorkspace::create(&profile, Uuid::new_v4()).unwrap();
        fs::remove_dir(&symlink).unwrap();
        std::os::unix::fs::symlink(&legacy, &symlink).unwrap();

        let root = profile.join(RECEIPT_DIRECTORY);
        let boot = Uuid::new_v4();
        MacGrokReceipt::create(root.join(format!("{RECEIPT_PREFIX}{boot}.42.{owned_id}"))).unwrap();
        assert!(
            reclaim_retired_workspaces(&profile, &root, boot, |_| Ok(true))
                .unwrap()
                .is_none()
        );
        assert!(owned.join("prompt.json").is_file());
        assert!(staged.join("freely.md").is_file());
        let excluded = reclaim_retired_workspaces(&profile, &root, boot, |_| Ok(false))
            .unwrap()
            .unwrap();
        assert!(excluded.is_empty());
        assert!(!owned.exists());
        assert!(!staged.exists());
        assert!(legacy.join("freely.md").is_file());
        assert!(replaced.join("personal.txt").is_file());
        assert!(fs::symlink_metadata(symlink).unwrap().is_symlink());
    }

    #[test]
    fn receipt_names_only_accept_unambiguous_group_ids() {
        let boot = Uuid::new_v4();
        let ticket = Uuid::new_v4();
        let name = format!("{RECEIPT_PREFIX}{boot}.42.{ticket}");
        assert_eq!(parse_receipt(OsStr::new(&name)).unwrap(), Some((boot, 42)));
        assert_eq!(parse_receipt(OsStr::new(".DS_Store")).unwrap(), None);
        for group in ["0", "1", "-4", "+42", "042", "4000000000"] {
            let invalid = format!("{RECEIPT_PREFIX}{boot}.{group}.{ticket}");
            assert!(parse_receipt(OsStr::new(&invalid)).is_err());
        }
    }

    #[test]
    fn scans_only_probe_current_boot_and_preserve_live_receipts() {
        let root = tempfile::tempdir().unwrap();
        let boot = Uuid::new_v4();
        let records = [(boot, 42), (Uuid::new_v4(), 71)];
        for (owner, group) in records {
            let path = root.path().join(format!(
                "{RECEIPT_PREFIX}{owner}.{group}.{}",
                Uuid::new_v4()
            ));
            OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(path)
                .unwrap();
        }
        for live in [true, false] {
            let mut probes = Vec::new();
            let clear = receipts_clear(root.path(), boot, |group| {
                probes.push(group);
                Ok(live)
            })
            .unwrap();
            assert_eq!(clear, !live);
            assert_eq!(probes, [42]);
        }
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[test]
    fn scan_rejects_an_unsafe_current_boot_candidate() {
        let root = tempfile::tempdir().unwrap();
        let boot = Uuid::new_v4();
        let path = root
            .path()
            .join(format!("{RECEIPT_PREFIX}{boot}.42.{}", Uuid::new_v4()));
        std::os::unix::fs::symlink("unrelated-file", &path).unwrap();
        let result = receipts_clear(root.path(), boot, |_| panic!("unverified process group"));
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert!(fs::symlink_metadata(path).unwrap().file_type().is_symlink());
    }
}
