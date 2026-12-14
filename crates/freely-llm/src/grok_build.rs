//! Grok Build is an isolated subscription CLI. The desktop and the standalone
//! runtime use different auth directories. Each request owns its temporary
//! files until the child process tree is confirmed retired.
//!
//! - `account` checks the active CLI profile and caches its model list per session.
//! - `workspace` stages the prompt without putting meeting text in argv.
//! - `process` owns spawning, cancellation, timeouts and native group cleanup.
//! - `stream` validates public reply events independently of the CLI process.

mod account;
#[cfg(target_os = "macos")]
mod macos;
mod process;
mod stream;
#[cfg(target_os = "windows")]
mod windows;
mod workspace;

pub use account::GrokBuildAccount;
#[cfg(target_os = "macos")]
pub use macos::receipts::{mac_grok_cleanup_exclusions, mac_grok_receipts_clear};
#[cfg(target_os = "macos")]
pub use macos::{run_mac_grok_exec_gate, GrokMacRetirement, MAC_GROK_EXEC_GATE};
pub use stream::GrokBuildStreamParser;

use crate::credentials::CredentialStoring;
use crate::jobs::{RequestJobs, RequestOutput};
use crate::request::ResponsesRequest;
use crate::types::{
    GrokBuildError, LlmError, LlmEvent, LlmEventStream, LlmProviding, LlmRequest,
    SharedRequestBudget, XaiConfiguration, XaiError,
};
use crate::xai::OAuthTokenClient;
use crate::xai::XaiResponsesProvider;
use freely_diag::{
    DiagnosticField, DiagnosticLevel, DiagnosticName, DiagnosticScope, DiagnosticValue,
};
use freely_storage::PreferencesStore;
use parking_lot::Mutex;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::Mutex as AsyncMutex;

pub use freely_storage::GROK_RUN_PROFILE_HEADER as PROFILE_HEADER;

pub const DISABLED_TOOLS: &str = "bash,run_terminal_cmd,run_terminal_command,read_file,search_replace,list_dir,grep,kill_command_or_subagent,todo_write,get_command_or_subagent_output,spawn_subagent,scheduler_create,scheduler_delete,scheduler_list,monitor,search_tool,use_tool,workflow,enter_plan_mode,exit_plan_mode,ask_user_question,image_gen,image_edit,image_to_video,reference_to_video,write,Agent";

/// CLI location, profile and model cache shared by all turns of a session.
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
        self.temporary_root = macos::receipts::managed_workspace_root(&profile);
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
        receive: F,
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

        let res = self
            .run_generation(request, config, deadline, output, receive)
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

    async fn run_generation<F>(
        &self,
        request: &LlmRequest,
        config: &XaiConfiguration,
        deadline: Instant,
        output: Option<&RequestOutput>,
        mut receive: F,
    ) -> Result<(), LlmError>
    where
        F: FnMut(LlmEvent) -> Result<(), LlmError> + Send,
    {
        ResponsesRequest::validate(request, config)?;
        self.require_model(&request.session_cache_key, &config.model, deadline, output)
            .await?;
        let mut run_dir = self.create_temp_workspace()?;
        let args = run_dir.stage_request(request, config)?;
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
    fn input_token_limit(&self, detailed: bool) -> usize {
        self.configuration.token_budget().input(detailed, 0)
    }

    fn visual_input_token_limit(&self, detailed: bool) -> usize {
        self.configuration
            .token_budget()
            .input(detailed, crate::limits::IMAGE_TOKENS)
    }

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

/// Captures one explicit connection choice for its lifetime. A subscription
/// failure must never silently fall back to a separately billed API key.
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
    fn input_token_limit(&self, detailed: bool) -> usize {
        self.inner.input_token_limit(detailed)
    }

    fn visual_input_token_limit(&self, detailed: bool) -> usize {
        self.inner.visual_input_token_limit(detailed)
    }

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
