//! ChatGPT plan settings. Each asynchronous operation keeps its request ID
//! and account identity until a matching host response completes it.
mod controls;
#[cfg(test)]
mod tests;

use super::api_answers::editor::{self, Shelf};
use crate::native::provider_fields::ModelSearch;
pub(crate) use controls::render;
use freely_mac_host::protocol::{
    ChatGptSettingsCommand as Command, ChatGptSettingsEvent as Event,
    ChatGptSettingsFailure as WireFailure, ChatGptSettingsModel, ChatGptSettingsSelection,
    MeetingLanguage, PanelEvent,
};
use freely_storage::ChatGptPlanAnswerSettings;
use gpui::ScrollHandle;
use reqwest::Url;
use std::collections::HashMap;

#[derive(Clone, PartialEq)]
pub enum Action {
    Open,
    /// Undoes one step, and closes at the first one.
    Back,
    Refresh,
    /// The list of accounts, from the one in use.
    Accounts,
    NewAccount,
    ManageUsage,
    ResumePending(u64),
    CancelSignIn(u64),
    RemovePendingRegistration(u64),
    Profile(String),
    ForAccount(String, AccountAction),
}

#[derive(Clone, PartialEq)]
pub(crate) enum AccountAction {
    RequestKeychainAccess,
    Reauthorize,
    Approve,
    Catalog,
    Model(String),
    Verify(String),
    Disconnect,
    ConfirmDisconnect,
    CancelDisconnect,
    Page(usize),
}

pub(crate) enum Received {
    Ignored,
    Updated,
    OpenBrowser(Url),
    Send(Box<PanelEvent>),
    Selected {
        retired_custom_answer: Option<freely_storage::CustomAnswerSettings>,
    },
}

/// The page of the editor. Each asks one thing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// This build cannot run the sign-in helper.
    Blocked,
    /// Nobody is signed in yet, or a first sign-in was not finished.
    Start,
    Browser,
    Accounts,
    /// The saved sign-in is behind a locked Keychain.
    Keychain,
    SignInAgain,
    Approve,
    Models,
    /// The saved connection and what can change about it.
    Connection,
    Disconnect,
}

#[derive(Default)]
pub(crate) struct ChatGptSettingsPanel {
    pub(crate) open: bool,
    sequence: u64,
    pending: Option<Pending>,
    accounts: Vec<String>,
    signed_build_required: bool,
    // The helper binds the registration itself. The panel keeps only the
    // request that produced the visible prompt, including across refreshes.
    registration_prompt: Option<u64>,
    selected: Option<ChatGptSettingsSelection>,
    rejected: bool,
    focused_account: Option<String>,
    profile: Option<Profile>,
    catalog: Option<Vec<ChatGptSettingsModel>>,
    model: Option<String>,
    shelf: Shelf,
    /// Where the list of models stands. What went wrong is said at its top.
    /// The native fields scroll with it.
    pub(crate) list: ScrollHandle,
    notice: Option<Notice>,
    pub(crate) origin: editor::Origin,
    /// Names the helper reported for each account, kept while Freely runs
    /// so the list can show people their accounts instead of numbers.
    names: HashMap<String, AccountName>,
    /// The account whose disconnect question is showing.
    confirming: Option<String>,
    /// The saved account gives way to the list.
    choosing_account: bool,
    /// The saved connection is gone, and so is the reason to stay.
    left: bool,
}

#[derive(Clone, Default)]
struct AccountName {
    display_name: Option<String>,
    email: Option<String>,
}

struct Pending {
    id: u64,
    operation: Operation,
}

enum Operation {
    Inspect,
    SignIn {
        account_id: Option<String>,
        browser_opened: bool,
        cancelling: bool,
    },
    Profile(String),
    Approve(String),
    Catalog(String),
    Verify {
        account_id: String,
        slug: String,
    },
    Disconnect(String),
    CancelRegistration,
}

struct Profile {
    permission: bool,
    approved: bool,
}

#[derive(Clone, Copy)]
enum Notice {
    BrowserUnavailable,
    Cancelled,
    Selected,
    CleanupWarning,
    Disconnected(bool),
    Failed(Failure),
}

