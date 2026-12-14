//! Lifetime locks are held by the processes that own a role. This keeps
//! orphaned helpers discoverable even if the resident host is replaced.

use super::runtime_directory;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

pub const SESSION_LOCK_FD_ENV: &str = "FREELY_SESSION_LOCK_FD";

/// Keep the inherited session lease with its owning helper across child launches.
pub fn protect_session_lock() -> io::Result<()> {
    let Some(fd) = inherited_session_lock()? else {
        return Ok(());
    };
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn inherited_session_lock() -> io::Result<Option<RawFd>> {
    let Some(value) = std::env::var_os(SESSION_LOCK_FD_ENV) else {
        return Ok(None);
    };
    value
        .to_str()
        .and_then(|value| value.parse::<RawFd>().ok())
        .filter(|fd| *fd > libc::STDERR_FILENO)
        .map(Some)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Invalid session lease"))
}

pub fn require_grok_session_role() -> io::Result<File> {
    let fd = inherited_session_lock()?.ok_or_else(grok_role_unavailable)?;
    require_grok_role(HelperRole::Session, fd)
}

pub fn try_lock_file(path: &Path) -> io::Result<Option<File>> {
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(Some(lock));
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::WouldBlock {
        return Ok(None);
    }
    Err(error)
}

pub(super) const HOST_LOCK: &str = "host.lock";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelperRole {
    Panel,
    Session,
    ChatGptSettings,
    GrokBuildSettings,
}

impl HelperRole {
    #[cfg(feature = "desktop-release")]
    const ALL: [Self; 4] = [
        Self::Panel,
        Self::Session,
        Self::ChatGptSettings,
        Self::GrokBuildSettings,
    ];

    fn lock_name(self) -> &'static str {
        match self {
            Self::Panel => "panel.lock",
            Self::Session => "session.lock",
            Self::ChatGptSettings => "chatgpt-settings.lock",
            Self::GrokBuildSettings => "grok-build-settings.lock",
        }
    }

    pub fn lock_path(self, runtime: &Path) -> PathBuf {
        runtime.join(self.lock_name())
    }

    pub fn is_running(self, runtime: &Path) -> io::Result<bool> {
        Ok(try_lock_file(&self.lock_path(runtime))?.is_none())
    }
}

pub fn plan_owner_lock_path(runtime: &Path) -> PathBuf {
    runtime.join("chatgpt-plan-owner.lock")
}

/// Confirm the caller owns the named lease and no other Grok role can write.
pub fn require_grok_role(role: HelperRole, fd: RawFd) -> io::Result<File> {
    let other = match role {
        HelperRole::Session => HelperRole::GrokBuildSettings,
        HelperRole::GrokBuildSettings => HelperRole::Session,
        _ => return Err(grok_role_unavailable()),
    };
    let runtime = runtime_directory()?;
    let expected = fs::symlink_metadata(role.lock_path(&runtime))?;
    let duplicate = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    if duplicate < 0 {
        return Err(io::Error::last_os_error());
    }
    let lock = unsafe { File::from_raw_fd(duplicate) };
    let actual = lock.metadata()?;
    if !expected.is_file()
        || (expected.dev(), expected.ino()) != (actual.dev(), actual.ino())
        || unsafe { libc::flock(duplicate, libc::LOCK_EX | libc::LOCK_NB) } != 0
        || other.is_running(&runtime)?
    {
        return Err(grok_role_unavailable());
    }
    Ok(lock)
}

pub fn verify_grok_launch_role(fd: RawFd) -> io::Result<()> {
    require_grok_role(HelperRole::Session, fd)
        .or_else(|_| require_grok_role(HelperRole::GrokBuildSettings, fd))
        .map(drop)
}

fn grok_role_unavailable() -> io::Error {
    io::Error::new(
        io::ErrorKind::WouldBlock,
        "Grok Build role lease is unavailable",
    )
}

/// Hold both the launcher lock and the leases of any helpers still alive
/// after a host crash. Cleanup never terminates those helpers.
#[cfg(feature = "desktop-release")]
pub fn acquire_desktop_cleanup_lease(runtime: &Path) -> io::Result<Vec<File>> {
    std::iter::once(runtime.join(HOST_LOCK))
        .chain(HelperRole::ALL.map(|role| role.lock_path(runtime)))
        .chain(std::iter::once(plan_owner_lock_path(runtime)))
        .map(|path| {
            try_lock_file(&path)?.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "Freely is running. End the meeting and quit Freely before clearing its data.",
                )
            })
        })
        .collect()
}

#[cfg(all(test, feature = "desktop-release"))]
mod tests {
    use super::*;

    // Run with the library tests. The host binary's independent spawn tests
    // can transiently inherit other threads' open locks until exec.
    #[test]
    fn cleanup_requires_every_lease_and_releases_partial_claims() {
        let directory = tempfile::tempdir().unwrap();
        let runtime = directory.path();
        let meeting = try_lock_file(&HelperRole::Session.lock_path(runtime))
            .unwrap()
            .unwrap();
        let blocked = acquire_desktop_cleanup_lease(runtime).unwrap_err();
        assert_eq!(blocked.kind(), io::ErrorKind::WouldBlock);
        assert!(!HelperRole::Panel.is_running(runtime).unwrap());
        assert!(HelperRole::Session.is_running(runtime).unwrap());
        drop(meeting);

        let cleanup = acquire_desktop_cleanup_lease(runtime).unwrap();
        for role in HelperRole::ALL {
            assert!(role.is_running(runtime).unwrap());
        }
        assert!(try_lock_file(&plan_owner_lock_path(runtime))
            .unwrap()
            .is_none());
        drop(cleanup);
        for role in HelperRole::ALL {
            assert!(!role.is_running(runtime).unwrap());
        }
        assert!(try_lock_file(&plan_owner_lock_path(runtime))
            .unwrap()
            .is_some());
    }
}
