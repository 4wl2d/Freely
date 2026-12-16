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
    // Keep the exact target available for Disconnect if a vault cannot resume.
    focused_account: Option<Uuid>,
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
    Saving,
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
    NoModels,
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
    ClientRejected,
    SignOutPending,
    InvalidIdentity,
    AccessDenied,
    ModelUnavailable,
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
            Error::Stored(State::SignOutPending) => Self::SignOutPending,
            Error::Vault(_) | Error::Stored(_) => Self::Credentials,
            Error::PendingExists => Self::PendingExists,
            Error::PendingMissing => Self::PendingMissing,
            Error::SelectionChanged => Self::Changed,
            Error::VerificationFailed | Error::Response(_) => Self::Verification,
            Error::Authentication(auth) => match auth {
                Auth::PlanApprovalRequired => Self::ApprovalRequired,
                Auth::PlanPermissionMissing => Self::PermissionMissing,
                Auth::SessionExpired | Auth::InvalidGrant => Self::SignInRequired,
                Auth::InvalidIdentity => Self::InvalidIdentity,
                Auth::ClientRejected => Self::ClientRejected,
                Auth::Denied => Self::BrowserCancelled,
                Auth::TimedOut => Self::TimedOut,
                Auth::Connection => Self::Connection,
                _ => Self::Unexpected,
            },
            Error::Provider(Plan::RateLimited { .. }) => Self::RateLimited,
            Error::Provider(Plan::Network | Plan::Unavailable { .. } | Plan::TimedOut) => {
                Self::Connection
            }
            Error::Provider(Plan::Unauthorized { .. }) => Self::AccessDenied,
            Error::Provider(Plan::ModelUnavailable) => Self::ModelUnavailable,
            Error::Provider(_) => Self::Unexpected,
        }
    }
}

impl ChatGptSettings {
    fn saving(&self) -> bool {
        self.job
            .as_ref()
            .is_some_and(|job| matches!(job.mode, Operation::Saving))
    }

    /// Only a matching verification receipt can restore a rejected route.
    /// Inspect and quota failures leave the previous decision alone.
    fn selection_result(
        &self,
        checked_model: Option<&str>,
        effect: &Result<Effect, Failure>,
    ) -> Option<bool> {
        let saved = self.selected.as_ref()?;
        match effect {
            Ok(Effect::Profile(account) | Effect::SignedIn(account))
                if account.account_id == saved.account_id
                    && !(account.plan_use_approved && account.plan_permission_granted) =>
            {
                Some(false)
            }
            Ok(Effect::Models(account, models))
                if account.account_id == saved.account_id
                    && !models.iter().any(|model| model.slug == saved.model_slug) =>
            {
                Some(false)
            }
            _ if self.focused_account != Some(saved.account_id) => None,
            Ok(Effect::Selected { .. }) if checked_model == Some(saved.model_slug.as_str()) => {
                Some(true)
            }
            Err(
                Failure::SignInRequired
                | Failure::ClientRejected
                | Failure::SignOutPending
                | Failure::PermissionMissing
                | Failure::ApprovalRequired
                | Failure::InvalidIdentity,
            ) => Some(false),
            Err(Failure::AccessDenied | Failure::ModelUnavailable)
                if checked_model.is_none_or(|model| model == saved.model_slug) =>
            {
                Some(false)
            }
            _ => None,
        }
    }

    fn approved(&self, id: Uuid) -> bool {
        self.account.as_ref().is_some_and(|account| {
            account.account_id == id && account.plan_permission_granted && account.plan_use_approved
        })
    }

    fn allows(&self, command: &Command) -> bool {
        match command {
            Command::Inspect => true,
            Command::SignIn(SignIn::New) => self.pending_registration.is_none(),
            Command::SignIn(SignIn::Resume(shown)) | Command::DiscardPending(shown) => {
                self.pending_registration.as_ref() == Some(shown)
            }
            Command::SignIn(SignIn::Existing(id)) | Command::Profile(id) => {
                self.accounts.contains(id)
            }
            Command::Approve(id) => self.account.as_ref().is_some_and(|account| {
                account.account_id == *id
                    && account.plan_permission_granted
                    && !account.plan_use_approved
            }),
            Command::Withdraw(id) | Command::Catalog(id) => self.approved(*id),
            Command::Select(id, slug) => {
                self.approved(*id) && self.models.iter().any(|model| &model.slug == slug)
            }
            Command::Disconnect(id) => {
                self.focused_account == Some(*id) && self.accounts.contains(id)
            }
        }
    }