#[derive(Clone, Copy)]
enum Failure {
    SignedBuildRequired,
    SignInRequired,
    Denied,
    ClientRejected,
    TimedOut,
    InvalidIdentity,
    SignOutPending,
    AccessDenied,
    ModelUnavailable,
    Verification,
    RequestRejected,
    MalformedStream,
    GenerationFailed,
    Settings,
    PermissionMissing,
    ApprovalRequired,
    RateLimited,
    Connection,
    CallbackUnavailable,
    Vault,
    PlanFinishing,
    Changed,
    Other,
}

impl ChatGptSettingsPanel {
    pub(crate) fn new(saved: Option<ChatGptPlanAnswerSettings>) -> Self {
        Self {
            selected: saved.map(|saved| ChatGptSettingsSelection {
                account_id: saved.account_id.to_string(),
                model_slug: saved.model_slug,
            }),
            ..Self::default()
        }
    }

    pub(crate) fn selected(&self) -> Option<&ChatGptSettingsSelection> {
        self.selected.as_ref()
    }

    pub(crate) fn reload(&self, saved: Option<ChatGptPlanAnswerSettings>) -> Self {
        // The host keeps a process-wide last request ID across Hide and Show.
        let mut next = Self::new(saved);
        next.sequence = self.sequence;
        next.origin = self.origin;
        next.names = self.names.clone();
        next.rejected = self.rejected() && self.selected == next.selected;
        next
    }

    pub(crate) fn clear_selected(&mut self) {
        self.selected = None;
        self.rejected = false;
    }

    pub(crate) fn rejected(&self) -> bool {
        self.selected.is_some() && self.rejected
    }

    pub(crate) fn reject_saved(&mut self) {
        self.rejected = self.selected.is_some();
    }

    pub(crate) fn warn_about_retired_key(&mut self) {
        self.notice = Some(Notice::CleanupWarning);
    }

    pub(crate) fn browser_unavailable(&mut self, request_id: u64) -> Option<PanelEvent> {
        let cancel = self.action(Action::CancelSignIn(request_id))?;
        self.notice = Some(Notice::BrowserUnavailable);
        Some(cancel)
    }

    fn saving(&self) -> bool {
        self.pending.as_ref().is_some_and(|pending| {
            matches!(
                pending.operation,
                Operation::Approve(_)
                    | Operation::Verify { .. }
                    | Operation::Disconnect(_)
                    | Operation::CancelRegistration
            )
        })
    }

    pub(crate) fn close(&mut self) -> bool {
        if !self.open {
            return false;
        }
        self.open = false;
        self.pending = None;
        self.accounts.clear();
        self.registration_prompt = None;
        self.focused_account = None;
        self.profile = None;
        self.clear_catalog();
        self.notice = None;
        self.confirming = None;
        self.choosing_account = false;
        self.left = false;
        true
    }

    /// The account is fine, and one model is not: another one is the way on.
    fn model_lost(&self) -> bool {
        matches!(
            self.notice,
            Some(Notice::Failed(
                Failure::ModelUnavailable | Failure::AccessDenied
            ))
        )
    }

    fn step(&self) -> Step {
        let operation = self.pending.as_ref().map(|pending| &pending.operation);
        if self.signed_build_required {
            return Step::Blocked;
        }
        match operation {
            Some(Operation::SignIn { .. }) => return Step::Browser,
            Some(Operation::Disconnect(_)) => return Step::Disconnect,
            _ if self.confirming.is_some() => return Step::Disconnect,
            _ => {}
        }
        let failed = matches!(self.notice, Some(Notice::Failed(_)));
        let Some(account) = &self.focused_account else {
            return if !self.accounts.is_empty() {
                Step::Accounts
            } else if self.selected.is_some() && (operation.is_some() || failed) {
                // Its accounts are still being read, or could not be.
                Step::Connection
            } else {
                Step::Start
            };
        };
        match &self.profile {
            None if matches!(self.notice, Some(Notice::Failed(Failure::Vault))) => Step::Keychain,
            Some(profile) if !profile.permission => Step::SignInAgain,
            Some(profile) if !profile.approved => Step::Approve,
            Some(_) if self.catalog.is_some() => Step::Models,
            _ if self.owns_saved_model(account) => Step::Connection,
            Some(_) => Step::Models,
            None if operation.is_some() || matches!(self.notice, Some(Notice::Disconnected(_))) => {
                Step::Accounts
            }
            None => Step::SignInAgain,
        }
    }

