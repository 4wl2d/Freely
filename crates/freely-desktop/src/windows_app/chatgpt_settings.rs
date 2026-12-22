//! ChatGPT settings lifetime and active command. Only browser waiting can
//! be cancelled. Durable account operations continue after the window closes.
mod view;

pub(super) use view::render_marked;
#[cfg(test)]
pub(super) use view::{disconnect_name, retry_name, verify_name};

use super::answer_setup::finder::Finder;
use super::answer_setup::unused_key::UnusedKey;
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
    /// The account whose details the latest command loaded. Only a failed
    /// load offers Try again, which repeats it; another failed command,
    /// such as Disconnect or a model's test, is not what it would repeat.
    loading: Option<Uuid>,
    account: Option<DesktopChatGptAccount>,
    models: Vec<ChatGptModel>,
    finder: Finder,
    /// The chosen model of the catalog.
    model: Option<String>,
    job: Option<Job>,
    notice: Option<Notice>,
    /// The key that stayed although nothing uses it, for the notice about it.
    unused_key: Option<UnusedKey>,
    error: Option<Failure>,
    /// Names shown for accounts seen in this editor. Registrations carry no
    /// name, so other accounts fall back to their position.
    names: std::collections::HashMap<Uuid, String>,
    /// The account whose Disconnect waits for confirmation.
    confirm_disconnect: Option<Uuid>,
    /// The person went from the saved connection to the list of accounts.
    choosing_account: bool,
    /// The person asked for the account itself, so its models come next.
    /// Without this the saved connection is only read again.
    wants_models: bool,
    /// The saved connection was removed, and ChatGPT confirmed it.
    left: bool,
    /// Opened from the list of ways to connect, so Back returns to it. Any
    /// other page that leads here is still under this one.
    from_ways: bool,
}

/// The page on screen. Each asks one thing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    /// What the plan does, before the first sign-in.
    Start,
    /// The browser has the next step.
    Browser,
    Accounts,
    /// Windows has the saved sign-in, and Freely cannot open it.
    Locked,
    SignInAgain,
    Approve,
    Models,
    /// The saved connection.
    Connection,
    Disconnect,
}

/// An unfinished sign-in as the editor showed it.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct ShownRegistration(PresentedRegistration);

impl std::fmt::Debug for ShownRegistration {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The registration carries no text worth logging.
        formatter.write_str("ShownRegistration")
    }
}

/// A control of the editor. The pointer and UI Automation press the same
/// step, which names the account, model, sign-in or page it was drawn for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Back,
    CancelSignIn,
    /// Read the saved settings again after they changed elsewhere.
    Refresh,
    /// Another account than the saved one.
    Accounts,
    SignIn,
    ResumeSignIn(ShownRegistration),
    DiscardSignIn(ShownRegistration),
    Account(Uuid),
    /// Load the details of the selected account again after they failed.
    RetryAccount(Uuid),
    SignInAgain(Uuid),
    AskDisconnect(Uuid),
    ConfirmDisconnect(Uuid),
    KeepSignedIn(Uuid),
    AllowPlan(Uuid),
    LoadModels(Uuid),
    /// Choose a model. Nothing is sent before it is put to use.
    Model(Uuid, String),
    VerifyModel(Uuid, String),
    PreviousModels(usize),
    NextModels(usize),
    /// Delete the key that no connection uses any more.
    RemoveUnusedKey,
}

struct Job {
    id: Uuid,
    doing: Operation,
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

/// What runs. A page says it in these words, and Back waits for whatever
/// saves something.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Inspect,
    SignIn {
        /// The browser shows the page to sign in.
        browser: bool,
    },
    Profile,
    Approve,
    Catalog,
    Verify,
    Disconnect,
    Discard,
}

impl Operation {
    fn of(command: &Command) -> Self {
        match command {
            Command::Inspect => Self::Inspect,
            Command::SignIn(_) => Self::SignIn { browser: false },
            Command::Profile(_) => Self::Profile,
            Command::Approve(_) => Self::Approve,
            Command::Catalog(_) => Self::Catalog,
            Command::Select(..) => Self::Verify,
            Command::Disconnect(_) => Self::Disconnect,
            Command::DiscardPending(_) => Self::Discard,
        }
    }

    fn saves(self) -> bool {
        matches!(
            self,
            Self::Approve | Self::Verify | Self::Disconnect | Self::Discard
        )
    }
}

enum SignIn {
    New,
    Existing(Uuid),
    Resume(PresentedRegistration),
}

