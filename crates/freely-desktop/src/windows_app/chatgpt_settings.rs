//! ChatGPT settings lifetime and active command. Only browser waiting can
//! be cancelled. Durable account operations continue after the window closes.
mod view;

pub(super) use view::render;

use super::answer_setup::retire_displaced_credentials;
use super::SetupWindow;
use freely_desktop::chatgpt_plan::{
    DesktopChatGptAccount, DesktopChatGptPlan, DesktopChatGptPlanError, DesktopChatGptSignInChoice,
    PresentedRegistration,
};
use freely_llm::{ChatGptModel, ChatGptPlanSignOut, WindowsChatGptPlanVault};
use freely_storage::{ChatGptPlanAnswerSettings, DesktopSettings, DesktopSettingsStore};
use gpui::{Context, Task};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::oneshot;
use tokio::task::AbortHandle;
use uuid::Uuid;
use windows::core::{w, HSTRING};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWDEFAULT;

#[derive(Default)]
pub(super) struct ChatGptSettings {
    selected: Option<ChatGptPlanAnswerSettings>,
    accounts: Vec<Uuid>,
    pending_registration: Option<PresentedRegistration>,
    account: Option<DesktopChatGptAccount>,
    models: Vec<ChatGptModel>,
    page: usize,
    job: Option<Job>,
    notice: Option<Notice>,
    error: Option<Failure>,
}

struct Job {
    id: Uuid,
    mode: Operation,
    // Only browser waiting is abortable. Other explicit operations may be
    // completing a durable refresh or revocation after the view closes.
    abort: Option<AbortHandle>,
    observer: Option<Task<()>>,
}

impl Drop for Job {
    fn drop(&mut self) {
        if let Some(abort) = self.abort.take() {
            abort.abort();
        }
    }
}

#[derive(Clone, Copy)]
enum Operation {
    Working,
    Browser,
}

enum SignIn {
    New,
    Existing(Uuid),
    Resume(PresentedRegistration),
}

enum Command {
    Inspect,
    SignIn(SignIn),
    Profile(Uuid),
    Approve(Uuid),
    Withdraw(Uuid),
    Catalog(Uuid),
    Select(Uuid, String),
    Disconnect(Uuid),
    DiscardPending(PresentedRegistration),
}

enum Effect {
    Inspected,
    SignedIn(DesktopChatGptAccount),
    Profile(DesktopChatGptAccount),
    Approved(DesktopChatGptAccount),
    Withdrawn,
    Models(DesktopChatGptAccount, Vec<ChatGptModel>),
    Selected { cleanup_failed: bool },
    Disconnected(ChatGptPlanSignOut),
    PendingDiscarded,
}

struct JobResult {
    settings: Result<DesktopSettings, Failure>,
    effect: Result<Effect, Failure>,
}

struct BrowserHandoff {
    url: reqwest::Url,
    accepted: oneshot::Sender<Result<(), Failure>>,
}

#[derive(Clone, Copy)]
enum Notice {
    SignedIn,
    PlanApproved,
    PlanWithdrawn,
    Selected { cleanup_failed: bool },
    RemoteSignOut,
    LocalSignOut,
    PendingDiscarded,
}

#[derive(Clone, Copy)]
enum Failure {
    Settings,
    Credentials,
    SignInRequired,
    ApprovalRequired,
    PermissionMissing,
    PendingExists,
    PendingMissing,
    Changed,
    Verification,
    BrowserCancelled,
    BrowserLaunch,
    TimedOut,
    RateLimited,
    Connection,
    Unexpected,
}

impl From<DesktopChatGptPlanError> for Failure {
    fn from(error: DesktopChatGptPlanError) -> Self {
        use freely_llm::{
            ChatGptAuthError as Auth, ChatGptPlanError as Plan, ChatGptPlanStateError as State,
        };
        use DesktopChatGptPlanError as Error;

        match error.into_plan_cause() {
            Error::Settings(_) | Error::ClockUnavailable => Self::Settings,
            Error::SignInRequired
            | Error::SelectionMissing
            | Error::Stored(State::ReauthorizationRequired) => Self::SignInRequired,
            Error::Vault(_) | Error::Stored(_) => Self::Credentials,
            Error::PendingExists => Self::PendingExists,
            Error::PendingMissing => Self::PendingMissing,
            Error::SelectionChanged => Self::Changed,
            Error::VerificationFailed | Error::Response(_) => Self::Verification,
            Error::Authentication(auth) => match auth {
                Auth::PlanApprovalRequired => Self::ApprovalRequired,
                Auth::PlanPermissionMissing => Self::PermissionMissing,
                Auth::SessionExpired | Auth::InvalidGrant => Self::SignInRequired,
                Auth::Denied => Self::BrowserCancelled,
                Auth::TimedOut => Self::TimedOut,
                Auth::Connection => Self::Connection,
                _ => Self::Unexpected,
            },
            Error::Provider(Plan::RateLimited { .. }) => Self::RateLimited,
            Error::Provider(Plan::Network) => Self::Connection,
            Error::Provider(Plan::ModelUnavailable) => Self::Verification,
            Error::Provider(_) => Self::Unexpected,
        }
    }
}