    /// Nothing is left to do or to read here.
    pub(crate) fn settled(&self) -> bool {
        self.open && (self.left || matches!(self.notice, Some(Notice::Selected)))
    }

    /// An approved plan has one next step, and it costs nothing: its models.
    pub(crate) fn load_models(&mut self) -> Option<PanelEvent> {
        if self.pending.is_some() || self.notice.is_some() || self.catalog.is_some() {
            return None;
        }
        let account = self.focused_account.clone()?;
        self.account_action(account, AccountAction::Catalog)
    }

    /// Undoes one step. False at the first one, where Back leaves. A request
    /// that is on its way can only be dropped with the editor.
    fn step_back(&mut self) -> bool {
        if self.pending.is_some() {
            return false;
        }
        match self.step() {
            Step::Blocked | Step::Start | Step::Browser | Step::Connection => return false,
            // The caller withdraws the question before anything else.
            Step::Disconnect => {}
            Step::Accounts => {
                self.choosing_account = false;
                self.focused_account = None;
                self.focus_saved();
                if self.focused_account.is_none() {
                    return false;
                }
            }
            Step::Keychain | Step::SignInAgain | Step::Approve | Step::Models => {
                if !self
                    .focused_account
                    .as_ref()
                    .is_some_and(|id| self.owns_saved_model(id))
                {
                    self.focused_account = None;
                }
            }
        }
        self.profile = None;
        self.clear_catalog();
        self.notice = None;
        true
    }

    /// The saved connection opens with its own account.
    fn focus_saved(&mut self) {
        if self.focused_account.is_some() || self.choosing_account {
            return;
        }
        self.focused_account = self
            .selected
            .as_ref()
            .map(|saved| saved.account_id.clone())
            .filter(|id| self.accounts.contains(id));
    }

    /// Whether the saved answer model belongs to this account.
    pub(super) fn owns_saved_model(&self, account_id: &str) -> bool {
        self.selected
            .as_ref()
            .is_some_and(|selected| selected.account_id == account_id)
    }

    /// The title and detail of an account row: the cached name and email,
    /// or "Account 1" and the start of its id before the helper has reported
    /// them, so two such rows can be told apart.
    pub(super) fn account_label(
        &self,
        index: usize,
        account_id: &str,
        language: freely_mac_host::protocol::MeetingLanguage,
    ) -> (String, Option<String>) {
        let name = self.names.get(account_id).cloned().unwrap_or_default();
        match (name.display_name, name.email) {
            (Some(name), email) => (name, email),
            (None, Some(email)) => (email, None),
            (None, None) => (
                format!(
                    "{} {}",
                    crate::view::text(language, "Account", "Аккаунт"),
                    index + 1
                ),
                Some(account_id.chars().take(8).collect()),
            ),
        }
    }

    pub(crate) fn action(&mut self, action: Action) -> Option<PanelEvent> {
        let asking = self.confirming.is_some();
        // Any other step withdraws an open disconnect question.
        if !matches!(
            &action,
            Action::ForAccount(
                _,
                AccountAction::Disconnect | AccountAction::ConfirmDisconnect
            )
        ) {
            self.confirming = None;
        }
        match action {
            Action::Open if !self.open => {
                let event = self.start(Operation::Inspect, Command::Inspect)?;
                self.open = true;
                return Some(event);
            }
            Action::Back if self.open && !self.saving() => {
                if asking || self.step_back() {
                    return None;
                }
                return self.close().then_some(PanelEvent::CloseChatGptSettings);
            }
            _ => {}
        }
        if !self.open {
            return None;
        }
        if let Some(pending) = &mut self.pending {
            if matches!(action, Action::CancelSignIn(id) if id == pending.id) {
                if let Operation::SignIn { cancelling, .. } = &mut pending.operation {
                    if !*cancelling {
                        *cancelling = true;
                        return Some(request(pending.id, Command::CancelPending));
                    }
                }
            }
            return None;
        }

        match action {
            Action::Open | Action::Back => None,
            Action::Accounts => {
                self.choosing_account = true;
                self.focused_account = None;
                self.profile = None;
                self.clear_catalog();
                self.notice = None;
                None
            }
            Action::Refresh => self.start(Operation::Inspect, Command::Inspect),
            Action::NewAccount
                if self.registration_prompt.is_none() && !self.signed_build_required =>
            {
                self.sign_in(None, Command::BeginNewAccount)
            }
            Action::ResumePending(id)
                if self.registration_prompt == Some(id) && !self.signed_build_required =>
            {
                self.sign_in(None, Command::ResumePending)
            }
            Action::RemovePendingRegistration(id)
                if self.registration_prompt == Some(id) && !self.signed_build_required =>
            {
                self.start(Operation::CancelRegistration, Command::CancelPending)
            }
            Action::Profile(account_id) if self.accounts.contains(&account_id) => {
                self.focused_account = Some(account_id.clone());
                self.choosing_account = false;
                self.profile = None;
                self.clear_catalog();
                if self.signed_build_required {
                    return None;
                }
                self.start(
                    Operation::Profile(account_id.clone()),
                    Command::Profile { account_id },
                )
            }
            Action::ForAccount(account, action) => self.account_action(account, action),
            _ => None,
        }
    }