/// What a pressed step does after the editor checked it.
enum Press {
    /// Undo one step, or leave at the first one.
    Back,
    Cancel,
    /// Run the command; `run_chatgpt_command` checks it once more.
    Run(Command),
    RemoveUnusedKey,
    /// Only the editor's own state changed.
    Redraw,
    /// The step was drawn for an account, question or page no longer shown.
    Ignore,
}

enum Command {
    Inspect,
    SignIn(SignIn),
    Profile(Uuid),
    Approve(Uuid),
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
    Models(DesktopChatGptAccount, Vec<ChatGptModel>),
    Selected(Option<UnusedKey>),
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

impl Failure {
    /// A failure that sending the same request again may clear: the
    /// settings file, the protected account (held by a meeting), a change in
    /// another window, ChatGPT's access check, or the connection. Sign-in
    /// failures need a new sign-in instead.
    fn clears_on_retry(self) -> bool {
        matches!(
            self,
            Self::Settings
                | Self::Credentials
                | Self::Changed
                | Self::AccessDenied
                | Self::TimedOut
                | Self::RateLimited
                | Self::Connection
                | Self::Unexpected
        )
    }
}

impl ChatGptSettings {
    fn doing(&self) -> Option<Operation> {
        self.job.as_ref().map(|job| job.doing)
    }

    fn saving(&self) -> bool {
        self.doing().is_some_and(Operation::saves)
    }

    /// The page on screen: a question first, then what the account the page
    /// is about still needs.
    fn shown(&self) -> Page {
        let doing = self.doing();
        match doing {
            Some(Operation::SignIn { .. }) => return Page::Browser,
            Some(Operation::Disconnect) => return Page::Disconnect,
            _ if self.confirm_disconnect.is_some() => return Page::Disconnect,
            _ => {}
        }
        let Some(id) = self.focused_account else {
            return if !self.accounts.is_empty() {
                Page::Accounts
            } else if self.selected.is_some() && (doing.is_some() || self.error.is_some()) {
                // Its accounts are still being read, or could not be.
                Page::Connection
            } else {
                Page::Start
            };
        };
        match &self.account {
            None if matches!(self.error, Some(Failure::Credentials)) => Page::Locked,
            Some(account) if !account.plan_permission_granted => Page::SignInAgain,
            Some(account) if !account.plan_use_approved => Page::Approve,
            Some(_) if self.has_catalog() => Page::Models,
            _ if self.in_use(id) => Page::Connection,
            Some(_) => Page::Models,
            None if doing.is_some() || self.retry_account().is_some() => Page::Accounts,
            None => Page::SignInAgain,
        }
    }

    /// Whether the account's list of models came back, empty or not.
    fn has_catalog(&self) -> bool {
        !self.models.is_empty() || matches!(self.notice, Some(Notice::NoModels))
    }

    /// The account is fine, and one model is not: another one is the way on.
    fn model_lost(&self) -> bool {
        matches!(
            self.error,
            Some(Failure::ModelUnavailable | Failure::AccessDenied)
        )
    }

    /// Whether the saved answer model belongs to this account.
    fn in_use(&self, id: Uuid) -> bool {
        self.selected
            .as_ref()
            .is_some_and(|saved| saved.account_id == id)
    }

    /// The saved connection opens with its own account.
    fn focus_saved(&mut self) {
        if self.focused_account.is_none() && !self.choosing_account {
            self.focused_account = self
                .selected
                .as_ref()
                .map(|saved| saved.account_id)
                .filter(|id| self.accounts.contains(id));
        }
    }

    fn clear_catalog(&mut self) {
        self.models.clear();
        self.model = None;
        self.finder.open_at(None);
    }

    /// Both names of each model, so either of them finds it.
    fn names(&self) -> Vec<String> {
        self.models
            .iter()
            .map(|model| format!("{} {}", model.display_name, model.slug))
            .collect()
    }

    /// The model is in the list on screen, on the page that shows.
    fn in_sight(&self, slug: &str) -> bool {
        let shown = self.finder.shelf.shown(&self.names());
        shown
            .rows
            .iter()
            .any(|index| self.models[*index].slug == slug)
    }

    /// Narrows the list down to what was typed. A model that is no longer in
    /// sight is no longer chosen.
    fn find_model(&mut self, typed: &str) {
        if self.job.is_some() || self.models.is_empty() {
            return;
        }
        self.finder.shelf.find(typed);
        self.model = self.model.take().filter(|slug| self.in_sight(slug));
        self.error = None;
    }