impl ChatGptSettings {
    fn update_selection(&mut self, settings: &DesktopSettings) {
        self.selected = settings.chatgpt_answer.clone();
        self.pending_registration = PresentedRegistration::displayed(settings);
        self.accounts = settings.chatgpt.as_ref().map_or_else(Vec::new, |metadata| {
            metadata
                .accounts()
                .iter()
                .map(|account| account.account_id)
                .collect()
        });
        if self
            .account
            .as_ref()
            .is_some_and(|account| !self.accounts.contains(&account.account_id))
        {
            self.account = None;
            self.models.clear();
        }
    }

    fn apply(&mut self, effect: Effect) {
        self.notice = match effect {
            Effect::Inspected => None,
            Effect::SignedIn(account) => {
                self.account = Some(account);
                self.models.clear();
                Some(Notice::SignedIn)
            }
            Effect::Profile(account) => {
                self.account = Some(account);
                self.models.clear();
                None
            }
            Effect::Approved(account) => {
                self.account = Some(account);
                Some(Notice::PlanApproved)
            }
            Effect::Withdrawn => {
                if let Some(account) = &mut self.account {
                    account.plan_use_approved = false;
                }
                self.models.clear();
                Some(Notice::PlanWithdrawn)
            }
            Effect::Models(account, models) => {
                self.account = Some(account);
                self.models = models;
                self.page = 0;
                None
            }
            Effect::Selected { cleanup_failed } => Some(Notice::Selected { cleanup_failed }),
            Effect::Disconnected(result) => {
                self.account = None;
                self.models.clear();
                Some(match result {
                    ChatGptPlanSignOut::LocalOnly => Notice::LocalSignOut,
                    ChatGptPlanSignOut::Revoked | ChatGptPlanSignOut::AlreadySignedOut => {
                        Notice::RemoteSignOut
                    }
                })
            }
            Effect::PendingDiscarded => Some(Notice::PendingDiscarded),
        };
    }
}

impl SetupWindow {
    pub(super) fn open_chatgpt_settings(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden()
            || self.speech_setup.is_some()
            || self.speech_consent.is_some()
            || self.chatgpt_settings.is_some()
            || self.grok_build_settings.is_some()
            || self.pending_plan_start.is_some()
            || !self
                .desktop
                .as_ref()
                .is_some_and(|desktop| desktop.is_idle())
        {
            return;
        }
        self.answer_setup = None;
        self.chatgpt_settings = Some(ChatGptSettings::default());
        self.run_chatgpt_command(Command::Inspect, cx);
    }

    pub(super) fn discard_chatgpt_settings(&mut self, cx: &mut Context<Self>) {
        if self.chatgpt_settings.take().is_some() {
            cx.notify();
        }
    }

    pub(super) fn close_chatgpt_settings(&mut self, cx: &mut Context<Self>) {
        self.discard_chatgpt_settings(cx);
        if !self.display_ui_hidden() {
            self.open_answers(cx);
        }
    }

    fn cancel_chatgpt_operation(&mut self, cx: &mut Context<Self>) {
        let Some(settings) = self
            .chatgpt_settings
            .as_mut()
            .filter(|settings| settings.job.as_ref().is_some_and(|job| job.abort.is_some()))
        else {
            return;
        };
        drop(settings.job.take());
        // A verified callback may have persisted a pending registration before
        // cancellation. Refresh the visible state without reopening its vault.
        self.run_chatgpt_command(Command::Inspect, cx);
    }

    fn run_chatgpt_command(&mut self, command: Command, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            self.discard_chatgpt_settings(cx);
            return;
        }
        let Some(desktop) = self.desktop.as_ref().filter(|desktop| desktop.is_idle()) else {
            return;
        };
        let Some(settings) = self
            .chatgpt_settings
            .as_mut()
            .filter(|settings| settings.job.is_none())
        else {
            return;
        };
        let Some(directory) = desktop
            .settings_store
            .file_path()
            .parent()
            .map(|path| path.to_owned())
        else {
            settings.error = Some(Failure::Settings);
            cx.notify();
            return;
        };