    fn account_action(&mut self, account_id: String, action: AccountAction) -> Option<PanelEvent> {
        // A response can replace the focused account between render and click.
        if self.focused_account.as_ref() != Some(&account_id) {
            return None;
        }
        if self.signed_build_required {
            return None;
        }
        match action {
            AccountAction::RequestKeychainAccess
                if matches!(self.notice, Some(Notice::Failed(Failure::Vault))) =>
            {
                self.profile = None;
                self.clear_catalog();
                self.start(
                    Operation::Profile(account_id.clone()),
                    Command::RequestKeychainAccess { account_id },
                )
            }
            AccountAction::Reauthorize => self.sign_in(
                Some(account_id.clone()),
                Command::Reauthorize { account_id },
            ),
            AccountAction::Approve
                if self
                    .profile
                    .as_ref()
                    .is_some_and(|p| p.permission && !p.approved) =>
            {
                self.start(
                    Operation::Approve(account_id.clone()),
                    Command::ApprovePlanUse { account_id },
                )
            }
            AccountAction::Catalog if self.plan_approved() => {
                self.clear_catalog();
                self.start(
                    Operation::Catalog(account_id.clone()),
                    Command::Catalog { account_id },
                )
            }
            AccountAction::Model(slug) if self.on_current_page(&slug) => {
                self.model = Some(slug);
                self.notice = None;
                None
            }
            AccountAction::Page(page) if self.shelf.turn(page, &self.names()) => {
                self.model = None;
                self.notice = None;
                None
            }
            AccountAction::Verify(slug)
                if self.plan_approved()
                    && self.model.as_ref() == Some(&slug)
                    && self.on_current_page(&slug) =>
            {
                self.start(
                    Operation::Verify {
                        account_id: account_id.clone(),
                        slug: slug.clone(),
                    },
                    Command::VerifyAndSelect {
                        account_id,
                        model_slug: slug,
                    },
                )
            }
            AccountAction::Disconnect => {
                self.confirming = Some(account_id);
                None
            }
            AccountAction::ConfirmDisconnect
                if self.confirming.take().as_ref() == Some(&account_id) =>
            {
                self.start(
                    Operation::Disconnect(account_id.clone()),
                    Command::Disconnect { account_id },
                )
            }
            _ => None,
        }
    }

    fn start(&mut self, operation: Operation, command: Command) -> Option<PanelEvent> {
        self.sequence = self.sequence.checked_add(1)?;
        self.pending = Some(Pending {
            id: self.sequence,
            operation,
        });
        self.notice = None;
        self.left = false;
        Some(request(self.sequence, command))
    }

    fn sign_in(&mut self, account_id: Option<String>, command: Command) -> Option<PanelEvent> {
        if account_id.is_some() {
            self.profile = None;
            self.clear_catalog();
        }
        self.start(
            Operation::SignIn {
                account_id,
                browser_opened: false,
                cancelling: false,
            },
            command,
        )
    }

    fn plan_approved(&self) -> bool {
        self.profile
            .as_ref()
            .is_some_and(|profile| profile.permission && profile.approved)
    }