    fn failed(&mut self, failure: Failure) {
        match failure {
            Failure::SignInRequired
            | Failure::ClientRejected
            | Failure::SignOutPending
            | Failure::InvalidIdentity
            | Failure::PermissionMissing
            | Failure::Credentials
            | Failure::Changed
            | Failure::Settings => {
                self.account = None;
                self.models.clear();
            }
            Failure::ApprovalRequired => {
                if let Some(account) = &mut self.account {
                    account.plan_use_approved = false;
                }
                self.models.clear();
            }
            Failure::AccessDenied | Failure::ModelUnavailable => self.models.clear(),
            _ => {}
        }
        self.error = Some(failure);
    }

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
            .focused_account
            .as_ref()
            .is_some_and(|id| !self.accounts.contains(id))
        {
            self.focused_account = None;
            self.account = None;
            self.models.clear();
        }
    }

    fn apply(&mut self, effect: Effect) {
        self.notice = match effect {
            Effect::Inspected => None,
            Effect::SignedIn(account) => {
                self.focused_account = Some(account.account_id);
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
                self.models.is_empty().then_some(Notice::NoModels)
            }
            Effect::Selected { cleanup_failed } => Some(Notice::Selected { cleanup_failed }),
            Effect::Disconnected(result) => {
                self.focused_account = None;
                self.account = None;
                self.models.clear();
                Some(match result {
                    ChatGptPlanSignOut::LocalOnly | ChatGptPlanSignOut::AlreadySignedOut => {
                        Notice::LocalSignOut
                    }
                    ChatGptPlanSignOut::Revoked => Notice::RemoteSignOut,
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
        if self
            .chatgpt_settings
            .as_ref()
            .is_some_and(ChatGptSettings::saving)
        {
            return;
        }
        let guided_selection = self.settings_window.is_none()
            && self
                .desktop
                .as_ref()
                .is_some_and(|desktop| desktop.onboarding.is_some())
            && self
                .chatgpt_settings
                .as_ref()
                .is_some_and(|settings| matches!(settings.notice, Some(Notice::Selected { .. })));
        self.discard_chatgpt_settings(cx);
        if !guided_selection && !self.display_ui_hidden() {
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
            .filter(|settings| settings.job.is_none() && settings.allows(&command))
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
            settings.focused_account = match &command {
                Command::Profile(id) | Command::SignIn(SignIn::Existing(id)) => Some(*id),
                _ => None,
            };
            settings.account = None;
            settings.models.clear();
        }
        let id = Uuid::new_v4();
        let mode = match command {
            Command::Select(_, _)
            | Command::Approve(_)
            | Command::Withdraw(_)
            | Command::Disconnect(_)
            | Command::DiscardPending(_) => Operation::Saving,
            _ => Operation::Working,
        };
        let checked_model = match &command {
            Command::Select(_, slug) => Some(slug.clone()),
            _ => None,
        };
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
                            let status =
                                settings.selection_result(checked_model.as_deref(), &effect);
                            if let Some(desktop) = this.desktop.as_mut() {
                                desktop.settings = saved;
                                match status {
                                    Some(true) => desktop.confirm_answers(),
                                    Some(false) => desktop.reject_answers(),
                                    None => {}
                                }
                            }
                            match effect {
                                Ok(Effect::Selected { .. }) if status != Some(true) => {
                                    settings.failed(Failure::Changed)
                                }
                                Ok(effect) => settings.apply(effect),
                                Err(error) => settings.failed(error),
                            }
                        }
                        Err(error) => settings.failed(error),
                    },
                    Err(_) => settings.failed(Failure::Unexpected),
                }
                cx.notify();
            });
        });
        settings.job = Some(Job {
            id,
            mode,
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
        Command::Profile(account) => {
            plan.check_account_grant(account).await?;
            Effect::Profile(plan.account_profile(account)?)
        }
        Command::Approve(account) => {
            plan.check_account_grant(account).await?;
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
    if !freely_desktop::chatgpt_plan::is_chatgpt_authorization_url(url) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_catalog_approval_rejection_and_recovery_are_scoped() {
        let id = Uuid::new_v4();
        let other = Uuid::new_v4();
        let mut settings = ChatGptSettings {
            accounts: vec![id, other],
            focused_account: Some(id),
            account: Some(DesktopChatGptAccount {
                account_id: id,
                display_name: None,
                email: None,
                plan_permission_granted: true,
                plan_use_approved: false,
            }),
            selected: Some(ChatGptPlanAnswerSettings {
                account_id: id,
                model_slug: "model".into(),
            }),
            ..Default::default()
        };
        assert!(!settings.allows(&Command::Catalog(id)));
        assert!(settings.allows(&Command::Approve(id)));
        settings.account.as_mut().unwrap().plan_use_approved = true;
        settings.models.push(ChatGptModel {
            slug: "model".into(),
            display_name: "Model".into(),
        });
        let verify = Command::Select(id, "model".into());
        assert!(settings.allows(&verify));
        assert!(!settings.allows(&Command::Select(other, "model".into())));
        assert!(!settings.allows(&Command::Select(id, "old".into())));
        assert_eq!(
            settings.selection_result(Some("old"), &Err(Failure::ModelUnavailable)),
            None
        );
        assert_eq!(
            settings.selection_result(Some("model"), &Err(Failure::SignInRequired)),
            Some(false)
        );
        settings.failed(Failure::SignInRequired);
        assert!(!settings.allows(&verify));
        assert!(settings.allows(&Command::SignIn(SignIn::Existing(id))));
        assert!(settings.allows(&Command::Disconnect(id)));
        assert!(!settings.allows(&Command::Disconnect(other)));
    }
}
