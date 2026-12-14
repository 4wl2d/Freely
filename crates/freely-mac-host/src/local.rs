//! Launcher transport and per-user runtime paths. Only the host holding the
//! exclusive lock may bind or remove the socket. A missing host is distinct
//! from an error after a request was sent.

mod lease;
mod status;

pub use lease::*;
pub use status::*;

use crate::protocol::{read_message, write_message};
use freely_storage::{AppPreferences, DesktopSettingsStore, PreferencesError, PreferencesStore};
use std::fs::{self, DirBuilder, File};
use std::io::{self, BufReader};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const DISPLAY_SHARE_TIMEOUT: Duration = Duration::from_secs(10);

pub const DESKTOP_RELEASE: bool = cfg!(feature = "desktop-release");
pub const APPLICATION_NAME: &str = if DESKTOP_RELEASE {
    "Freely"
} else {
    "Freely Rust Preview"
};

pub const PREVIEW_EVIDENCE_ID_ENV: &str = "FREELY_PREVIEW_EVIDENCE_ID";
pub const PREVIEW_EVIDENCE_MODELS_ENV: &str = "FREELY_PREVIEW_EVIDENCE_MODELS";

pub fn preview_evidence_id() -> Option<String> {
    if DESKTOP_RELEASE
        || !std::env::var_os("FREELY_PREVIEW_FIXTURE")
            .is_some_and(|path| Path::new(&path).is_absolute())
        || !std::env::var_os(PREVIEW_EVIDENCE_MODELS_ENV)
            .is_some_and(|path| Path::new(&path).is_absolute())
    {
        return None;
    }
    std::env::var(PREVIEW_EVIDENCE_ID_ENV)
        .ok()
        .filter(|id| id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

pub fn preview_evidence_models() -> Option<PathBuf> {
    preview_evidence_id()?;
    std::env::var_os(PREVIEW_EVIDENCE_MODELS_ENV).map(PathBuf::from)
}

pub fn application_directory() -> Result<PathBuf, PreferencesError> {
    if DESKTOP_RELEASE {
        DesktopSettingsStore::default_directory()
    } else if std::env::var_os(PREVIEW_EVIDENCE_ID_ENV).is_some() {
        let profile = runtime_directory()
            .map_err(|_| PreferencesError::StorageUnavailable)?
            .join("profile");
        make_private_directory(&profile).map_err(|_| PreferencesError::StorageUnavailable)?;
        Ok(profile)
    } else {
        Ok(PreferencesStore::default_directory())
    }
}

pub fn read_application_preferences(directory: &Path) -> Result<AppPreferences, PreferencesError> {
    if DESKTOP_RELEASE {
        Ok(DesktopSettingsStore::new(directory)
            .read_existing()?
            .preferences)
    } else {
        PreferencesStore::new(directory).read_existing()
    }
}

pub fn runtime_directory() -> io::Result<PathBuf> {
    let uid = unsafe { libc::geteuid() };
    // Keep the socket address below sockaddr_un's path limit even with a long home directory.
    let path = if DESKTOP_RELEASE {
        PathBuf::from(format!("/tmp/freely-desktop-{uid}"))
    } else if std::env::var_os(PREVIEW_EVIDENCE_ID_ENV).is_some() {
        let id = preview_evidence_id().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid Preview evidence scope",
            )
        })?;
        PathBuf::from(format!("/tmp/freely-qa-{uid}-{id}"))
    } else {
        PathBuf::from(format!("/tmp/freely-rust-preview-{uid}"))
    };
    make_private_directory(&path)?;
    Ok(path)
}

pub fn make_private_directory(path: &Path) -> io::Result<()> {
    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Freely directory must be private to the current user",
        ));
    }
    Ok(())
}

pub struct LocalServer {
    listener: UnixListener,
    socket: PathBuf,
    _lock: File,
}

impl LocalServer {
    pub fn bind(directory: &Path) -> io::Result<Option<Self>> {
        let Some(lock) = try_lock_file(&directory.join(lease::HOST_LOCK))? else {
            return Ok(None);
        };
        let socket = directory.join("host.sock");
        match fs::remove_file(&socket) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let listener = UnixListener::bind(&socket)?;
        Ok(Some(Self {
            listener,
            socket,
            _lock: lock,
        }))
    }

    pub fn listener(&self) -> io::Result<UnixListener> {
        self.listener.try_clone()
    }
}

impl Drop for LocalServer {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.socket);
    }
}

pub fn send_request(directory: &Path, request: &Request) -> io::Result<Option<HostStatus>> {
    let mut stream = match UnixStream::connect(directory.join("host.sock")) {
        Ok(stream) => stream,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(None)
        }
        Err(error) => return Err(error),
    };
    let timeout = Duration::from_secs(3);
    let read_timeout = if matches!(request, Request::BeginDisplayShare) {
        DISPLAY_SHARE_TIMEOUT + timeout
    } else {
        timeout
    };
    stream.set_read_timeout(Some(read_timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    write_message(&mut stream, request)?;
    let response = read_message(&mut BufReader::new(stream))?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "Freely host closed the socket",
        )
    })?;
    Ok(Some(response))
}