    fn on_current_page(&self, slug: &str) -> bool {
        self.catalog.as_ref().is_some_and(|models| {
            self.shelf
                .shown(&self.names())
                .rows
                .iter()
                .any(|index| models[*index].slug == slug)
        })
    }

    fn clear_catalog(&mut self) {
        self.catalog = None;
        self.model = None;
        self.shelf.open_at(None);
    }

    /// Both names of each model, so either of them finds it.
    fn names(&self) -> Vec<String> {
        self.catalog
            .iter()
            .flatten()
            .map(|model| format!("{} {}", model.display_name, model.slug))
            .collect()
    }

    /// Narrows the list down to what was typed. A model that is no longer in
    /// sight is no longer chosen.
    pub(super) fn find(&mut self, typed: &str) {
        if self.pending.is_some() || !self.searches() {
            return;
        }
        self.shelf.find(typed);
        self.model = self.model.take().filter(|slug| self.on_current_page(slug));
        self.notice = None;
    }

    /// The list of models is on screen and too long to read.
    fn searches(&self) -> bool {
        self.open
            && self.step() == Step::Models
            && self
                .catalog
                .as_ref()
                .is_some_and(|models| self.shelf.needs_search(models.len()))
    }

    pub(super) fn search(&self, language: MeetingLanguage) -> Option<ModelSearch> {
        self.searches().then(|| ModelSearch {
            typed: self.shelf.typed().to_owned(),
            label: editor::search_label(false, language),
            editable: self.pending.is_none(),
        })
    }

