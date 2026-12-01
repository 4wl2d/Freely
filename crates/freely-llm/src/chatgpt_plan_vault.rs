#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "macos")]
pub use macos::MacChatGptPlanVault;
#[cfg(target_os = "windows")]
pub use windows::WindowsChatGptPlanVault;
#[cfg(target_os = "windows")]
pub(crate) use windows::{prepare_private_directory, verify_private_directory};

use crate::{ChatGptPlanVaultError, ChatGptStoredPlan};
use std::fs::{self, File, Metadata, OpenOptions};
use std::path::Path;
#[cfg(target_os = "windows")]
use std::path::PathBuf;
use uuid::Uuid;

const VAULT_DIRECTORY: &str = "ChatGptPlan";

fn validate_record(bytes: &[u8]) -> Result<(), ChatGptPlanVaultError> {
    if bytes.is_empty() || bytes.len() > ChatGptStoredPlan::MAXIMUM_RECORD_BYTES {
        return Err(ChatGptPlanVaultError);
    }
    Ok(())
}

/// One file description owns the vault lease. The path stays in place across
/// restarts and must not be unlinked to release the lock.
struct OwnerLease {
    _lock: File,
    #[cfg(target_os = "windows")]
    _directory_handle: File,
    #[cfg(target_os = "windows")]
    directory: PathBuf,
}

impl OwnerLease {
    fn acquire(app_data_dir: &Path, account_id: Uuid) -> Result<Self, ChatGptPlanVaultError> {
        if !app_data_dir.is_absolute() || account_id.is_nil() {
            return Err(ChatGptPlanVaultError);
        }
        create_base_directory(app_data_dir)?;
        let directory = app_data_dir.join(VAULT_DIRECTORY);
        #[cfg(unix)]
        prepare_directory(&directory)?;
        #[cfg(target_os = "windows")]
        let directory_handle = windows::prepare_private_directory(&directory)?;
        let path = directory.join(format!("{account_id}.lock"));
        let lock = open_owner_file(&path)?;
        lock.try_lock().map_err(|_| ChatGptPlanVaultError)?;
        Ok(Self {
            _lock: lock,
            #[cfg(target_os = "windows")]
            _directory_handle: directory_handle,
            #[cfg(target_os = "windows")]
            directory,
        })
    }

    #[cfg(target_os = "windows")]
    fn directory(&self) -> &Path {
        &self.directory
    }
}

fn create_base_directory(path: &Path) -> Result<(), ChatGptPlanVaultError> {
    #[cfg(target_os = "windows")]
    windows::check_base_before_create(path)?;
    let mut options = fs::DirBuilder::new();
    options.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        options.mode(0o700);
    }
    options.create(path).map_err(|_| ChatGptPlanVaultError)?;
    let meta = fs::symlink_metadata(path).map_err(|_| ChatGptPlanVaultError)?;
    if !meta.is_dir() || !ordinary_path(&meta) {
        return Err(ChatGptPlanVaultError);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid takes no pointers.
        if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o022 != 0 {
            return Err(ChatGptPlanVaultError);
        }
    }
    Ok(())
}

#[cfg(unix)]
fn prepare_directory(path: &Path) -> Result<(), ChatGptPlanVaultError> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};

    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(ChatGptPlanVaultError),
    }
    let meta = fs::symlink_metadata(path).map_err(|_| ChatGptPlanVaultError)?;
    // SAFETY: geteuid takes no pointers and has no side effects.
    if !meta.is_dir()
        || !ordinary_path(&meta)
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & 0o077 != 0
    {
        return Err(ChatGptPlanVaultError);
    }
    Ok(())
}

#[cfg(unix)]
fn ordinary_path(metadata: &Metadata) -> bool {
    !metadata.file_type().is_symlink()
}

#[cfg(target_os = "windows")]
fn ordinary_path(metadata: &Metadata) -> bool {
    use ::windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    use std::os::windows::fs::MetadataExt;

    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0
}

fn open_owner_file(path: &Path) -> Result<File, ChatGptPlanVaultError> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    configure_owner_file(&mut options);
    let file = options.open(path).map_err(|_| ChatGptPlanVaultError)?;
    let metadata = file.metadata().map_err(|_| ChatGptPlanVaultError)?;
    if !metadata.is_file() || !ordinary_path(&metadata) {
        return Err(ChatGptPlanVaultError);
    }
    validate_owner_file(&file, &metadata)?;
    Ok(file)
}

#[cfg(unix)]
fn configure_owner_file(options: &mut OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;
    options
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK);
}

