use crate::protocol::{read_message, write_message, PassiveFocusReport, Route, ShellAction};
use freely_storage::{
    AppPreferences, DesktopSettingsStore, HotkeyAction, PreferencesError, PreferencesStore,
};
use serde::{Deserialize, Serialize};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, BufReader};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    Action(ShellAction),
    Status,
    EnableHotkeys,
    DisableHotkeys,
    BeginDisplayShare,
    EndDisplayShare,
    ProbePassive,
    Quit,
}

pub const DISPLAY_SHARE_TIMEOUT: Duration = Duration::from_secs(10);

pub const DESKTOP_RELEASE: bool = cfg!(feature = "desktop-release");
pub const APPLICATION_NAME: &str = if DESKTOP_RELEASE {
    "Freely"
} else {
    "Freely Rust Preview"
};

pub const PREVIEW_EVIDENCE_ID_ENV: &str = "FREELY_PREVIEW_EVIDENCE_ID";
pub const PREVIEW_EVIDENCE_MODELS_ENV: &str = "FREELY_PREVIEW_EVIDENCE_MODELS";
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

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HotkeyStatus {
    pub action: HotkeyAction,
    pub key_code: u32,
    pub modifiers: u8,
    pub status: i32,
}

#[derive(Default, Debug, Serialize, Deserialize)]
pub struct HotkeyTapStatus {
    pub requested: bool,
    pub attached: bool,
    pub enabled: bool,
    pub reason: Option<String>,
}

#[derive(Default, Debug, Serialize, Deserialize)]
pub struct DisplayShareStatus {
    pub active: bool,
    pub ready: bool,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProcessExit {
    pub pid: u32,
    pub code: Option<i32>,
    pub signal: Option<i32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PanelExit {
    #[serde(flatten)]
    pub process: ProcessExit,
    pub revision: u64,
    pub forced: bool,
    pub acknowledged: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct HiddenIdleProof {
    pub end_generation: u64,
    pub session_pid: u32,
    pub panel_pid: u32,
    pub hide_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledged_monotonic_ns: Option<u64>,
}

impl HiddenIdleProof {
    pub fn matches_panel_exit(&self, exit: &PanelExit) -> bool {
        exit.revision == self.hide_revision
            && exit.process.pid == self.panel_pid
            && exit.process.code == Some(0)
            && exit.acknowledged
            && !exit.forced
    }
}

#[derive(Default, Debug, Serialize, Deserialize)]
pub struct HostStatus {
    pub host_pid: u32,
    pub revision: u64,
    pub desired_visible: bool,
    pub visible: bool,
    pub panel_pid: Option<u32>,
    pub panel_exit: Option<PanelExit>,
    pub session_pid: Option<u32>,
    pub session_exit: Option<ProcessExit>,
    #[cfg(not(feature = "desktop-release"))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_evidence: Option<PreviewEvidenceStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_idle: Option<HiddenIdleProof>,
    pub hotkeys: Vec<HotkeyStatus>,
    #[serde(default)]
    pub hotkey_tap: HotkeyTapStatus,
    #[serde(default)]
    pub display_share: DisplayShareStatus,
    pub draft_utf16_len: usize,
    pub selection: [usize; 2],
    pub route: Route,
    pub scroll: f32,
    pub draft_scroll: f64,
    pub session_status: String,
    pub session_error: Option<String>,
    pub transcript_segments: usize,
    pub audio_seconds: f64,
    pub generation_status: String,
    pub passive: Option<PassiveFocusReport>,
    pub error: Option<String>,
}

#[cfg(not(feature = "desktop-release"))]
#[derive(Debug, Serialize, Deserialize)]
pub struct PreviewEvidenceStatus {
    pub run_id: String,
    pub capture_ready: bool,
    pub interim_segments: usize,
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

const HOST_LOCK: &str = "host.lock";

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

pub struct LocalServer {
    listener: UnixListener,
    socket: PathBuf,
    _lock: File,
}

impl LocalServer {
    pub fn bind(directory: &Path) -> io::Result<Option<Self>> {
        let Some(lock) = try_lock_file(&directory.join(HOST_LOCK))? else {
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
