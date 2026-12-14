//! Publish only a fully verified directory under the cache lock.
//!
//! macOS can swap directory names atomically. Windows keeps a recoverable
//! `.previous-*` directory across the two renames. Readers recheck the
//! installation after upgrading a shared lock to recover an interrupted swap.

use super::storage::{existing_directory, installation_lock, InstallationLock, LockMode};
use super::{ModelInstallError, ModelInstaller, ModelManifest};
#[cfg(any(not(target_os = "macos"), test))]
use std::{fs, path::PathBuf, sync::atomic::Ordering};
use std::{path::Path, sync::atomic::AtomicBool};
#[cfg(any(not(target_os = "macos"), test))]
use uuid::Uuid;

pub(super) fn lock_verified_installation(
    root: &Path,
    target: &Path,
    manifest: &ModelManifest,
    cancel: &AtomicBool,
) -> Result<InstallationLock, ModelInstallError> {
    let lock = installation_lock(root, LockMode::Shared)?;
    let failure = match verify_existing_installation(target, manifest, cancel) {
        Ok(()) => return Ok(lock),
        Err(error) => error,
    };
    #[cfg(not(target_os = "macos"))]
    if can_recover_installation(&failure) && existing_directory(&previous_installation(target)?)? {
        drop(lock);
        let lock = installation_lock(root, LockMode::Exclusive)?;
        if !recover_interrupted_publication(target, manifest, cancel)? {
            verify_existing_installation(target, manifest, cancel)?;
        }
        return Ok(lock);
    }
    Err(failure)
}

fn verify_existing_installation(
    target: &Path,
    manifest: &ModelManifest,
    cancel: &AtomicBool,
) -> Result<(), ModelInstallError> {
    if !existing_directory(target)? {
        return Err(ModelInstallError::NotInstalled);
    }
    ModelInstaller::verify_directory(target, manifest, cancel)
}

#[cfg(any(not(target_os = "macos"), test))]
fn can_recover_installation(error: &ModelInstallError) -> bool {
    matches!(
        error,
        ModelInstallError::NotInstalled
            | ModelInstallError::UnsafeFile
            | ModelInstallError::ChecksumMismatch
            | ModelInstallError::SizeMismatch
    )
}

#[cfg(any(not(target_os = "macos"), test))]
pub(super) fn previous_installation(target: &Path) -> Result<PathBuf, ModelInstallError> {
    let variant = target
        .file_name()
        .ok_or(ModelInstallError::PublicationFailed)?;
    let mut backup = std::ffi::OsString::from(".previous-");
    backup.push(variant);
    Ok(target.with_file_name(backup))
}

pub(super) fn recover_interrupted_publication(
    target: &Path,
    manifest: &ModelManifest,
    cancel: &AtomicBool,
) -> Result<bool, ModelInstallError> {
    #[cfg(not(target_os = "macos"))]
    {
        recover_previous_installation(target, manifest, cancel)
    }

    #[cfg(target_os = "macos")]
    {
        let _ = (target, manifest, cancel);
        Ok(false)
    }
}

#[cfg(any(not(target_os = "macos"), test))]
pub(super) fn recover_previous_installation(
    target: &Path,
    manifest: &ModelManifest,
    cancel: &AtomicBool,
) -> Result<bool, ModelInstallError> {
    let backup = previous_installation(target)?;
    if !existing_directory(&backup)? {
        return Ok(false);
    }
    let replacing = existing_directory(target)?;
    if replacing {
        match ModelInstaller::verify_directory(target, manifest, cancel) {
            Ok(()) => return Ok(false),
            Err(error) if can_recover_installation(&error) => {}
            Err(error) => return Err(error),
        }
    }
    match ModelInstaller::verify_directory(&backup, manifest, cancel) {
        Ok(()) => {}
        Err(error) if can_recover_installation(&error) => return Ok(false),
        Err(error) => return Err(error),
    }
    if cancel.load(Ordering::Acquire) {
        return Err(ModelInstallError::Cancelled);
    }

    if replacing {
        // Preserve both directories until the verified backup is back in place.
        let displaced = target.with_file_name(format!(".install-{}", Uuid::new_v4()));
        fs::rename(target, &displaced).map_err(|_| ModelInstallError::PublicationFailed)?;
        if fs::rename(&backup, target).is_err() {
            let _ = fs::rename(&displaced, target);
            return Err(ModelInstallError::PublicationFailed);
        }
        let _ = fs::remove_dir_all(displaced);
    } else {
        fs::rename(backup, target).map_err(|_| ModelInstallError::PublicationFailed)?;
    }
    Ok(true)
}

pub(super) fn publish_directory(staging: &Path, target: &Path) -> Result<(), ModelInstallError> {
    let replacing = existing_directory(target)?;

    #[cfg(target_os = "macos")]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let c_staging = CString::new(staging.as_os_str().as_bytes())
            .map_err(|_| ModelInstallError::PublicationFailed)?;
        let c_target = CString::new(target.as_os_str().as_bytes())
            .map_err(|_| ModelInstallError::PublicationFailed)?;
        let flags = if replacing {
            libc::RENAME_SWAP
        } else {
            libc::RENAME_EXCL
        };
        // Both C strings stay alive for the call. The exclusive cache lock
        // spans the swap and cleanup of the displaced directory.
        let rc = unsafe {
            libc::renameatx_np(
                libc::AT_FDCWD,
                c_staging.as_ptr(),
                libc::AT_FDCWD,
                c_target.as_ptr(),
                flags,
            )
        };
        if rc != 0 {
            return Err(ModelInstallError::PublicationFailed);
        }
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    {
        // Windows has no swap for nonempty directories. The exclusive lock spans both renames.
        let backup = previous_installation(target)?;
        if replacing {
            // Staging is fully verified. An older backup is no longer needed to
            // protect admission, and its name is needed for rollback.
            if existing_directory(&backup)? {
                fs::remove_dir_all(&backup).map_err(|_| ModelInstallError::PublicationFailed)?;
            }
            fs::rename(target, &backup).map_err(|_| ModelInstallError::PublicationFailed)?;
            if fs::rename(staging, target).is_err() {
                let _ = fs::rename(&backup, target);
                return Err(ModelInstallError::PublicationFailed);
            }
        } else {
            fs::rename(staging, target).map_err(|_| ModelInstallError::PublicationFailed)?;
        }
        if matches!(existing_directory(&backup), Ok(true)) {
            let _ = fs::remove_dir_all(&backup);
        }
        Ok(())
    }
}