#[cfg(unix)]
fn validate_owner_file(_: &File, metadata: &Metadata) -> Result<(), ChatGptPlanVaultError> {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid takes no pointers.
    if metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
        || metadata.nlink() != 1
    {
        return Err(ChatGptPlanVaultError);
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn configure_owner_file(options: &mut OpenOptions) {
    use ::windows::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    use std::os::windows::fs::OpenOptionsExt;
    options
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0);
}

#[cfg(target_os = "windows")]
fn validate_owner_file(file: &File, _: &Metadata) -> Result<(), ChatGptPlanVaultError> {
    use ::windows::Win32::Foundation::{
        SetHandleInformation, HANDLE, HANDLE_FLAGS, HANDLE_FLAG_INHERIT,
    };
    use ::windows::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    use std::os::windows::io::AsRawHandle;

    let handle = HANDLE(file.as_raw_handle());
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the borrowed native file handle stays valid throughout the call.
    unsafe { GetFileInformationByHandle(handle, &mut info) }.map_err(|_| ChatGptPlanVaultError)?;
    if info.nNumberOfLinks != 1 {
        return Err(ChatGptPlanVaultError);
    }
    // SAFETY: the borrowed native file handle stays valid throughout the call.
    unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)) }
        .map_err(|_| ChatGptPlanVaultError)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_vault_rejects_empty_and_oversized_native_records() {
        assert!(validate_record(&[]).is_err());
        let maximum = ChatGptStoredPlan::MAXIMUM_RECORD_BYTES;
        assert!(validate_record(&vec![0; maximum]).is_ok());
        assert!(validate_record(&vec![0; maximum + 1]).is_err());
    }

    #[test]
    fn stored_plan_rejects_replay_into_another_registration_after_unprotecting() {
        use crate::{ChatGptPlanStateError, ChatGptPlanVault, ChatGptRegistration};
        use serde_json::json;

        // A fake native protector lets this check run without touching an OS vault.
        struct CopiedRecord(Vec<u8>);

        impl ChatGptPlanVault for CopiedRecord {
            fn load(&self) -> Result<Option<Vec<u8>>, ChatGptPlanVaultError> {
                Ok(Some(self.0.clone()))
            }

            fn replace(&mut self, _: &[u8]) -> Result<(), ChatGptPlanVaultError> {
                unreachable!("opening a stored plan should only read")
            }
        }

        let host_id = Uuid::new_v4();
        let origin = json!({
            "host_id": host_id,
            "client_id": "fixture-issued-client",
            "subject": "fixture-subject",
        });
        let destination: ChatGptRegistration = serde_json::from_value(json!({
            "host_id": host_id,
            "client_id": "another-fixture-issued-client",
            "subject": "fixture-subject",
        }))
        .unwrap();
        let record = serde_json::to_vec(&json!({
            "version": 1,
            "registration": origin,
            "state": {"phase": "signing_out", "refresh_token": "fixture-revocation-only"},
        }))
        .unwrap();

        assert!(matches!(
            ChatGptStoredPlan::open(destination, Box::new(CopiedRecord(record))),
            Err(ChatGptPlanStateError::RegistrationMismatch),
        ));
    }

    #[cfg(unix)]
    #[test]
    fn owner_lease_is_exclusive_per_account_and_releases_on_drop() {
        use std::os::fd::AsRawFd;
        let base = tempfile::tempdir().unwrap();
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        let lease = OwnerLease::acquire(base.path(), first).unwrap();
        // SAFETY: the borrowed fd is live and fcntl takes no extra argument for F_GETFD.
        let flags = unsafe { libc::fcntl(lease._lock.as_raw_fd(), libc::F_GETFD) };
        assert!(flags >= 0 && flags & libc::FD_CLOEXEC != 0);
        assert!(OwnerLease::acquire(base.path(), first).is_err());
        assert!(OwnerLease::acquire(base.path(), second).is_ok());
        drop(lease);
        assert!(OwnerLease::acquire(base.path(), first).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn owner_lease_rejects_a_symlink_for_its_private_directory_or_lock() {
        use std::os::unix::fs::symlink;
        let base = tempfile::tempdir().unwrap();
        let unrelated = tempfile::tempdir().unwrap();
        let directory = base.path().join(VAULT_DIRECTORY);
        let account = Uuid::new_v4();
        symlink(unrelated.path(), &directory).unwrap();
        assert!(OwnerLease::acquire(base.path(), account).is_err());
        fs::remove_file(&directory).unwrap();

        let lease = OwnerLease::acquire(base.path(), account).unwrap();
        drop(lease);
        let lock = directory.join(format!("{account}.lock"));
        let elsewhere = unrelated.path().join("keep");
        fs::write(&elsewhere, b"untouched").unwrap();
        fs::remove_file(&lock).unwrap();
        symlink(&elsewhere, &lock).unwrap();
        assert!(OwnerLease::acquire(base.path(), account).is_err());
        assert_eq!(fs::read(elsewhere).unwrap(), b"untouched");
    }
}
