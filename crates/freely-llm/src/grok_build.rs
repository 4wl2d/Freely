use crate::credentials::CredentialStoring;
use crate::jobs::{RequestJobs, RequestOutput};
#[cfg(target_os = "macos")]
use crate::macos_grok_receipts::{managed_workspace_root, MacGrokReceipt, MacGrokWorkspace};
use crate::request::ResponsesRequest;
use crate::subscription::OAuthTokenClient;
use crate::types::{
    GrokBuildError, LlmError, LlmEvent, LlmEventStream, LlmIncompleteReason, LlmProviding,
    LlmRequest, LlmUsage, SharedRequestBudget, XaiConfiguration, XaiError,
};
use crate::xai::XaiResponsesProvider;
use base64::Engine as _;
use freely_diag::{
    DiagnosticField, DiagnosticLevel, DiagnosticName, DiagnosticScope, DiagnosticValue,
};
use freely_storage::PreferencesStore;
use parking_lot::Mutex;
use serde::Deserialize;
use std::collections::HashMap;
use std::fs;
use std::future::Future;
#[cfg(target_os = "macos")]
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
#[cfg(target_os = "macos")]
use std::{
    ffi::OsString,
    os::{
        fd::{AsRawFd, OwnedFd, RawFd},
        unix::net::UnixStream,
        unix::process::CommandExt,
    },
};

#[cfg(target_os = "windows")]
#[path = "grok_windows.rs"]
mod platform;

pub use freely_storage::GROK_RUN_PROFILE_HEADER as PROFILE_HEADER;

pub const DISABLED_TOOLS: &str = "bash,run_terminal_cmd,run_terminal_command,read_file,search_replace,list_dir,grep,kill_command_or_subagent,todo_write,get_command_or_subagent_output,spawn_subagent,scheduler_create,scheduler_delete,scheduler_list,monitor,search_tool,use_tool,workflow,enter_plan_mode,exit_plan_mode,ask_user_question,image_gen,image_edit,image_to_video,reference_to_video,write,Agent";

#[cfg(unix)]
const TERMINATE_GRACE: Duration = Duration::from_secs(2);
#[cfg(target_os = "macos")]
const PROCESS_POLL_INTERVAL: Duration = Duration::from_millis(5);
#[cfg(target_os = "macos")]
const FORCE_EXIT_CONFIRMATION: Duration = Duration::from_millis(250);
#[cfg(target_os = "macos")]
pub const MAC_GROK_EXEC_GATE: &str = "--owned-grok-exec";

