use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use uuid::Uuid;

const RECEIPT_DIRECTORY: &str = "GrokGroupReceipts";
const RECEIPT_PREFIX: &str = "v1.";

/// This file deliberately outlives an owner that never proves group retirement.
pub(crate) struct MacGrokReceipt {
    path: PathBuf,
    file: File,
}

impl MacGrokReceipt {
    pub(crate) fn record(profile: &Path, group: libc::pid_t, cookie: Uuid) -> io::Result<Self> {
        validate_directory(profile)?;
        let root = profile.join(RECEIPT_DIRECTORY);
        match DirBuilder::new().mode(0o700).create(&root) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        validate_directory(&root)?;
        // An empty, exclusive file publishes the complete record atomically.
        let path = receipt_path(&root, group, cookie)?;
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

fn receipt_path(root: &Path, group: libc::pid_t, cookie: Uuid) -> io::Result<PathBuf> {
    if group <= 1 || cookie.get_version_num() != 4 {
        return Err(invalid_receipt());
    }
    let boot = boot_session()?;
    Ok(root.join(format!("{RECEIPT_PREFIX}{boot}.{group}.{cookie}")))
}

/// Resolve group receipts after acquiring the session ownership lock.
/// Only completed receipts are removed. Their workspaces remain in place.
pub fn mac_grok_receipts_clear(profile: &Path) -> io::Result<bool> {
    if !directory_exists(profile)? {
        return Ok(true);
    }
    let root = profile.join(RECEIPT_DIRECTORY);
    if !directory_exists(&root)? {
        return Ok(true);
    }
    let boot = boot_session()?;
    receipts_clear(&root, boot, group_exists)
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