    pub(crate) fn received(&mut self, request_id: u64, event: Event, visible: bool) -> Received {
        if !self.open {
            return Received::Ignored;
        }
        let Some(mut pending) = self.pending.take() else {
            return Received::Ignored;
        };
        if pending.id != request_id {
            self.pending = Some(pending);
            return Received::Ignored;
        }

        if let Event::BrowserAuthorization { url } = event {
            let result = match &mut pending.operation {
                Operation::SignIn {
                    browser_opened,
                    cancelling,
                    ..
                } if !*browser_opened && !*cancelling => {
                    if let Some(url) = visible.then(|| authorization_url(&url)).flatten() {
                        *browser_opened = true;
                        Received::OpenBrowser(url)
                    } else {
                        *cancelling = true;
                        self.notice = Some(Notice::BrowserUnavailable);
                        Received::Send(Box::new(request(request_id, Command::CancelPending)))
                    }
                }
                _ => Received::Ignored,
            };
            self.pending = Some(pending);
            return result;
        }

        let refresh_after = matches!(&pending.operation, Operation::SignIn { .. })
            && (matches!(&event, Event::Cancelled | Event::Failed { .. })
                || matches!(
                    (&event, &pending.operation),
                    (
                        Event::Account { .. },
                        Operation::SignIn {
                            cancelling: true,
                            ..
                        }
                    )
                ));
        let result = match (event, &pending.operation) {
            (
                Event::State {
                    account_ids,
                    registration_pending,
                    selected,
                    signed_build_required,
                },
                Operation::Inspect,
            ) => {
                self.accounts = account_ids;
                self.registration_prompt = registration_pending.then_some(request_id);
                if self.selected != selected {
                    self.rejected = false;
                }
                self.selected = selected;
                self.signed_build_required = signed_build_required;
                if self.signed_build_required {
                    self.reject_saved();
                }
                if self.signed_build_required
                    || self
                        .focused_account
                        .as_ref()
                        .is_some_and(|id| !self.accounts.contains(id))
                {
                    self.focused_account = None;
                    self.profile = None;
                    self.clear_catalog();
                }
                if !self.signed_build_required {
                    self.focus_saved();
                }
                if self.selected.is_some() {
                    Received::Selected {
                        retired_custom_answer: None,
                    }
                } else {
                    Received::Updated
                }
            }
            (
                Event::Account {
                    account_id,
                    display_name,
                    email,
                    plan_permission_granted,
                    plan_use_approved,
                },
                operation,
            ) if operation.matches_account(&account_id) => {
                if matches!(
                    operation,
                    Operation::SignIn {
                        account_id: None,
                        ..
                    }
                ) {
                    self.registration_prompt = None;
                }
                if !self.accounts.contains(&account_id) {
                    self.accounts.push(account_id.clone());
                }
                self.names.insert(
                    account_id.clone(),
                    AccountName {
                        display_name,
                        email,
                    },
                );
                if self
                    .selected
                    .as_ref()
                    .is_some_and(|saved| saved.account_id == account_id)
                    && !(plan_permission_granted && plan_use_approved)
                {
                    self.rejected = true;
                }
                self.focused_account = Some(account_id);
                self.profile = Some(Profile {
                    permission: plan_permission_granted,
                    approved: plan_use_approved,
                });
                self.clear_catalog();
                Received::Updated
            }
            (
                Event::Account { .. },
                Operation::SignIn {
                    cancelling: true, ..
                },
            ) => {
                if self.notice.is_none() {
                    self.notice = Some(Notice::Cancelled);
                }
                Received::Updated
            }
            (Event::Catalog { account_id, models }, Operation::Catalog(expected))
                if &account_id == expected =>
            {
                let saved = self
                    .selected
                    .as_ref()
                    .filter(|selected| selected.account_id == account_id);
                let index = saved.and_then(|selected| {
                    models
                        .iter()
                        .position(|model| model.slug == selected.model_slug)
                });
                self.shelf.open_at(index);
                editor::to_top(&self.list);
                self.model = index
                    // ChatGPT lists the model it suggests first.
                    .or((!models.is_empty() && saved.is_none()).then_some(0))
                    .map(|i| models[i].slug.clone());
                self.catalog = Some(models);
                if saved.is_some() && self.model.is_none() {
                    self.rejected = true;
                    self.notice = Some(Notice::Failed(Failure::ModelUnavailable));
                }
                Received::Updated
            }
            (
                Event::Selected {
                    saved: selected,
                    cleanup_failed,
                    retired_custom_answer,
                },
                Operation::Verify { account_id, slug },
            ) if &selected.account_id == account_id && &selected.model_slug == slug => {
                self.selected = Some(selected);
                self.rejected = false;
                self.clear_catalog();
                self.notice = Some(if cleanup_failed {
                    Notice::CleanupWarning
                } else {
                    Notice::Selected
                });
                Received::Selected {
                    retired_custom_answer,
                }
            }
            (
                Event::Disconnected {
                    account_id,
                    remote_revoked,
                },
                Operation::Disconnect(expected),
            ) if &account_id == expected => {
                if self
                    .selected
                    .as_ref()
                    .is_some_and(|selected| selected.account_id == account_id)
                {
                    self.clear_selected();
                    self.left = remote_revoked;
                }
                self.profile = None;
                self.clear_catalog();
                self.names.remove(&account_id);
                self.notice = Some(Notice::Disconnected(remote_revoked));
                Received::Updated
            }
            (Event::Cancelled, Operation::CancelRegistration) => {
                self.registration_prompt = None;
                self.notice = Some(Notice::Cancelled);
                Received::Updated
            }
            (Event::Cancelled, Operation::SignIn { .. }) => {
                if self.notice.is_none() {
                    self.notice = Some(Notice::Cancelled);
                }
                Received::Updated
            }
            (Event::Failed { message }, _) => {
                let failure = Failure::from(message);
                if matches!(failure, Failure::SignedBuildRequired) {
                    self.signed_build_required = true;
                    self.reject_saved();
                    self.profile = None;
                    self.clear_catalog();
                }
                if self
                    .selected
                    .as_ref()
                    .is_some_and(|saved| pending.operation.rejects(saved, failure))
                {
                    self.rejected = true;
                }
                // A saved account is still useful for reconnecting. Its previous
                // model list is no longer evidence that a test may be sent.
                if matches!(
                    pending.operation,
                    Operation::Catalog(_)
                        | Operation::Verify { .. }
                        | Operation::Approve(_)
                        | Operation::Disconnect(_)
                ) {
                    match failure {
                        Failure::SignInRequired
                        | Failure::ClientRejected
                        | Failure::InvalidIdentity
                        | Failure::SignOutPending
                        | Failure::PermissionMissing
                        | Failure::Vault
                        | Failure::Changed => {
                            self.profile = None;
                            self.clear_catalog();
                        }
                        Failure::ApprovalRequired => {
                            if let Some(profile) = &mut self.profile {
                                profile.approved = false;
                            }
                            self.clear_catalog();
                        }
                        Failure::AccessDenied | Failure::ModelUnavailable => self.clear_catalog(),
                        _ => {}
                    }
                }
                self.notice = Some(Notice::Failed(failure));
                editor::to_top(&self.list);
                Received::Updated
            }
            _ => {
                self.pending = Some(pending);
                return Received::Ignored;
            }
        };
        if refresh_after {
            let notice = self.notice;
            let refresh = self.start(Operation::Inspect, Command::Inspect);
            self.notice = notice;
            if let Some(refresh) = refresh {
                return Received::Send(Box::new(refresh));
            }
        }
        result
    }
}