    /// Turns from the page a control was drawn on.
    fn turn(&mut self, from: usize, to: Option<usize>) -> Press {
        let names = self.names();
        let shelf = &mut self.finder.shelf;
        if self.job.is_some()
            || shelf.shown(&names).page != from
            || !to.is_some_and(|to| shelf.turn(to, &names))
        {
            return Press::Ignore;
        }
        self.model = None;
        Press::Redraw
    }

    /// Opens a catalog at the saved model. Without one ChatGPT's own first
    /// suggestion is chosen.
    fn show_models(&mut self, id: Uuid, models: Vec<ChatGptModel>) {
        self.clear_catalog();
        let saved = self
            .selected
            .as_ref()
            .filter(|saved| saved.account_id == id);
        let index = match saved {
            Some(saved) => models
                .iter()
                .position(|model| model.slug == saved.model_slug),
            None => (!models.is_empty()).then_some(0),
        };
        self.finder.open_at(index);
        self.model = index.map(|index| models[index].slug.clone());
        // The page over the list says why the saved model is not in it.
        if saved.is_some() && index.is_none() && !models.is_empty() {
            self.error = Some(Failure::ModelUnavailable);
        }
        self.models = models;
    }

    /// Undoes one step. False at the first one, where Back leaves. What is
    /// on its way can only be dropped with the editor.
    fn step_back(&mut self) -> bool {
        if self.job.is_some() {
            return false;
        }
        match self.shown() {
            Page::Start | Page::Browser | Page::Connection => return false,
            Page::Disconnect => {
                self.confirm_disconnect = None;
                return true;
            }
            Page::Accounts => {
                self.choosing_account = false;
                self.focused_account = None;
                self.focus_saved();
                if self.focused_account.is_none() {
                    return false;
                }
            }
            Page::Locked | Page::SignInAgain | Page::Approve | Page::Models => {
                if !self.focused_account.is_some_and(|id| self.in_use(id)) {
                    self.focused_account = None;
                }
            }
        }
        // The saved connection keeps the name of its account.
        let known = self.focused_account.is_some_and(|id| self.approved(id));
        if !known {
            self.account = None;
        }
        self.clear_catalog();
        self.notice = None;
        self.error = None;
        self.wants_models = false;
        true
    }

    /// The step that follows by itself, because it costs nothing: the
    /// saved connection is read again, and an approved plan shows its
    /// models.
    fn follows(&self) -> Option<Command> {
        if self.job.is_some() || self.error.is_some() || self.notice.is_some() {
            return None;
        }
        let id = self.focused_account?;
        if self.account.is_none() && self.in_use(id) && !self.has_catalog() {
            return Some(Command::Profile(id));
        }
        (self.approved(id) && !self.has_catalog() && (self.wants_models || !self.in_use(id)))
            .then_some(Command::Catalog(id))
    }