#[cfg(target_os = "macos")]
pub fn run_mac_grok_exec_gate(
    mut args: impl Iterator<Item = OsString>,
    verify_role: impl FnOnce(RawFd) -> io::Result<()>,
) -> io::Result<()> {
    let cookie = args
        .next()
        .and_then(|arg| Uuid::parse_str(arg.to_str()?).ok())
        .filter(|cookie| !cookie.is_nil())
        .ok_or_else(invalid_mac_grok_grant)?;
    let role_fd = args
        .next()
        .and_then(|value| value.to_str()?.parse::<RawFd>().ok())
        .filter(|fd| *fd > libc::STDERR_FILENO)
        .ok_or_else(invalid_mac_grok_grant)?;
    let executable = args
        .next()
        .map(PathBuf::from)
        .ok_or_else(invalid_mac_grok_grant)?;
    let installed = GrokBuildRuntime::desktop_executable()
        .map_err(|_| io::Error::new(io::ErrorKind::NotFound, "Grok Build is unavailable"))?;
    let group = unsafe { libc::getpgrp() };
    if executable != installed || group != unsafe { libc::getpid() } {
        return Err(invalid_mac_grok_grant());
    }
    let mut peer_uid = 0;
    let mut peer_gid = 0;
    if unsafe { libc::getpeereid(libc::STDIN_FILENO, &mut peer_uid, &mut peer_gid) } != 0
        || peer_uid != unsafe { libc::geteuid() }
    {
        return Err(invalid_mac_grok_grant());
    }
    let parent = unsafe { libc::getppid() };
    let mut peer: libc::pid_t = 0;
    let mut peer_size = std::mem::size_of_val(&peer) as libc::socklen_t;
    if parent <= 1
        || unsafe {
            libc::getsockopt(
                libc::STDIN_FILENO,
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                std::ptr::from_mut(&mut peer).cast(),
                &mut peer_size,
            )
        } != 0
        || peer_size as usize != std::mem::size_of_val(&peer)
        || peer != parent
    {
        return Err(invalid_mac_grok_grant());
    }
    let timeout = libc::timeval {
        tv_sec: TERMINATE_GRACE.as_secs() as libc::time_t,
        tv_usec: 0,
    };
    // A gate with no receipt must eventually exit even if another native
    // spawn briefly inherited the parent endpoint while it was being opened.
    if unsafe {
        libc::setsockopt(
            libc::STDIN_FILENO,
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            std::ptr::from_ref(&timeout).cast(),
            std::mem::size_of_val(&timeout) as libc::socklen_t,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    read_mac_grok_grant(io::stdin().lock(), cookie)?;
    let role_flags = unsafe { libc::fcntl(role_fd, libc::F_GETFD) };
    if role_flags == -1
        || unsafe { libc::fcntl(role_fd, libc::F_SETFD, role_flags | libc::FD_CLOEXEC) } == -1
    {
        return Err(io::Error::last_os_error());
    }
    verify_role(role_fd)?;
    let directory = freely_storage::DesktopSettingsStore::default_directory()
        .map_err(|_| invalid_mac_grok_grant())?;
    MacGrokWorkspace::verify_working_directory(&directory, cookie, &std::env::current_dir()?)?;
    MacGrokReceipt::verify(&directory, group, cookie)?;
    if unsafe { libc::getppid() } != parent {
        return Err(invalid_mac_grok_grant());
    }
    // Replace the control socket on fd 0 before executing the vendor CLI.
    Err(std::process::Command::new(executable)
        .args(args)
        .stdin(Stdio::null())
        .exec())
}

#[cfg(target_os = "macos")]
fn read_mac_grok_grant(mut input: impl Read, expected: Uuid) -> io::Result<()> {
    let mut received = [0; 16];
    input.read_exact(&mut received)?;
    if &received != expected.as_bytes() {
        return Err(invalid_mac_grok_grant());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn invalid_mac_grok_grant() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "Invalid Grok launch grant")
}

/// Only public answer deltas are forwarded. Tools/MCPs must be empty in `system/init`.
#[derive(Debug, Default)]
pub struct GrokBuildStreamParser {
    initialized: bool,
    finished: bool,
    output_bytes: usize,
    result_events: Vec<LlmEvent>,
}

impl GrokBuildStreamParser {
    pub fn consume(&mut self, data: &[u8]) -> Result<Vec<LlmEvent>, GrokBuildError> {
        if data.len() > 1_024 * 1_024 {
            return Err(GrokBuildError::InvalidResponse);
        }
        #[derive(Deserialize)]
        struct Server {}
        #[derive(Deserialize)]
        struct Block {
            #[serde(rename = "type")]
            kind: String,
        }
        #[derive(Deserialize)]
        struct Delta {
            #[serde(rename = "type")]
            kind: Option<String>,
            text: Option<String>,
        }
        #[derive(Deserialize)]
        struct Event {
            #[serde(rename = "type")]
            kind: String,
            delta: Option<Delta>,
            content_block: Option<Block>,
        }
        #[derive(Deserialize)]
        struct Usage {
            input_tokens: Option<usize>,
            output_tokens: Option<usize>,
            cache_read_input_tokens: Option<usize>,
        }
        #[derive(Deserialize)]
        struct Message {
            #[serde(rename = "type")]
            kind: String,
            subtype: Option<String>,
            tools: Option<Vec<String>>,
            mcp_servers: Option<Vec<Server>>,
            event: Option<Event>,
            is_error: Option<bool>,
            result: Option<String>,
            stop_reason: Option<String>,
            usage: Option<Usage>,
        }

        let msg: Message =
            serde_json::from_slice(data).map_err(|_| GrokBuildError::InvalidResponse)?;
        match msg.kind.as_str() {
            "system" if msg.subtype.as_deref() == Some("init") => {
                let tools_empty = msg.tools.as_ref().is_some_and(Vec::is_empty);
                let mcps_empty = msg.mcp_servers.as_ref().is_some_and(Vec::is_empty);
                if self.initialized || !tools_empty || !mcps_empty {
                    return Err(GrokBuildError::IncompatibleRuntime);
                }
                self.initialized = true;
                return Ok(vec![LlmEvent::ProviderPrivacy {
                    zero_data_retention: None,
                }]);
            }
            "stream_event" => {
                if !self.initialized || self.finished {
                    return Err(GrokBuildError::InvalidResponse);
                }
                if let Some(ref ev) = msg.event {
                    if let Some(ref block) = ev.content_block {
                        if block.kind == "tool_use" || block.kind == "server_tool_use" {
                            return Err(GrokBuildError::IncompatibleRuntime);
                        }
                    }
                    if ev.kind == "content_block_delta" {
                        if let Some(ref delta) = ev.delta {
                            if delta.kind.as_deref() == Some("text_delta") {
                                if let Some(ref text) = delta.text {
                                    self.output_bytes += text.len();
                                    if self.output_bytes > 128 * 1_024 {
                                        return Err(GrokBuildError::OutputTooLarge);
                                    }
                                    return Ok(vec![LlmEvent::TextDelta(text.clone())]);
                                }
                            }
                        }
                    }
                }
            }
            "result" => {
                if !self.initialized || self.finished {
                    return Err(GrokBuildError::InvalidResponse);
                }
                if msg.is_error != Some(false) {
                    return Err(GrokBuildError::RequestFailed);
                }
                self.finished = true;
                let mut events = Vec::new();
                if self.output_bytes == 0 {
                    if let Some(ref text) = msg.result {
                        if !text.is_empty() {
                            if text.len() > 128 * 1_024 {
                                return Err(GrokBuildError::OutputTooLarge);
                            }
                            self.output_bytes = text.len();
                            events.push(LlmEvent::TextDelta(text.clone()));
                        }
                    }
                }
                if self.output_bytes == 0 {
                    return Err(GrokBuildError::InvalidResponse);
                }
                if let Some(u) = msg.usage {
                    self.result_events.push(LlmEvent::Usage(LlmUsage {
                        input_tokens: u.input_tokens,
                        output_tokens: u.output_tokens,
                        total_tokens: None,
                        cached_input_tokens: u.cache_read_input_tokens,
                        reasoning_tokens: None,
                    }));
                }
                match msg.stop_reason.as_deref() {
                    Some("end_turn") => self.result_events.push(LlmEvent::Completed),
                    Some("max_tokens" | "max_turn_requests") => self
                        .result_events
                        .push(LlmEvent::Incomplete(LlmIncompleteReason::OutputLimit)),
                    Some("refusal") => self
                        .result_events
                        .push(LlmEvent::Incomplete(LlmIncompleteReason::ContentFilter)),
                    _ => return Err(GrokBuildError::InvalidResponse),
                }
                return Ok(events);
            }
            _ => {}
        }
        Ok(Vec::new())
    }

    pub fn finish(&self) -> Result<Vec<LlmEvent>, GrokBuildError> {
        if !self.initialized || !self.finished || self.output_bytes == 0 {
            return Err(GrokBuildError::InvalidResponse);
        }
        Ok(self.result_events.clone())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrokBuildAccount {
    pub models: Vec<String>,
}

impl GrokBuildAccount {
    pub fn parse(output: &str) -> Result<Self, GrokBuildError> {
        if !output
            .lines()
            .any(|line| line.trim() == "You are logged in with grok.com.")
        {
            return Err(GrokBuildError::SignInRequired);
        }
        let models: Vec<String> = output
            .lines()
            .filter_map(|line| {
                let v = line.trim();
                let rest = v.strip_prefix("* ").or_else(|| v.strip_prefix("- "))?;
                rest.split_whitespace().next().map(str::to_string)
            })
            .collect();
        if models.is_empty() {
            return Err(GrokBuildError::InvalidResponse);
        }
        Ok(Self { models })
    }
}

/// Tracks native process groups without changing cancellation results for callers.
#[cfg(target_os = "macos")]
#[derive(Clone)]
pub struct GrokMacRetirement {
    state: Arc<Mutex<GrokMacRetirementState>>,
    cancelled: tokio::sync::watch::Sender<bool>,
}

#[cfg(target_os = "macos")]
#[derive(Default)]
struct GrokMacRetirementState {
    pending: usize,
    sealed: Option<bool>,
}

#[cfg(target_os = "macos")]
impl Default for GrokMacRetirement {
    fn default() -> Self {
        Self {
            state: Arc::default(),
            cancelled: tokio::sync::watch::channel(false).0,
        }
    }
}

#[cfg(target_os = "macos")]
impl GrokMacRetirement {
    /// Stop a pending preparation while its caller still awaits retirement.
    pub fn cancel_preparation(&self) {
        self.cancelled.send_replace(true);
    }

    /// Close native launch admission and report whether every admitted group retired.
    /// Once sealed, the terminal outcome stays fixed even if a late task finishes.
    pub fn seal(&self) -> bool {
        let mut state = self.state.lock();
        let confirmed = state.pending == 0;
        *state.sealed.get_or_insert(confirmed)
    }

    fn admit(&self) -> Result<(), LlmError> {
        let mut state = self.state.lock();
        if state.sealed.is_some() || *self.cancelled.borrow() {
            return Err(LlmError::Cancelled);
        }
        state.pending += 1;
        Ok(())
    }

    fn retired(&self) {
        self.state.lock().pending -= 1;
    }

    async fn cancelled(&self) {
        let mut receiver = self.cancelled.subscribe();
        let _ = receiver.wait_for(|cancelled| *cancelled).await;
    }
}

/// Isolated Grok Build CLI runtime with **session-scoped `grok models` cache**
/// (eliminating the ~572 ms cold preflight spawn on every turn, invalidating on model/auth error).
#[derive(Clone)]
pub struct GrokBuildRuntime {
    pub executable: PathBuf,
    pub auth_file: PathBuf,
    pub temporary_root: PathBuf,
    desktop_account: bool,
    cached_account: Arc<Mutex<Option<CachedAccount>>>,
    account_lookup: Arc<AsyncMutex<()>>,
    #[cfg(target_os = "macos")]
    retirement: Option<GrokMacRetirement>,
    #[cfg(target_os = "macos")]
    launch_gate: Option<MacGrokLaunchGate>,
}

#[cfg(target_os = "macos")]
#[derive(Clone)]
struct MacGrokLaunchGate {
    helper: PathBuf,
    profile: PathBuf,
    role: Arc<fs::File>,
}

struct CachedAccount {
    session: Option<String>,
    account: GrokBuildAccount,
}

impl GrokBuildRuntime {
    pub fn new(executable: PathBuf, auth_file: PathBuf, temporary_root: PathBuf) -> Self {
        Self {
            executable,
            auth_file,
            temporary_root,
            desktop_account: false,
            cached_account: Arc::new(Mutex::new(None)),
            account_lookup: Arc::new(AsyncMutex::new(())),
            #[cfg(target_os = "macos")]
            retirement: None,
            #[cfg(target_os = "macos")]
            launch_gate: None,
        }
    }

    #[cfg(target_os = "macos")]
    pub fn with_mac_retirement(mut self, retirement: GrokMacRetirement) -> Self {
        self.retirement = Some(retirement);
        self
    }

    #[cfg(target_os = "macos")]
    pub fn with_mac_launch_gate(
        mut self,
        helper: PathBuf,
        profile: PathBuf,
        role: fs::File,
    ) -> Self {
        self.temporary_root = managed_workspace_root(&profile);
        self.launch_gate = Some(MacGrokLaunchGate {
            helper,
            profile,
            role: Arc::new(role),
        });
        self
    }

    pub fn installed() -> Result<Self, GrokBuildError> {
        Self::installed_in(PreferencesStore::default_directory().join("GrokRuns"))
    }

    /// Locate the default launcher placed by the official native installer.
    /// Desktop setup never searches inherited PATH or launches an installer.
    pub fn desktop_installation(directory: PathBuf) -> Result<Self, GrokBuildError> {
        Ok(Self::with_desktop_account(
            Self::desktop_executable()?,
            &directory,
        ))
    }

    fn desktop_executable() -> Result<PathBuf, GrokBuildError> {
        let home = dirs::home_dir().ok_or(GrokBuildError::NotInstalled)?;
        let config = home.join(".grok");
        let filename = if cfg!(target_os = "windows") {
            "grok.exe"
        } else {
            "grok"
        };
        let executable = config.join("bin").join(filename);
        if !executable.is_file() {
            return Err(GrokBuildError::NotInstalled);
        }
        fs::canonicalize(executable).map_err(|_| GrokBuildError::NotInstalled)
    }

    fn with_desktop_account(executable: PathBuf, directory: &Path) -> Self {
        let mut runtime = Self::new(
            executable,
            directory.join("GrokBuildAccount").join("auth.json"),
            directory.join("GrokRuns"),
        );
        runtime.desktop_account = true;
        runtime
    }

    pub fn installed_in(temporary_root: PathBuf) -> Result<Self, GrokBuildError> {
        let home = dirs::home_dir().ok_or(GrokBuildError::NotInstalled)?;
        #[cfg(target_os = "windows")]
        let candidates = [
            home.join(".local/bin/grok.exe"),
            home.join(".grok/bin/grok.exe"),
        ];
        #[cfg(not(target_os = "windows"))]
        let candidates = [
            home.join(".local/bin/grok"),
            home.join(".grok/bin/grok"),
            PathBuf::from("/opt/homebrew/bin/grok"),
            PathBuf::from("/usr/local/bin/grok"),
        ];

        let exec = candidates
            .into_iter()
            .find(|p| p.is_file())
            .ok_or(GrokBuildError::NotInstalled)?;
        let resolved = fs::canonicalize(&exec).unwrap_or(exec);
        Ok(Self::new(
            resolved,
            home.join(".grok/auth.json"),
            temporary_root,
        ))
    }

    pub fn invalidate_model_cache(&self) {
        *self.cached_account.lock() = None;
    }

    pub fn sanitized_environment(
        home: &Path,
        auth_file: &Path,
        inherited: &HashMap<String, String>,
    ) -> HashMap<String, String> {
        let mut result = HashMap::new();
        for key in [
            "HOME",
            "USER",
            "LOGNAME",
            "TMPDIR",
            "LANG",
            "LC_ALL",
            "USERPROFILE",
            "SystemRoot",
        ] {
            if let Some(val) = inherited.get(key) {
                result.insert(key.to_string(), val.clone());
            }
        }
        #[cfg(not(target_os = "windows"))]
        result.insert(
            "PATH".to_string(),
            "/usr/bin:/bin:/usr/sbin:/sbin".to_string(),
        );
        result.insert("GROK_HOME".to_string(), home.display().to_string());
        result.insert(
            "GROK_AUTH_PATH".to_string(),
            auth_file.display().to_string(),
        );
        result.insert("GROK_MEMORY".to_string(), "0".to_string());
        result.insert("GROK_DISABLE_AUTOUPDATER".to_string(), "1".to_string());
        result.insert("GROK_STORAGE_MODE".to_string(), "local".to_string());
        result.insert("GROK_TELEMETRY_ENABLED".to_string(), "off".to_string());
        result.insert("GROK_EXTERNAL_OTEL".to_string(), "0".to_string());
        result.insert("GROK_MANAGED_MCPS_ENABLED".to_string(), "0".to_string());
        for vendor in ["CURSOR", "CLAUDE", "CODEX"] {
            for surface in ["SKILLS", "RULES", "AGENTS", "MCPS", "HOOKS", "SESSIONS"] {
                result.insert(format!("GROK_{vendor}_{surface}_ENABLED"), "0".to_string());
            }
        }
        result
    }

    pub async fn account(&self, force_refresh: bool) -> Result<GrokBuildAccount, GrokBuildError> {
        self.account_for(
            None,
            force_refresh,
            Instant::now() + Duration::from_secs(20),
            None,
        )
        .await
        .map_err(process_error)
    }

    async fn account_for(
        &self,
        session: Option<&str>,
        force_refresh: bool,
        deadline: Instant,
        output: Option<&RequestOutput>,
    ) -> Result<GrokBuildAccount, LlmError> {
        self.check_desktop_account(true)?;
        let deadline = deadline.min(Instant::now() + Duration::from_secs(20));
        let _lookup = tokio::select! {
            biased;
            _ = self.wait_for_cancellation(output) => return Err(LlmError::Cancelled),
            result = tokio::time::timeout_at(deadline.into(), self.account_lookup.lock()) => {
                result.map_err(|_| GrokBuildError::TimedOut)?
            }
        };
        if !force_refresh {
            if let Some(cached) = self.cached_account.lock().as_ref() {
                if cached.session.as_deref() == session {
                    return Ok(cached.account.clone());
                }
            }
        }
        self.invalidate_model_cache();
        let mut collected = Vec::<u8>::new();
        let code = self
            .run_with_cancellation(&["models".to_string()], deadline, output, |line| {
                if collected.len() + line.len() >= 64 * 1_024 {
                    return Err(GrokBuildError::InvalidResponse.into());
                }
                collected.extend_from_slice(line);
                collected.push(b'\n');
                Ok(())
            })
            .await?;
        if code != 0 {
            return Err(GrokBuildError::SignInRequired.into());
        }
        let text = std::str::from_utf8(&collected).map_err(|_| GrokBuildError::InvalidResponse)?;
        let acc = GrokBuildAccount::parse(text)?;
        *self.cached_account.lock() = Some(CachedAccount {
            session: session.map(str::to_string),
            account: acc.clone(),
        });
        Ok(acc)
    }

    /// Start the official client's subscription sign-in when the user selects Connect Grok.
    pub async fn sign_in(&self) -> Result<GrokBuildAccount, GrokBuildError> {
        self.sign_in_with(&["login".into(), "--oauth".into()]).await
    }

    /// The current native CLI documents browser OAuth as the default for login.
    pub async fn desktop_sign_in(&self) -> Result<GrokBuildAccount, GrokBuildError> {
        self.prepare_desktop_account()?;
        self.sign_in_with(&["login".into()]).await
    }

    fn prepare_desktop_account(&self) -> Result<(), GrokBuildError> {
        if !self.desktop_account {
            return Ok(());
        }
        let directory = self
            .auth_file
            .parent()
            .ok_or(GrokBuildError::RequestFailed)?;
        if matches!(fs::symlink_metadata(directory), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
        {
            #[cfg(target_os = "windows")]
            crate::chatgpt_plan_vault::prepare_private_directory(directory)
                .map_err(|_| GrokBuildError::RequestFailed)?;
            #[cfg(not(target_os = "windows"))]
            if create_subdirectory(directory).is_err() && fs::symlink_metadata(directory).is_err() {
                return Err(GrokBuildError::RequestFailed);
            }
        }
        self.check_desktop_account(false)
    }

    fn check_desktop_account(&self, signed_in: bool) -> Result<(), GrokBuildError> {
        if !self.desktop_account {
            return Ok(());
        }
        // The CLI owns the auth file. Freely only checks the location and
        // permissions, then selects it through GROK_AUTH_PATH. Every child
        // still gets a temporary GROK_HOME for config and session data.
        let directory = self
            .auth_file
            .parent()
            .ok_or(GrokBuildError::RequestFailed)?;
        let metadata =
            desktop_account_metadata(directory)?.ok_or(GrokBuildError::SignInRequired)?;
        if !metadata.is_dir() {
            return Err(GrokBuildError::RequestFailed);
        }
        #[cfg(target_os = "windows")]
        crate::chatgpt_plan_vault::verify_private_directory(directory)
            .map_err(|_| GrokBuildError::RequestFailed)?;
        match desktop_account_metadata(&self.auth_file)? {
            Some(file) if file.is_file() => Ok(()),
            None if signed_in => Err(GrokBuildError::SignInRequired),
            None => Ok(()),
            Some(_) => Err(GrokBuildError::RequestFailed),
        }
    }

    async fn sign_in_with(&self, args: &[String]) -> Result<GrokBuildAccount, GrokBuildError> {
        let code = self
            .run_process(args, Duration::from_secs(600), |_| Ok(()))
            .await?;
        self.invalidate_model_cache();
        if code != 0 {
            return Err(GrokBuildError::SignInFailed);
        }
        self.account(true).await
    }

    pub async fn generate<F>(
        &self,
        request: &LlmRequest,
        config: &XaiConfiguration,
        receive: F,
    ) -> Result<(), LlmError>
    where
        F: FnMut(LlmEvent) -> Result<(), LlmError> + Send,
    {
        self.generate_with_cancellation(request, config, None, receive)
            .await
    }

    async fn generate_with_cancellation<F>(
        &self,
        request: &LlmRequest,
        config: &XaiConfiguration,
        output: Option<&RequestOutput>,
        mut receive: F,
    ) -> Result<(), LlmError>
    where
        F: FnMut(LlmEvent) -> Result<(), LlmError> + Send,
    {
        let scope = DiagnosticScope {
            session: request.diagnostic_session_id,
            request: Some(request.diagnostic_request_id),
            source: None,
        };
        let started = Instant::now();
        let deadline = started
            .checked_add(if request.detailed {
                config.detailed_deadline
            } else {
                config.normal_deadline
            })
            .ok_or(XaiError::InvalidConfiguration)?;
        freely_diag::record(
            DiagnosticName::RequestStarted,
            DiagnosticLevel::Info,
            scope.clone(),
            &[(DiagnosticField::State, DiagnosticValue::state("grok_build"))],
            None,
        );

        let res: Result<(), LlmError> = async {
            ResponsesRequest::validate(request, config)?;
            let session = Some(request.session_cache_key.as_str());
            let mut account = self.account_for(session, false, deadline, output).await?;
            if !account.models.contains(&config.model) {
                // Re-check once uncached in case model list changed since session start.
                account = self.account_for(session, true, deadline, output).await?;
                if !account.models.contains(&config.model) {
                    return Err(LlmError::GrokBuild(GrokBuildError::ModelUnavailable));
                }
            }

            let mut run_dir = self.create_temp_workspace()?;
            let profile = run_dir.path.join("freely.md");
            run_dir.write_payload(
                "freely.md",
                format!("{PROFILE_HEADER}{}", request.trusted_instructions).as_bytes(),
            )?;

            let mut blocks = vec![serde_json::json!({
                "type": "text",
                "text": request.selected_context,
            })];
            if let Some(ref img) = request.image {
                let b64 = base64::engine::general_purpose::STANDARD.encode(&img.bytes);
                blocks.push(serde_json::json!({
                    "type": "image",
                    "data": b64,
                    "mimeType": img.format.mime_type(),
                }));
            }
            let prompt_path = run_dir.path.join("prompt.json");
            let prompt_bytes =
                serde_json::to_vec(&blocks).map_err(|_| GrokBuildError::InvalidResponse)?;
            run_dir.write_payload("prompt.json", &prompt_bytes)?;

            let args = vec![
                "--agent".to_string(),
                profile.display().to_string(),
                "--verbatim".to_string(),
                "--disallowed-tools".to_string(),
                DISABLED_TOOLS.to_string(),
                "--deny".to_string(),
                "*".to_string(),
                "--no-subagents".to_string(),
                "--disable-web-search".to_string(),
                "--max-turns".to_string(),
                "1".to_string(),
                "--output-format".to_string(),
                "streaming-messages-json".to_string(),
                "--include-partial-messages".to_string(),
                "--model".to_string(),
                config.model.clone(),
                "--reasoning-effort".to_string(),
                config.reasoning_effort.raw_value().to_string(),
                "--prompt-file".to_string(),
                prompt_path.display().to_string(),
            ];

            let mut parser = GrokBuildStreamParser::default();
            self.check_desktop_account(true)?;
            let code = self
                .run_in_workspace(&mut run_dir, &args, deadline, output, |line| {
                    let events = parser.consume(line)?;
                    for ev in events {
                        receive(ev)?;
                    }
                    Ok(())
                })
                .await?;

            if code != 0 {
                return Err(LlmError::GrokBuild(GrokBuildError::RequestFailed));
            }
            for ev in parser.finish()? {
                receive(ev)?;
            }
            Ok(())
        }
        .await;

        if matches!(
            &res,
            Err(LlmError::GrokBuild(
                GrokBuildError::ModelUnavailable
                    | GrokBuildError::RequestFailed
                    | GrokBuildError::SignInRequired
            ))
        ) {
            self.invalidate_model_cache();
        }

        match &res {
            Ok(()) => freely_diag::record(
                DiagnosticName::RequestFinished,
                DiagnosticLevel::Info,
                scope,
                &[(DiagnosticField::State, DiagnosticValue::state("grok_build"))],
                Some(started.elapsed().as_secs_f64()),
            ),
            Err(err) => freely_diag::record(
                if matches!(err, LlmError::Cancelled) {
                    DiagnosticName::RequestCancelled
                } else {
                    DiagnosticName::RequestFailed
                },
                if matches!(err, LlmError::Cancelled) {
                    DiagnosticLevel::Info
                } else {
                    DiagnosticLevel::Error
                },
                scope,
                &[
                    (DiagnosticField::State, DiagnosticValue::state("grok_build")),
                    (
                        DiagnosticField::Failure,
                        DiagnosticValue::failure(err.classified_failure()),
                    ),
                ],
                Some(started.elapsed().as_secs_f64()),
            ),
        }
        res
    }

    pub async fn run_process<F>(
        &self,
        args: &[String],
        timeout: Duration,
        mut on_line: F,
    ) -> Result<i32, GrokBuildError>
    where
        F: FnMut(&[u8]) -> Result<(), GrokBuildError>,
    {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or(GrokBuildError::TimedOut)?;
        self.run_with_cancellation(args, deadline, None, |line| {
            on_line(line).map_err(Into::into)
        })
        .await
        .map_err(process_error)
    }

    async fn run_with_cancellation<F>(
        &self,
        args: &[String],
        deadline: Instant,
        output: Option<&RequestOutput>,
        on_line: F,
    ) -> Result<i32, LlmError>
    where
        F: FnMut(&[u8]) -> Result<(), LlmError>,
    {
        let mut dir = self.create_temp_workspace()?;
        self.run_in_workspace(&mut dir, args, deadline, output, on_line)
            .await
    }

    fn create_temp_workspace(&self) -> Result<TempDirGuard, GrokBuildError> {
        let id = Uuid::new_v4();
        #[cfg(target_os = "macos")]
        let (path, ownership) = if let Some(gate) = &self.launch_gate {
            let (path, ownership) = MacGrokWorkspace::create(&gate.profile, id)
                .map_err(|_| GrokBuildError::RequestFailed)?;
            (path, Some(ownership))
        } else {
            (self.create_workspace_directory(id)?, None)
        };
        #[cfg(not(target_os = "macos"))]
        let path = self.create_workspace_directory(id)?;
        let dir = TempDirGuard {
            path,
            removal_allowed: true,
            #[cfg(target_os = "macos")]
            ownership,
            #[cfg(target_os = "macos")]
            work_directory: None,
        };
        let config =
            b"[cli]\nauto_update = false\n[grok_com_config]\ndisable_api_key_auth = true\n";
        #[cfg(target_os = "macos")]
        let dir = {
            let mut dir = dir;
            if let Some(owner) = &dir.ownership {
                dir.work_directory = Some(
                    owner
                        .prepare(config)
                        .map_err(|_| GrokBuildError::RequestFailed)?,
                );
                return Ok(dir);
            }
            dir
        };
        let home = dir.path.join("home");
        let work = dir.path.join("work");
        create_subdirectory(&home)?;
        create_subdirectory(&work)?;
        write_private_file(&home.join("config.toml"), config)?;
        Ok(dir)
    }

    fn create_workspace_directory(&self, id: Uuid) -> Result<PathBuf, GrokBuildError> {
        let mut root_builder = fs::DirBuilder::new();
        root_builder.recursive(true);
        #[cfg(unix)]
        root_builder.mode(0o700);
        root_builder
            .create(&self.temporary_root)
            .map_err(|_| GrokBuildError::RequestFailed)?;
        if !fs::symlink_metadata(&self.temporary_root)
            .is_ok_and(|metadata| metadata.file_type().is_dir())
        {
            return Err(GrokBuildError::RequestFailed);
        }
        let root = self
            .temporary_root
            .canonicalize()
            .map_err(|_| GrokBuildError::RequestFailed)?;
        let dir = root.join(id.to_string());
        #[cfg(target_os = "windows")]
        platform::create_private_dir(&dir)?;
        #[cfg(not(target_os = "windows"))]
        create_subdirectory(&dir)?;

        Ok(dir)
    }

    async fn run_in_workspace<F>(
        &self,
        workspace: &mut TempDirGuard,
        args: &[String],
        deadline: Instant,
        output: Option<&RequestOutput>,
        on_line: F,
    ) -> Result<i32, LlmError>
    where
        F: FnMut(&[u8]) -> Result<(), LlmError>,
    {
        if let Some(output) = output {
            output.check_cancelled()?;
        }
        if Instant::now() >= deadline {
            return Err(GrokBuildError::TimedOut.into());
        }
        let inherited = std::env::vars_os()
            .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
            .collect();
        let env =
            Self::sanitized_environment(&workspace.path.join("home"), &self.auth_file, &inherited);
        let mut command = Command::new(&self.executable);
        command
            .current_dir(workspace.path.join("work"))
            .stdin(Stdio::null());
        #[cfg(target_os = "macos")]
        let mut grant = if let Some(gate) = &self.launch_gate {
            let (grant, stdin) = UnixStream::pair().map_err(|_| GrokBuildError::RequestFailed)?;
            let cookie = workspace
                .ownership
                .as_ref()
                .ok_or(GrokBuildError::RequestFailed)?
                .id;
            let work_fd = workspace
                .work_directory
                .as_ref()
                .ok_or(GrokBuildError::RequestFailed)?
                .as_raw_fd();
            let role_fd = gate.role.as_raw_fd();
            command = Command::new(&gate.helper);
            command
                .arg(MAC_GROK_EXEC_GATE)
                .arg(cookie.simple().to_string())
                .arg(role_fd.to_string())
                .arg(&self.executable)
                .stdin(Stdio::from(OwnedFd::from(stdin)));
            // Both handles stay open through spawn. Only the exact role lease
            // crosses this exec, and the gate restores CLOEXEC on it.
            unsafe {
                command.as_std_mut().pre_exec(move || {
                    if libc::fchdir(work_fd) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    let flags = libc::fcntl(role_fd, libc::F_GETFD);
                    if flags == -1
                        || libc::fcntl(role_fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) == -1
                    {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            Some((gate, grant, cookie))
        } else {
            None
        };
        command
            .args(args)
            .env_clear()
            .envs(env)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        #[cfg(target_os = "windows")]
        platform::prepare_command(&mut command);

        #[cfg(target_os = "macos")]
        let mut child = {
            // Keep launch separate from async pipe registration so a launch
            // failure cannot leave the staged request behind.
            if let Some(retirement) = &self.retirement {
                retirement.admit()?;
            }
            let child = match command.as_std_mut().spawn() {
                Ok(child) => child,
                Err(_) => {
                    if let Some(retirement) = &self.retirement {
                        retirement.retired();
                    }
                    return Err(GrokBuildError::NotInstalled.into());
                }
            };
            workspace.removal_allowed = false;
            MacGrokChild(Some(child))
        };
        #[cfg(not(target_os = "macos"))]
        let mut child = command.spawn().map_err(|_| GrokBuildError::NotInstalled)?;
        #[cfg(unix)]
        let mut process_group = UnixProcessGroup(child.id().map(|pid| pid as libc::pid_t));
        #[cfg(target_os = "macos")]
        let mut receipt = None;
        #[cfg(target_os = "macos")]
        let launch = if let Some((gate, writer, cookie)) = &mut grant {
            // The gate can execute the CLI only after this exact group is
            // recorded. Dropping the socket before granting leaves it inert.
            process_group
                .0
                .ok_or(GrokBuildError::InvalidResponse)
                .and_then(|group| {
                    MacGrokReceipt::record(&gate.profile, group, *cookie)
                        .and_then(|record| {
                            receipt = Some(record);
                            std::io::Write::write_all(writer, cookie.as_bytes())
                        })
                        .map_err(|_| GrokBuildError::RequestFailed)
                })
        } else {
            Ok(())
        };
        // Keep the connected peer until the gate can authenticate it. A failed
        // authorization instead closes the socket without admitting execution.
        #[cfg(target_os = "macos")]
        if launch.is_err() {
            drop(grant.take());
        }
        #[cfg(target_os = "windows")]
        let job = match platform::attach_and_start(&child) {
            Ok(job) => job,
            Err(error) => {
                let _ = child.kill().await;
                return Err(error.into());
            }
        };
        #[cfg(target_os = "macos")]
        let stdout = child.stdout();
        #[cfg(not(target_os = "macos"))]
        let stdout = child.stdout.take().ok_or(GrokBuildError::InvalidResponse)?;

        let run = async {
            #[cfg(target_os = "macos")]
            launch?;
            #[cfg(target_os = "macos")]
            let stdout = stdout?;
            read_bounded_output(BufReader::new(stdout), on_line).await?;
            #[cfg(target_os = "macos")]
            {
                process_group.wait_for_leader().await
            }
            #[cfg(not(target_os = "macos"))]
            {
                let status = child
                    .wait()
                    .await
                    .map_err(|_| GrokBuildError::InvalidResponse)?;
                Ok(status.code().unwrap_or(1))
            }
        };
        let result = tokio::select! {
            biased;
            _ = self.wait_for_cancellation(output) => Err(LlmError::Cancelled),
            result = tokio::time::timeout_at(deadline.into(), run) => {
                result.unwrap_or_else(|_| Err(GrokBuildError::TimedOut.into()))
            }
        };

        #[cfg(target_os = "macos")]
        let result = {
            let (result, group_retired) = process_group.finish(&mut child, result, deadline).await;
            workspace.removal_allowed = group_retired;
            if group_retired {
                if let Some(receipt) = receipt {
                    let _ = receipt.forget();
                }
                if let Some(retirement) = &self.retirement {
                    retirement.retired();
                }
            }
            result
        };
        #[cfg(all(unix, not(target_os = "macos")))]
        if result.is_err() {
            process_group.terminate(&mut child).await;
        } else {
            // The leader has already been reaped. Do not address its PID again.
            process_group.0 = None;
        }
        #[cfg(target_os = "windows")]
        drop(job);
        #[cfg(not(unix))]
        if result.is_err() {
            let _ = child.kill().await;
        }
        result
    }

    async fn wait_for_cancellation(&self, output: Option<&RequestOutput>) {
        #[cfg(target_os = "macos")]
        if let Some(retirement) = &self.retirement {
            tokio::select! {
                _ = retirement.cancelled() => (),
                _ = wait_for_request_cancellation(output) => (),
            }
            return;
        }
        wait_for_request_cancellation(output).await;
    }
}

fn process_error(error: LlmError) -> GrokBuildError {
    match error {
        LlmError::GrokBuild(error) => error,
        _ => GrokBuildError::RequestFailed,
    }
}

async fn wait_for_request_cancellation(output: Option<&RequestOutput>) {
    match output {
        Some(output) => output.cancelled().await,
        None => std::future::pending().await,
    }
}

async fn read_bounded_output(
    mut reader: impl tokio::io::AsyncBufRead + Unpin,
    mut on_line: impl FnMut(&[u8]) -> Result<(), LlmError>,
) -> Result<(), LlmError> {
    const MAX_LINE: usize = 1_024 * 1_024;
    const MAX_OUTPUT: usize = 4 * MAX_LINE;
    let mut line = Vec::new();
    let mut total = 0;
    loop {
        let available = reader
            .fill_buf()
            .await
            .map_err(|_| GrokBuildError::InvalidResponse)?;
        if available.is_empty() {
            if !line.is_empty() {
                on_line(&line)?;
            }
            return Ok(());
        }
        let end = available.iter().position(|byte| *byte == b'\n');
        let bytes = end.unwrap_or(available.len());
        let consumed = bytes + usize::from(end.is_some());
        total += consumed;
        if total > MAX_OUTPUT || line.len() + bytes > MAX_LINE {
            return Err(GrokBuildError::OutputTooLarge.into());
        }
        line.extend_from_slice(&available[..bytes]);
        reader.consume(consumed);
        if end.is_some() {
            while line.last() == Some(&b'\r') {
                line.pop();
            }
            if !line.is_empty() {
                on_line(&line)?;
                line.clear();
            }
        }
    }
}

struct TempDirGuard {
    path: PathBuf,
    removal_allowed: bool,
    #[cfg(target_os = "macos")]
    ownership: Option<MacGrokWorkspace>,
    #[cfg(target_os = "macos")]
    work_directory: Option<std::fs::File>,
}

impl TempDirGuard {
    fn write_payload(&self, name: &str, bytes: &[u8]) -> Result<(), GrokBuildError> {
        #[cfg(target_os = "macos")]
        if let Some(owner) = &self.ownership {
            return owner
                .write_payload(name, bytes)
                .map_err(|_| GrokBuildError::RequestFailed);
        }
        write_private_file(&self.path.join(name), bytes)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if self.removal_allowed {
            #[cfg(target_os = "macos")]
            let cleanup = match self.ownership.take() {
                Some(record) => record.reclaim(),
                None => fs::remove_dir_all(&self.path),
            };
            #[cfg(not(target_os = "macos"))]
            let cleanup = fs::remove_dir_all(&self.path);
            if cleanup.is_ok() {
                return;
            }
        }
        freely_diag::record(
            DiagnosticName::GrokWorkspaceCleanupIncomplete,
            DiagnosticLevel::Warning,
            DiagnosticScope::default(),
            &[],
            None,
        );
    }
}

#[cfg(target_os = "macos")]
struct MacGrokChild(Option<std::process::Child>);

#[cfg(target_os = "macos")]
impl MacGrokChild {
    fn id(&self) -> Option<u32> {
        self.0.as_ref().map(std::process::Child::id)
    }

    fn stdout(&mut self) -> Result<tokio::process::ChildStdout, GrokBuildError> {
        let pipe = self
            .0
            .as_mut()
            .and_then(|child| child.stdout.take())
            .ok_or(GrokBuildError::InvalidResponse)?;
        tokio::process::ChildStdout::from_std(pipe).map_err(|_| GrokBuildError::InvalidResponse)
    }

    async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        let child = self.0.as_mut().expect("the Grok child is owned until drop");
        loop {
            if let Some(status) = try_wait_macos_child(child)? {
                return Ok(status);
            }
            tokio::time::sleep(PROCESS_POLL_INTERVAL).await;
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for MacGrokChild {
    fn drop(&mut self) {
        let Some(mut child) = self.0.take() else {
            return;
        };
        if matches!(try_wait_macos_child(&mut child), Ok(None)) {
            // The group guard signals first. Retain the direct child handle
            // through reaping even when the request future is aborted.
            let _ = child.kill();
            tokio::task::spawn_blocking(move || {
                let _ = child.wait();
            });
        }
    }
}

#[cfg(target_os = "macos")]
fn try_wait_macos_child(
    child: &mut std::process::Child,
) -> std::io::Result<Option<std::process::ExitStatus>> {
    loop {
        match child.try_wait() {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            result => return result,
        }
    }
}

#[cfg(unix)]
struct UnixProcessGroup(Option<libc::pid_t>);

#[cfg(unix)]
impl UnixProcessGroup {
    fn signal(&self, signal: libc::c_int) {
        if let Some(id) = self.0 {
            // Spawn assigned this child a fresh process group before it executed.
            unsafe { libc::kill(-id, signal) };
        }
    }

    #[cfg(target_os = "macos")]
    async fn wait_for_leader(&self) -> Result<(), LlmError> {
        let pid = self.0.ok_or(GrokBuildError::InvalidResponse)?;
        while !macos_child_exited(pid).map_err(|_| GrokBuildError::InvalidResponse)? {
            tokio::time::sleep(PROCESS_POLL_INTERVAL).await;
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    async fn finish(
        &mut self,
        child: &mut MacGrokChild,
        request: Result<(), LlmError>,
        deadline: Instant,
    ) -> (Result<i32, LlmError>, bool) {
        let Some(pid) = self.0 else {
            return (
                request.and(Err(GrokBuildError::InvalidResponse.into())),
                false,
            );
        };
        let cleanup_deadline = if request.is_err() {
            let stop_deadline = Instant::now() + TERMINATE_GRACE;
            if macos_child_exited(pid).is_ok_and(|exited| !exited) {
                self.signal(libc::SIGTERM);
                // Leave time to reap and confirm the group after a forced exit.
                let term_deadline = stop_deadline - FORCE_EXIT_CONFIRMATION;
                let _ = tokio::time::timeout_at(term_deadline.into(), self.wait_for_leader()).await;
            }
            stop_deadline
        } else {
            deadline.min(Instant::now() + TERMINATE_GRACE)
        };
        // The unreaped leader reserves this process-group ID for the final signal.
        if macos_child_exited(pid).is_err() {
            self.0 = None;
            return (
                request.and(Err(GrokBuildError::InvalidResponse.into())),
                false,
            );
        }
        self.signal(libc::SIGKILL);
        self.0 = None;
        let retire = async {
            let status = child
                .wait()
                .await
                .map_err(|_| GrokBuildError::InvalidResponse)?;
            loop {
                // After reaping, probe only. A reused group can delay cleanup but
                // cannot make a surviving member of our original group disappear.
                if unsafe { libc::kill(-pid, 0) } == -1 {
                    match std::io::Error::last_os_error().raw_os_error() {
                        Some(libc::ESRCH) => return Ok(status.code().unwrap_or(1)),
                        Some(libc::EPERM) => {}
                        _ => return Err(GrokBuildError::InvalidResponse.into()),
                    }
                }
                tokio::time::sleep(PROCESS_POLL_INTERVAL).await;
            }
        };
        let retirement = tokio::time::timeout_at(cleanup_deadline.into(), retire)
            .await
            .unwrap_or_else(|_| Err(GrokBuildError::TimedOut.into()));
        let group_retired = retirement.is_ok();
        (request.and(retirement), group_retired)
    }

    #[cfg(not(target_os = "macos"))]
    async fn terminate(&mut self, child: &mut tokio::process::Child) {
        let Some(pid) = self.0 else {
            let _ = child.kill().await;
            return;
        };
        self.signal(libc::SIGTERM);
        // Observe the leader's exit without reaping it. Its process-group ID stays
        // reserved until any remaining group members have been killed.
        let mut exit = tokio::task::spawn_blocking(move || observe_unix_exit(pid));
        let grace = tokio::time::timeout(TERMINATE_GRACE, &mut exit).await;
        self.signal(libc::SIGKILL);
        if grace.is_err() {
            let _ = exit.await;
        }
        self.0 = None;
        let _ = child.wait().await;
    }
}

#[cfg(target_os = "macos")]
fn macos_child_exited(pid: libc::pid_t) -> std::io::Result<bool> {
    // waitid reports exit without releasing the leader PID. WNOHANG lets the
    // request deadline and the cancellation path interrupt the wait.
    let mut status: libc::siginfo_t = unsafe { std::mem::zeroed() };
    loop {
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut status,
                libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
            )
        };
        if result == 0 {
            return Ok(unsafe { status.si_pid() } == pid);
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn observe_unix_exit(pid: libc::pid_t) {
    let mut status = std::mem::MaybeUninit::uninit();
    loop {
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                status.as_mut_ptr(),
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        if result == 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
        {
            return;
        }
    }
}

#[cfg(unix)]
impl Drop for UnixProcessGroup {
    fn drop(&mut self) {
        self.signal(libc::SIGKILL);
    }
}

fn create_subdirectory(path: &Path) -> Result<(), GrokBuildError> {
    #[cfg(unix)]
    let result = fs::DirBuilder::new().mode(0o700).create(path);
    #[cfg(not(unix))]
    let result = fs::create_dir(path);
    result.map_err(|_| GrokBuildError::RequestFailed)
}

fn desktop_account_metadata(path: &Path) -> Result<Option<fs::Metadata>, GrokBuildError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if private_desktop_account_entry(&metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        _ => Err(GrokBuildError::RequestFailed),
    }
}

fn private_desktop_account_entry(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return false;
    }
    #[cfg(unix)]
    {
        metadata.mode() & 0o077 == 0 && metadata.uid() == unsafe { libc::geteuid() }
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;
        use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0
    }
    #[cfg(not(any(unix, target_os = "windows")))]
    {
        false
    }
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), GrokBuildError> {
    use std::io::Write as _;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    options
        .open(path)
        .and_then(|mut file| file.write_all(bytes))
        .map_err(|_| GrokBuildError::RequestFailed)
}

pub struct GrokBuildProvider {
    pub runtime: GrokBuildRuntime,
    pub configuration: XaiConfiguration,
    budget: Arc<SharedRequestBudget>,
    jobs: RequestJobs,
}

impl GrokBuildProvider {
    pub fn new(
        runtime: GrokBuildRuntime,
        configuration: XaiConfiguration,
        budget: Arc<SharedRequestBudget>,
    ) -> Self {
        Self {
            runtime,
            configuration,
            budget,
            jobs: RequestJobs::default(),
        }
    }
}

impl LlmProviding for GrokBuildProvider {
    fn stream(
        &self,
        request: LlmRequest,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        Box::pin(async move {
            let epoch = self.jobs.admission_epoch()?;
            let runtime = self.runtime.clone();
            let config = self.configuration.clone();
            let budget = Arc::clone(&self.budget);
            self.jobs.spawn(epoch, move |output| async move {
                output.check_cancelled()?;
                budget.acquire()?;
                runtime
                    .generate_with_cancellation(&request, &config, Some(&output), |event| {
                        output.emit(event)
                    })
                    .await
            })
        })
    }

    fn cancel_all(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(self.jobs.cancel_all())
    }
}

/// Captures one explicit connection choice for its lifetime. NEVER silently falls back
/// from Grok subscription to API key!
pub struct SelectedLlmProvider {
    inner: Arc<dyn LlmProviding>,
}

impl SelectedLlmProvider {
    pub fn build_grok(
        temporary_root: PathBuf,
        configuration: XaiConfiguration,
        budget: Arc<SharedRequestBudget>,
    ) -> Result<Self, LlmError> {
        let runtime = GrokBuildRuntime::installed_in(temporary_root)?;
        Ok(Self::with_grok_runtime(runtime, configuration, budget))
    }

    pub fn with_grok_runtime(
        runtime: GrokBuildRuntime,
        configuration: XaiConfiguration,
        budget: Arc<SharedRequestBudget>,
    ) -> Self {
        Self {
            inner: Arc::new(GrokBuildProvider::new(runtime, configuration, budget)),
        }
    }

    pub fn build(
        credentials: Arc<dyn CredentialStoring>,
        use_grok_build: bool,
        configuration: XaiConfiguration,
        budget: Arc<SharedRequestBudget>,
    ) -> Result<Self, LlmError> {
        if use_grok_build {
            return Self::build_grok(
                PreferencesStore::default_directory().join("GrokRuns"),
                configuration,
                budget,
            );
        }
        Ok(Self {
            inner: Arc::new(XaiResponsesProvider::new(
                credentials,
                configuration,
                budget,
            )),
        })
    }

    pub fn build_subscription(
        subscription: Arc<OAuthTokenClient>,
        configuration: XaiConfiguration,
        budget: Arc<SharedRequestBudget>,
    ) -> Self {
        Self {
            inner: Arc::new(XaiResponsesProvider::with_subscription(
                subscription,
                configuration,
                budget,
            )),
        }
    }
}

impl LlmProviding for SelectedLlmProvider {
    fn stream(
        &self,
        request: LlmRequest,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        self.inner.stream(request)
    }

    fn cancel_all(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        self.inner.cancel_all()
    }
}

#[cfg(all(test, any(unix, target_os = "windows")))]
mod desktop_account_tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_launch_gate_rejects_closed_and_mismatched_grants() {
        let cookie = Uuid::new_v4();
        assert!(read_mac_grok_grant(cookie.as_bytes().as_slice(), cookie).is_ok());
        assert_eq!(
            read_mac_grok_grant(&cookie.as_bytes()[..15], cookie)
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert_eq!(
            read_mac_grok_grant(&[0; 16][..], cookie)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn session_stop_requires_proof_for_each_admitted_group() {
        let retirement = GrokMacRetirement::default();
        let request = retirement.clone();
        retirement.admit().unwrap();
        request.admit().unwrap();
        request.retired();

        assert!(!retirement.seal());
        assert!(matches!(request.admit(), Err(LlmError::Cancelled)));
        request.retired();
        assert!(!retirement.seal());

        let clean = GrokMacRetirement::default();
        clean.admit().unwrap();
        clean.retired();
        assert!(clean.seal());
        assert!(matches!(clean.admit(), Err(LlmError::Cancelled)));
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn cancelling_preparation_retires_the_catalog_group() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let executable = root.path().join("grok");
        fs::write(
            &executable,
            "#!/bin/sh\nprintf 'ready\\n'\nexec /bin/sleep 10\n",
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();

        let retirement = GrokMacRetirement::default();
        let runtime = GrokBuildRuntime::new(
            executable,
            root.path().join("auth.json"),
            root.path().join("runs"),
        )
        .with_mac_retirement(retirement.clone());
        let result = runtime
            .run_with_cancellation(
                &["models".into()],
                Instant::now() + Duration::from_secs(5),
                None,
                |line| {
                    assert_eq!(line, b"ready");
                    retirement.cancel_preparation();
                    Ok(())
                },
            )
            .await;

        assert!(matches!(result, Err(LlmError::Cancelled)));
        assert!(matches!(retirement.admit(), Err(LlmError::Cancelled)));
        assert!(retirement.seal());
        assert_eq!(fs::read_dir(&runtime.temporary_root).unwrap().count(), 0);
    }

    #[test]
    fn desktop_requires_its_own_cli_credentials_in_ephemeral_workspaces() {
        let root = tempfile::tempdir().unwrap();
        let default_home = root.path().join(".grok");
        fs::create_dir(&default_home).unwrap();
        let default_auth = default_home.join("auth.json");
        write_private_file(&default_auth, b"default-profile-marker").unwrap();

        let data = root.path().join("Desktop");
        fs::create_dir(&data).unwrap();
        let runtime = GrokBuildRuntime::with_desktop_account(root.path().join("grok"), &data);
        assert!(matches!(
            runtime.check_desktop_account(true),
            Err(GrokBuildError::SignInRequired)
        ));
        runtime.prepare_desktop_account().unwrap();
        assert!(matches!(
            runtime.check_desktop_account(true),
            Err(GrokBuildError::SignInRequired)
        ));
        write_private_file(&runtime.auth_file, b"desktop-profile-marker").unwrap();
        runtime.check_desktop_account(true).unwrap();

        let inherited = [
            (
                "GROK_AUTH_PATH".to_string(),
                default_auth.display().to_string(),
            ),
            ("GROK_HOME".to_string(), default_home.display().to_string()),
            ("XAI_API_KEY".to_string(), "test-key".to_string()),
        ]
        .into();
        let run = runtime.create_temp_workspace().unwrap();
        let run_home = run.path.join("home");
        let env =
            GrokBuildRuntime::sanitized_environment(&run_home, &runtime.auth_file, &inherited);
        assert_eq!(
            env.get("GROK_AUTH_PATH"),
            Some(&runtime.auth_file.display().to_string())
        );
        assert_eq!(env.get("GROK_HOME"), Some(&run_home.display().to_string()));
        assert!(!env.contains_key("XAI_API_KEY"));
        assert!(!run_home.join("auth.json").exists());
        drop(run);
        assert_eq!(fs::read(default_auth).unwrap(), b"default-profile-marker");
        assert_eq!(
            fs::read(&runtime.auth_file).unwrap(),
            b"desktop-profile-marker"
        );
    }

    #[cfg(unix)]
    #[test]
    fn desktop_rejects_a_credential_link_to_the_default_profile() {
        let root = tempfile::tempdir().unwrap();
        let runtime = GrokBuildRuntime::with_desktop_account(root.path().join("grok"), root.path());
        runtime.prepare_desktop_account().unwrap();
        let default_auth = root.path().join("default-auth.json");
        write_private_file(&default_auth, b"default-profile-marker").unwrap();
        std::os::unix::fs::symlink(default_auth, &runtime.auth_file).unwrap();
        assert!(matches!(
            runtime.check_desktop_account(true),
            Err(GrokBuildError::RequestFailed)
        ));
        assert!(matches!(
            runtime.prepare_desktop_account(),
            Err(GrokBuildError::RequestFailed)
        ));
    }
}