impl Operation {
    fn rejects(&self, saved: &ChatGptSettingsSelection, failure: Failure) -> bool {
        let target = match self {
            Self::Profile(id) | Self::Approve(id) | Self::Catalog(id) | Self::Disconnect(id) => id,
            Self::Verify { account_id, slug } => {
                if matches!(failure, Failure::AccessDenied | Failure::ModelUnavailable)
                    && slug != &saved.model_slug
                {
                    return false;
                }
                account_id
            }
            _ => return false,
        };
        target == &saved.account_id
            && matches!(
                failure,
                Failure::SignInRequired
                    | Failure::ClientRejected
                    | Failure::PermissionMissing
                    | Failure::ApprovalRequired
                    | Failure::AccessDenied
                    | Failure::InvalidIdentity
                    | Failure::SignOutPending
                    | Failure::ModelUnavailable
            )
    }

    fn matches_account(&self, account_id: &str) -> bool {
        match self {
            Self::Profile(expected) | Self::Approve(expected) => expected == account_id,
            Self::SignIn {
                account_id: expected,
                browser_opened: true,
                cancelling: false,
            } => expected
                .as_deref()
                .is_none_or(|expected| expected == account_id),
            _ => false,
        }
    }
}

fn request(request_id: u64, command: Command) -> PanelEvent {
    PanelEvent::ChatGptSettings {
        request_id,
        command,
    }
}

fn authorization_url(raw: &str) -> Option<Url> {
    Url::parse(raw)
        .ok()
        .filter(freely_desktop::chatgpt_plan::is_chatgpt_authorization_url)
}

impl From<WireFailure> for Failure {
    fn from(failure: WireFailure) -> Self {
        match failure {
            WireFailure::SignedBuildRequired => Self::SignedBuildRequired,
            WireFailure::SignInRequired
            | WireFailure::SessionExpired
            | WireFailure::InvalidGrant
            | WireFailure::ReauthorizationRequired => Self::SignInRequired,
            WireFailure::PermissionMissing => Self::PermissionMissing,
            WireFailure::Denied => Self::Denied,
            WireFailure::ClientRejected => Self::ClientRejected,
            WireFailure::TimedOut => Self::TimedOut,
            WireFailure::InvalidIdentity => Self::InvalidIdentity,
            WireFailure::SignOutPending => Self::SignOutPending,
            WireFailure::AccessDenied => Self::AccessDenied,
            WireFailure::VerificationFailed => Self::Verification,
            WireFailure::RequestRejected => Self::RequestRejected,
            WireFailure::MalformedStream => Self::MalformedStream,
            WireFailure::GenerationFailed => Self::GenerationFailed,
            WireFailure::Settings => Self::Settings,
            WireFailure::ModelUnavailable => Self::ModelUnavailable,
            WireFailure::ApprovalRequired => Self::ApprovalRequired,
            WireFailure::RateLimited => Self::RateLimited,
            WireFailure::Connection => Self::Connection,
            WireFailure::CallbackUnavailable => Self::CallbackUnavailable,
            WireFailure::Vault | WireFailure::VaultInteraction => Self::Vault,
            WireFailure::SelectionChanged => Self::Changed,
            WireFailure::PlanFinishing => Self::PlanFinishing,
            WireFailure::HostUnavailable
            | WireFailure::DesktopRequired
            | WireFailure::InvalidAccount
            | WireFailure::Busy
            | WireFailure::InvalidCommand
            | WireFailure::CatalogTooLarge
            | WireFailure::Other(_) => Self::Other,
        }
    }
}