        settings.error = None;
        settings.notice = None;
        if matches!(command, Command::Profile(_) | Command::SignIn(_)) {
            settings.account = None;
            settings.models.clear();
        }
        let id = Uuid::new_v4();
        let abortable = matches!(command, Command::SignIn(_));
        let durable_work =
            (!matches!(command, Command::Inspect)).then(|| desktop.pending_settings.track());
        let (browser, handoff) = oneshot::channel();
        let task = desktop.runtime.spawn(async move {
            let _durable_work = durable_work;
            let effect = execute(directory.clone(), command, browser).await;
            JobResult {
                settings: DesktopSettingsStore::new(directory)
                    .read_existing()
                    .map_err(|_| Failure::Settings),
                effect,
            }
        });
        let abort = abortable.then(|| task.abort_handle());
        let observer = cx.spawn(async move |this, cx| {
            if let Ok(BrowserHandoff { url, accepted }) = handoff.await {
                let active = this
                    .update(cx, |this, cx| {
                        if this.display_ui_hidden() {
                            return false;
                        }
                        let Some(job) = this
                            .chatgpt_settings
                            .as_mut()
                            .and_then(|settings| settings.job.as_mut())
                            .filter(|job| job.id == id)
                        else {
                            return false;
                        };
                        job.mode = Operation::Browser;
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if active {
                    // Execute immediately outside the GPUI borrow: Shell can
                    // dispatch native messages, and GPUI's deferred open_url
                    // would log the full authorization URL on failure.
                    let _ = accepted.send(launch_browser(&url));
                }
            }
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.display_ui_hidden() {
                    this.discard_chatgpt_settings(cx);
                    return;
                }
                let Some(settings) = this
                    .chatgpt_settings
                    .as_mut()
                    .filter(|settings| settings.job.as_ref().is_some_and(|job| job.id == id))
                else {
                    return;
                };
                if let Some(mut finished) = settings.job.take() {
                    // This completion runs inside the observer itself.
                    if let Some(observer) = finished.observer.take() {
                        observer.detach();
                    }
                    finished.abort = None;
                }
                match result {
                    Ok(JobResult {
                        settings: saved,
                        effect,
                    }) => match saved {
                        Ok(saved) => {
                            settings.update_selection(&saved);
                            if let Some(desktop) = this.desktop.as_mut() {
                                desktop.settings = saved;
                            }
                            match effect {
                                Ok(effect) => settings.apply(effect),
                                Err(error) => settings.error = Some(error),
                            }
                        }
                        Err(error) => settings.error = Some(error),
                    },
                    Err(_) => settings.error = Some(Failure::Unexpected),
                }
                cx.notify();
            });
        });
        settings.job = Some(Job {
            id,
            mode: Operation::Working,
            abort,
            observer: Some(observer),
        });
        cx.notify();
    }
}

async fn execute(
    directory: PathBuf,
    command: Command,
    browser: oneshot::Sender<BrowserHandoff>,
) -> Result<Effect, Failure> {
    if matches!(command, Command::Inspect) {
        return Ok(Effect::Inspected);
    }
    let store = DesktopSettingsStore::new(&directory);
    let vault_directory = directory.clone();
    let mut plan = DesktopChatGptPlan::new(
        store,
        Arc::new(move |account| {
            Ok(Box::new(WindowsChatGptPlanVault::open(
                &vault_directory,
                account,
            )?))
        }),
    )?;
    Ok(match command {
        Command::Inspect => Effect::Inspected,
        Command::SignIn(choice) => {
            let attempt = match choice {
                SignIn::New => plan.begin(DesktopChatGptSignInChoice::NewAccount).await?,
                SignIn::Existing(id) => {
                    plan.begin(DesktopChatGptSignInChoice::ExistingAccount(id))
                        .await?
                }
                SignIn::Resume(shown) => shown.resume(&mut plan).await?,
            };
            let (accepted, wait) = oneshot::channel();
            browser
                .send(BrowserHandoff {
                    url: attempt.authorization_url().clone(),
                    accepted,
                })
                .map_err(|_| Failure::BrowserCancelled)?;
            wait.await.map_err(|_| Failure::BrowserCancelled)??;
            let registered = plan.complete(attempt).await?;
            Effect::SignedIn(plan.account_profile(registered.account_id)?)
        }
        Command::Profile(account) => Effect::Profile(plan.account_profile(account)?),
        Command::Approve(account) => {
            plan.approve_plan_use(account)?;
            Effect::Approved(plan.account_profile(account)?)
        }
        Command::Withdraw(account) => {
            plan.withdraw_plan_use(account)?;
            Effect::Withdrawn
        }
        Command::Catalog(account) => {
            let models = plan.catalog(account).await?;
            Effect::Models(plan.account_profile(account)?, models)
        }
        Command::Select(account, slug) => {
            let retired = plan
                .verify_and_select_model_with_retirement(account, &slug)
                .await?;
            let cleanup_failed = retire_displaced_credentials(
                &DesktopSettingsStore::new(&directory),
                retired.retired_api,
                retired.retired_custom,
            )
            .is_err();
            Effect::Selected { cleanup_failed }
        }
        Command::Disconnect(account) => Effect::Disconnected(plan.disconnect(account).await?),
        Command::DiscardPending(displayed) => {
            displayed.discard(&mut plan)?;
            Effect::PendingDiscarded
        }
    })
}

fn launch_browser(url: &reqwest::Url) -> Result<(), Failure> {
    if url.scheme() != "https" {
        return Err(Failure::BrowserLaunch);
    }
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &HSTRING::from(url.as_str()),
            None,
            None,
            SW_SHOWDEFAULT,
        )
    };
    if result.0 as isize > 32 {
        Ok(())
    } else {
        Err(Failure::BrowserLaunch)
    }
}