    /// Nothing is left to do or to read here.
    fn settled(&self) -> bool {
        matches!(
            self.notice,
            Some(Notice::Selected {
                cleanup_failed: false
            })
        ) || (matches!(self.notice, Some(Notice::RemoteSignOut)) && self.left)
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

    /// Back returns to the list of ways to connect it was opened from. A
    /// connection that is settled returns to the page behind that list.
    fn returns_to_ways(&self) -> bool {
        self.from_ways && !self.settled()
    }

    /// Checks a pressed step against what the editor shows now. Disconnect
    /// asks only for the account whose details are open, its answers act
    /// only on that question, and paging only on the page it was drawn for.
    fn press(&mut self, step: Step) -> Press {
        match step {
            Step::Back => Press::Back,
            Step::CancelSignIn => Press::Cancel,
            Step::Refresh => Press::Run(Command::Inspect),
            Step::Accounts => {
                if self.job.is_some() {
                    return Press::Ignore;
                }
                self.choosing_account = true;
                self.focused_account = None;
                self.account = None;
                self.clear_catalog();
                self.notice = None;
                self.error = None;
                Press::Redraw
            }
            Step::Model(id, slug) => {
                if self.job.is_some() || !self.approved(id) || !self.in_sight(&slug) {
                    return Press::Ignore;
                }
                self.model = Some(slug);
                self.error = None;
                Press::Redraw
            }
            Step::AskDisconnect(id) => {
                if self.job.is_some() || self.focused_account != Some(id) {
                    return Press::Ignore;
                }
                self.confirm_disconnect = Some(id);
                Press::Redraw
            }
            Step::KeepSignedIn(id) => {
                if self.confirm_disconnect != Some(id) {
                    return Press::Ignore;
                }
                self.confirm_disconnect = None;
                Press::Redraw
            }
            Step::ConfirmDisconnect(id) => {
                if self.confirm_disconnect != Some(id) {
                    return Press::Ignore;
                }
                self.confirm_disconnect = None;
                Press::Run(Command::Disconnect(id))
            }
            Step::PreviousModels(page) => self.turn(page, page.checked_sub(1)),
            Step::NextModels(page) => self.turn(page, page.checked_add(1)),
            Step::RemoveUnusedKey if self.job.is_none() => Press::RemoveUnusedKey,
            Step::RemoveUnusedKey => Press::Ignore,
            Step::SignIn => self.runs(Command::SignIn(SignIn::New)),
            Step::ResumeSignIn(ShownRegistration(shown)) => {
                self.runs(Command::SignIn(SignIn::Resume(shown)))
            }
            Step::DiscardSignIn(ShownRegistration(shown)) => {
                Press::Run(Command::DiscardPending(shown))
            }
            Step::Account(id) => self.runs(Command::Profile(id)),
            Step::RetryAccount(id) => {
                if self.retry_account() != Some(id) {
                    return Press::Ignore;
                }
                Press::Run(Command::Profile(id))
            }
            Step::SignInAgain(id) => self.runs(Command::SignIn(SignIn::Existing(id))),
            Step::AllowPlan(id) => self.runs(Command::Approve(id)),
            Step::LoadModels(id) => self.runs(Command::Catalog(id)),
            Step::VerifyModel(id, slug) => {
                // Only the model that shows as chosen is tested.
                if self.model.as_ref() != Some(&slug) || !self.in_sight(&slug) {
                    return Press::Ignore;
                }
                Press::Run(Command::Select(id, slug))
            }
        }
    }

    /// A step on the way to a model, so an approved plan shows its models.
    fn runs(&mut self, command: Command) -> Press {
        self.wants_models |= self.job.is_none() && self.allows(&command);
        Press::Run(command)
    }

    /// The selected account whose details failed to load, when loading them
    /// again can help: nothing runs and the failure does not ask for a new
    /// sign-in, which Sign in again next to the account offers.
    fn retry_account(&self) -> Option<Uuid> {
        let id = self.loading?;
        (self.job.is_none()
            && self.account.is_none()
            && self.focused_account == Some(id)
            && self.accounts.contains(&id)
            && self.error.is_some_and(Failure::clears_on_retry))
        .then_some(id)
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
            Command::Catalog(id) => self.approved(*id),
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
                self.clear_catalog();
            }
            Failure::ApprovalRequired => {
                if let Some(account) = &mut self.account {
                    account.plan_use_approved = false;
                }
                self.clear_catalog();
            }
            Failure::AccessDenied | Failure::ModelUnavailable => self.clear_catalog(),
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
            self.clear_catalog();
        }
    }

    fn apply(&mut self, effect: Effect) {
        self.notice = match effect {
            Effect::Inspected => {
                self.focus_saved();
                None
            }
            Effect::SignedIn(account) => {
                self.focused_account = Some(account.account_id);
                self.account = Some(account);
                self.clear_catalog();
                None
            }
            Effect::Profile(account) => {
                self.account = Some(account);
                self.clear_catalog();
                None
            }
            Effect::Approved(account) => {
                self.account = Some(account);
                None
            }
            Effect::Models(account, models) => {
                self.show_models(account.account_id, models);
                self.account = Some(account);
                self.models.is_empty().then_some(Notice::NoModels)
            }
            Effect::Selected(unused) => {
                self.clear_catalog();
                self.wants_models = false;
                self.choosing_account = false;
                self.unused_key = unused;
                Some(Notice::Selected {
                    cleanup_failed: self.unused_key.is_some(),
                })
            }
            Effect::Disconnected(result) => {
                if let Some(id) = self.focused_account.take() {
                    self.names.remove(&id);
                }
                self.account = None;
                self.clear_catalog();
                self.choosing_account = false;
                Some(match result {
                    ChatGptPlanSignOut::LocalOnly | ChatGptPlanSignOut::AlreadySignedOut => {
                        Notice::LocalSignOut
                    }
                    ChatGptPlanSignOut::Revoked => Notice::RemoteSignOut,
                })
            }
            Effect::PendingDiscarded => Some(Notice::PendingDiscarded),
        };
        self.confirm_disconnect = None;
        if let Some((id, name)) = self
            .account
            .as_ref()
            .and_then(|account| Some((account.account_id, view::account_name(account)?)))
        {
            self.names.insert(id, name);
        }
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
        let mut settings = ChatGptSettings {
            from_ways: self.answer_setup.take().is_some(),
            finder: Finder::new(cx, |this, field, cx| {
                if let Some(settings) = this.chatgpt_settings.as_mut() {
                    if let Some(typed) = settings.finder.typed(field, cx) {
                        settings.find_model(&typed);
                        cx.notify();
                    }
                }
            }),
            ..ChatGptSettings::default()
        };
        // The saved connection opens at once, before it is read again.
        if let Some(desktop) = &self.desktop {
            settings.update_selection(&desktop.settings);
            settings.focus_saved();
        }
        self.chatgpt_settings = Some(settings);
        self.run_chatgpt_command(Command::Inspect, cx);
    }

    pub(super) fn discard_chatgpt_settings(&mut self, cx: &mut Context<Self>) {
        if self.chatgpt_settings.take().is_some() {
            cx.notify();
        }
    }

    /// Back and Escape undo one step, and leave at the first one. Whatever
    /// saves something is seen to its end.
    pub(super) fn close_chatgpt_settings(&mut self, cx: &mut Context<Self>) {
        let hidden = self.display_ui_hidden();
        let Some(settings) = self.chatgpt_settings.as_mut() else {
            return;
        };
        if settings.saving() {
            return;
        }
        if !hidden {
            if settings.shown() == Page::Browser {
                return self.cancel_chatgpt_operation(cx);
            }
            if settings.step_back() {
                return cx.notify();
            }
        }
        self.leave_chatgpt_settings(cx);
    }

    fn leave_chatgpt_settings(&mut self, cx: &mut Context<Self>) {
        let ways = self
            .chatgpt_settings
            .as_ref()
            .is_some_and(ChatGptSettings::returns_to_ways);
        self.discard_chatgpt_settings(cx);
        if ways && !self.display_ui_hidden() {
            self.open_answers(cx);
        }
    }

    /// Press an editor control. Every step is checked against what the
    /// editor shows now, so a press drawn for another account, model,
    /// question or page does nothing.
    pub(super) fn chatgpt_step(&mut self, step: Step, cx: &mut Context<Self>) {
        let Some(settings) = self.chatgpt_settings.as_mut() else {
            return;
        };
        match settings.press(step) {
            Press::Back => self.close_chatgpt_settings(cx),
            Press::Cancel => self.cancel_chatgpt_operation(cx),
            Press::Run(command) => self.run_chatgpt_command(command, cx),
            Press::RemoveUnusedKey => {
                let desktop = self.desktop.as_ref().filter(|desktop| desktop.is_idle());
                if let Some((desktop, key)) = desktop.zip(settings.unused_key.as_mut()) {
                    key.remove(&desktop.settings_store);
                    cx.notify();
                }
            }
            Press::Redraw => cx.notify(),
            Press::Ignore => {}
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
        settings.loading = match &command {
            Command::Profile(id) => Some(*id),
            _ => None,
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
        if matches!(command, Command::Catalog(_)) {
            settings.finder.clear(cx);
        }
        if matches!(command, Command::Profile(_) | Command::SignIn(_)) {
            settings.focused_account = match &command {
                Command::Profile(id) | Command::SignIn(SignIn::Existing(id)) => Some(*id),
                _ => None,
            };
            settings.account = None;
            settings.clear_catalog();
        }
        let id = Uuid::new_v4();
        let doing = Operation::of(&command);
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
                        job.doing = Operation::SignIn { browser: true };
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
                            // Removing the connection in use ends the page.
                            let used = settings
                                .focused_account
                                .is_some_and(|account| settings.in_use(account));
                            settings.left = used && matches!(effect, Ok(Effect::Disconnected(_)));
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
                if settings.settled() {
                    return this.leave_chatgpt_settings(cx);
                }
                let next = settings.follows();
                cx.notify();
                if let Some(next) = next {
                    this.run_chatgpt_command(next, cx);
                }
            });
        });
        settings.job = Some(Job {
            id,
            doing,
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
        Command::Catalog(account) => {
            let models = plan.catalog(account).await?;
            Effect::Models(plan.account_profile(account)?, models)
        }
        Command::Select(account, slug) => {
            let retired = plan
                .verify_and_select_model_with_retirement(account, &slug)
                .await?;
            Effect::Selected(UnusedKey::after_answers(
                &DesktopSettingsStore::new(&directory),
                retired.retired_api,
                retired.retired_custom,
            ))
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

    fn signed_in(account_id: Uuid, approved: bool) -> DesktopChatGptAccount {
        DesktopChatGptAccount {
            account_id,
            display_name: None,
            email: None,
            plan_permission_granted: true,
            plan_use_approved: approved,
        }
    }

    fn catalog(slugs: &[&str]) -> Vec<ChatGptModel> {
        slugs
            .iter()
            .map(|slug| ChatGptModel {
                slug: (*slug).into(),
                display_name: (*slug).into(),
            })
            .collect()
    }

    fn job(doing: Operation) -> Option<Job> {
        Some(Job {
            id: Uuid::new_v4(),
            doing,
            abort: None,
            observer: None,
        })
    }

    #[test]
    fn a_settled_connection_leaves_the_list_of_ways_behind() {
        let selected = |cleanup_failed| Some(Notice::Selected { cleanup_failed });
        for (from_ways, notice, left, settled, returns) in [
            (true, None, false, false, true),
            (true, selected(false), false, true, false),
            // What could not be cleaned up is said before the page goes.
            (true, selected(true), false, false, true),
            // Another account's sign-in was removed: the page stays.
            (true, Some(Notice::RemoteSignOut), false, false, true),
            (true, Some(Notice::RemoteSignOut), true, true, false),
            (true, Some(Notice::LocalSignOut), true, false, true),
            // Preparation, Settings and the guide are still under a page
            // opened from them.
            (false, None, false, false, false),
        ] {
            let settings = ChatGptSettings {
                from_ways,
                notice,
                left,
                ..Default::default()
            };
            assert_eq!(settings.settled(), settled);
            assert_eq!(settings.returns_to_ways(), returns);
        }
    }

    #[test]
    fn each_page_asks_for_what_the_account_still_needs_and_back_undoes_it() {
        let (saved, new) = (Uuid::new_v4(), Uuid::new_v4());
        let mut settings = ChatGptSettings::default();
        assert_eq!(settings.shown(), Page::Start);
        assert!(!settings.step_back());

        settings.accounts = vec![saved, new];
        assert_eq!(settings.shown(), Page::Accounts);
        settings.focused_account = Some(new);
        settings.account = Some(DesktopChatGptAccount {
            plan_permission_granted: false,
            ..signed_in(new, false)
        });
        assert_eq!(settings.shown(), Page::SignInAgain);
        settings.account = Some(signed_in(new, false));
        assert_eq!(settings.shown(), Page::Approve);
        assert!(settings.follows().is_none());

        // An approved plan has one next step, and it costs nothing.
        settings.apply(Effect::Approved(signed_in(new, true)));
        assert_eq!(settings.shown(), Page::Models);
        assert!(matches!(settings.follows(), Some(Command::Catalog(id)) if id == new));
        settings.apply(Effect::Models(signed_in(new, true), Vec::new()));
        assert_eq!(settings.shown(), Page::Models);
        assert!(settings.follows().is_none());
        settings.apply(Effect::Models(
            signed_in(new, true),
            catalog(&["first", "second"]),
        ));
        assert!(settings.follows().is_none());
        assert_eq!(settings.model.as_deref(), Some("first"));
        assert!(matches!(
            settings.press(Step::Model(new, "gone".into())),
            Press::Ignore
        ));
        assert!(matches!(
            settings.press(Step::Model(new, "second".into())),
            Press::Redraw
        ));
        assert_eq!(settings.model.as_deref(), Some("second"));
        assert!(settings.step_back());
        assert_eq!(settings.shown(), Page::Accounts);
        assert!(!settings.step_back());

        // The saved connection opens with its own account and is read
        // again, but shows its models only when asked to.
        settings.selected = Some(ChatGptPlanAnswerSettings {
            account_id: saved,
            model_slug: "second".into(),
        });
        settings.apply(Effect::Inspected);
        assert_eq!(settings.shown(), Page::Connection);
        assert!(matches!(settings.follows(), Some(Command::Profile(id)) if id == saved));
        settings.apply(Effect::Profile(signed_in(saved, true)));
        assert_eq!(settings.shown(), Page::Connection);
        assert!(settings.follows().is_none());
        assert!(!settings.step_back());

        // Another account is one step away, and Back returns.
        assert!(matches!(settings.press(Step::Accounts), Press::Redraw));
        assert_eq!(settings.shown(), Page::Accounts);
        settings.apply(Effect::Inspected);
        assert_eq!(settings.shown(), Page::Accounts);
        assert!(settings.step_back());
        assert_eq!(settings.shown(), Page::Connection);
        assert!(settings.account.is_none());

        assert!(matches!(
            settings.press(Step::Account(saved)),
            Press::Run(_)
        ));
        settings.apply(Effect::Profile(signed_in(saved, true)));
        assert!(matches!(settings.follows(), Some(Command::Catalog(id)) if id == saved));
        settings.apply(Effect::Models(
            signed_in(saved, true),
            catalog(&["first", "second"]),
        ));
        assert_eq!(settings.shown(), Page::Models);
        assert_eq!(settings.model.as_deref(), Some("second"));
        // Back keeps the name of the account in use.
        assert!(settings.step_back());
        assert_eq!(settings.shown(), Page::Connection);
        assert!(settings.approved(saved) && settings.follows().is_none());

        // A saved model that is gone leaves the choice open and says so.
        settings.apply(Effect::Models(signed_in(saved, true), catalog(&["first"])));
        assert_eq!(settings.model, None);
        assert!(settings.model_lost());

        // The question comes first, and Back withdraws it.
        settings.press(Step::AskDisconnect(saved));
        assert_eq!(settings.shown(), Page::Disconnect);
        assert!(settings.step_back());
        assert_eq!(settings.shown(), Page::Models);

        // Signing in belongs to the browser, and a sign-in that does not
        // open keeps the account it is about.
        settings.job = job(Operation::SignIn { browser: false });
        assert_eq!(settings.shown(), Page::Browser);
        assert!(!settings.saving());
        settings.job = job(Operation::Verify);
        assert!(settings.saving());
        settings.job = None;
        settings.failed(Failure::Credentials);
        assert_eq!(settings.shown(), Page::Locked);
    }

    #[test]
    fn a_failed_account_load_offers_try_again_for_that_account_only_while_idle() {
        let id = Uuid::new_v4();
        let other = Uuid::new_v4();
        // Choosing the account cleared its details, as run_chatgpt_command
        // does, and nothing failed yet: the editor is loading or the user
        // cancelled a sign-in, so there is nothing to try again.
        let mut settings = ChatGptSettings {
            accounts: vec![id, other],
            focused_account: Some(id),
            loading: Some(id),
            ..Default::default()
        };
        assert_eq!(settings.retry_account(), None);
        assert!(matches!(
            settings.press(Step::RetryAccount(id)),
            Press::Ignore
        ));

        // A failure that loading again can clear offers Try again on the
        // selected account; one that needs a new sign-in leaves Sign in
        // again as the way on.
        for failure in [
            Failure::Settings,
            Failure::Credentials,
            Failure::Changed,
            Failure::AccessDenied,
            Failure::TimedOut,
            Failure::RateLimited,
            Failure::Connection,
            Failure::Unexpected,
        ] {
            settings.failed(failure);
            assert_eq!(settings.retry_account(), Some(id));
        }
        for failure in [
            Failure::SignInRequired,
            Failure::ClientRejected,
            Failure::SignOutPending,
            Failure::InvalidIdentity,
            Failure::PermissionMissing,
            Failure::PendingExists,
            Failure::PendingMissing,
            Failure::BrowserCancelled,
            Failure::BrowserLaunch,
        ] {
            settings.failed(failure);
            assert_eq!(settings.retry_account(), None);
        }

        settings.failed(Failure::Connection);
        assert!(matches!(
            settings.press(Step::RetryAccount(other)),
            Press::Ignore
        ));
        assert!(matches!(
            settings.press(Step::RetryAccount(id)),
            Press::Run(Command::Profile(account)) if account == id
        ));

        // Not while something runs.
        settings.job = job(Operation::Profile);
        assert_eq!(settings.retry_account(), None);
        assert!(matches!(
            settings.press(Step::RetryAccount(id)),
            Press::Ignore
        ));
        settings.job = None;

        // Once the details are open, a Try again drawn before is stale.
        settings.apply(Effect::Profile(signed_in(id, true)));
        assert_eq!(settings.retry_account(), None);
        assert!(matches!(
            settings.press(Step::RetryAccount(id)),
            Press::Ignore
        ));

        // Another command that failed and dropped the details, such as
        // Disconnect or the test of a model, is not what Try again would
        // repeat: the account's row loads them again instead.
        settings.account = None;
        settings.error = Some(Failure::Credentials);
        settings.loading = None;
        assert_eq!(settings.retry_account(), None);
        settings.loading = Some(other);
        assert_eq!(settings.retry_account(), None);
        assert!(matches!(
            settings.press(Step::RetryAccount(other)),
            Press::Ignore
        ));
        settings.loading = Some(id);
        assert_eq!(settings.retry_account(), Some(id));

        // An account removed in another window is never retried.
        settings.accounts = vec![other];
        settings.error = Some(Failure::Connection);
        assert_eq!(settings.retry_account(), None);
    }

    #[test]
    fn steps_act_only_on_the_account_question_and_page_they_were_drawn_for() {
        let id = Uuid::new_v4();
        let other = Uuid::new_v4();
        let page = |settings: &ChatGptSettings| settings.finder.shelf.shown(&settings.names()).page;
        let mut settings = ChatGptSettings {
            accounts: vec![id, other],
            focused_account: Some(id),
            models: (0..13)
                .map(|index| ChatGptModel {
                    slug: format!("model-{index}"),
                    display_name: format!("Model {index}"),
                })
                .collect(),
            ..Default::default()
        };
        assert!(matches!(settings.press(Step::Back), Press::Back));
        assert!(matches!(settings.press(Step::CancelSignIn), Press::Cancel));

        // Disconnect asks only for the account whose details are open, and
        // only its own question can be answered.
        assert!(matches!(
            settings.press(Step::AskDisconnect(other)),
            Press::Ignore
        ));
        assert_eq!(settings.confirm_disconnect, None);
        assert!(matches!(
            settings.press(Step::ConfirmDisconnect(id)),
            Press::Ignore
        ));
        assert!(matches!(
            settings.press(Step::AskDisconnect(id)),
            Press::Redraw
        ));
        assert_eq!(settings.confirm_disconnect, Some(id));
        for stale in [Step::KeepSignedIn(other), Step::ConfirmDisconnect(other)] {
            assert!(matches!(settings.press(stale), Press::Ignore));
            assert_eq!(settings.confirm_disconnect, Some(id));
        }
        assert!(matches!(
            settings.press(Step::KeepSignedIn(id)),
            Press::Redraw
        ));
        assert_eq!(settings.confirm_disconnect, None);
        settings.press(Step::AskDisconnect(id));
        assert!(matches!(
            settings.press(Step::ConfirmDisconnect(id)),
            Press::Run(Command::Disconnect(confirmed)) if confirmed == id
        ));
        assert_eq!(settings.confirm_disconnect, None);
        // A second press of the same answer finds no question.
        assert!(matches!(
            settings.press(Step::ConfirmDisconnect(id)),
            Press::Ignore
        ));

        // Paging moves only from the page the control was drawn on.
        assert!(matches!(
            settings.press(Step::PreviousModels(0)),
            Press::Ignore
        ));
        assert!(matches!(settings.press(Step::NextModels(1)), Press::Ignore));
        assert!(matches!(settings.press(Step::NextModels(0)), Press::Redraw));
        assert_eq!(page(&settings), 1);
        // The last page has no next page, and a repeated press is stale.
        for stale in [Step::NextModels(1), Step::NextModels(0)] {
            assert!(matches!(settings.press(stale), Press::Ignore));
            assert_eq!(page(&settings), 1);
        }
        // Only a model on the page that shows can be chosen or tested.
        settings.account = Some(signed_in(id, true));
        let model = |index| format!("model-{index}");
        let chosen = |step: Press| matches!(step, Press::Redraw);
        assert!(!chosen(settings.press(Step::Model(id, model(3)))));
        assert!(chosen(settings.press(Step::Model(id, model(12)))));
        assert!(matches!(
            settings.press(Step::PreviousModels(1)),
            Press::Redraw
        ));
        assert_eq!(page(&settings), 0);
        assert!(settings.model.is_none());

        // Commands carry the account and model they were drawn for.
        assert!(matches!(
            settings.press(Step::VerifyModel(id, model(3))),
            Press::Ignore
        ));
        assert!(chosen(settings.press(Step::Model(id, model(3)))));
        assert!(matches!(
            settings.press(Step::VerifyModel(id, model(3))),
            Press::Run(Command::Select(account, slug)) if account == id && slug == model(3)
        ));

        // Typing keeps the choice only while it is in sight.
        settings.find_model("model 3");
        assert_eq!(settings.model, Some(model(3)));
        settings.find_model("model 12");
        assert_eq!(settings.model, None);
        assert_eq!(settings.finder.shelf.shown(&settings.names()).rows, [12]);

        // No question opens while an operation runs.
        settings.job = job(Operation::Profile);
        assert!(matches!(
            settings.press(Step::AskDisconnect(id)),
            Press::Ignore
        ));
        assert_eq!(settings.confirm_disconnect, None);
    }
}
