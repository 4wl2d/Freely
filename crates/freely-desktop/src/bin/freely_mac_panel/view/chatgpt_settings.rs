//! ChatGPT plan settings. Each asynchronous operation keeps its request ID
//! and account identity until a matching host response completes it.
mod controls;
#[cfg(test)]
mod tests;

pub(crate) use controls::{control, render};
use freely_mac_host::protocol::{
    ChatGptSettingsCommand as Command, ChatGptSettingsEvent as Event,
    ChatGptSettingsFailure as WireFailure, ChatGptSettingsModel, ChatGptSettingsSelection,
    PanelEvent,
};
use freely_storage::ChatGptPlanAnswerSettings;
use reqwest::Url;

const PAGE_SIZE: usize = 8;

#[derive(Clone)]
pub enum Action {
    Open,
    Close,
    Refresh,
    NewAccount,
    ResumePending(u64),
    CancelSignIn(u64),
    RemovePendingRegistration(u64),
    Profile(String),
    ForAccount(String, AccountAction),
}

#[derive(Clone)]
pub(crate) enum AccountAction {
    Reauthorize,
    Approve,
    Catalog,
    Model(String),
    Verify(String),
    Disconnect,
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

#[derive(Default)]
pub(crate) struct ChatGptSettingsPanel {
    pub(crate) open: bool,
    sequence: u64,
    pending: Option<Pending>,
    accounts: Vec<String>,
    // The helper binds the registration itself. The panel keeps only the
    // request that produced the visible prompt, including across refreshes.
    registration_prompt: Option<u64>,
    selected: Option<ChatGptSettingsSelection>,
    focused_account: Option<String>,
    profile: Option<Profile>,
    catalog: Option<Vec<ChatGptSettingsModel>>,
    model: Option<String>,
    page: usize,
    notice: Option<Notice>,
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
    display_name: Option<String>,
    email: Option<String>,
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
    SignInRequired,
    PermissionMissing,
    ApprovalRequired,
    RateLimited,
    Unavailable,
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

    pub(crate) fn clear_selected(&mut self) {
        self.selected = None;
    }

    pub(crate) fn warn_about_retired_key(&mut self) {
        self.notice = Some(Notice::CleanupWarning);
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
        true
    }

    pub(crate) fn action(&mut self, action: Action) -> Option<PanelEvent> {
        match action {
            Action::Open if !self.open => {
                let event = self.start(Operation::Inspect, Command::Inspect)?;
                self.open = true;
                return Some(event);
            }
            Action::Close => return self.close().then_some(PanelEvent::CloseChatGptSettings),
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
            Action::Open | Action::Close => None,
            Action::Refresh => self.start(Operation::Inspect, Command::Inspect),
            Action::NewAccount if self.registration_prompt.is_none() => {
                self.sign_in(None, Command::BeginNewAccount)
            }
            Action::ResumePending(id) if self.registration_prompt == Some(id) => {
                self.sign_in(None, Command::ResumePending)
            }
            Action::RemovePendingRegistration(id) if self.registration_prompt == Some(id) => {
                self.start(Operation::CancelRegistration, Command::CancelPending)
            }
            Action::Profile(account_id) if self.accounts.contains(&account_id) => {
                self.focused_account = Some(account_id.clone());
                self.profile = None;
                self.clear_catalog();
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
        match action {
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
            AccountAction::Model(slug) if self.in_catalog(&slug) => {
                self.model = Some(slug);
                None
            }
            AccountAction::Page(page) if page < self.page_count() => {
                self.page = page;
                None
            }
            AccountAction::Verify(slug)
                if self.plan_approved()
                    && self.model.as_ref() == Some(&slug)
                    && self.in_catalog(&slug) =>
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
            AccountAction::Disconnect => self.start(
                Operation::Disconnect(account_id.clone()),
                Command::Disconnect { account_id },
            ),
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
        Some(request(self.sequence, command))
    }

    fn sign_in(&mut self, account_id: Option<String>, command: Command) -> Option<PanelEvent> {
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

    fn in_catalog(&self, slug: &str) -> bool {
        self.catalog
            .as_ref()
            .is_some_and(|models| models.iter().any(|model| model.slug == slug))
    }

    fn clear_catalog(&mut self) {
        self.catalog = None;
        self.model = None;
        self.page = 0;
    }

    fn page_count(&self) -> usize {
        self.catalog
            .as_ref()
            .map_or(0, |catalog| catalog.len().div_ceil(PAGE_SIZE))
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
                },
                Operation::Inspect,
            ) => {
                self.accounts = account_ids;
                self.registration_prompt = registration_pending.then_some(request_id);
                self.selected = selected;
                if self
                    .focused_account
                    .as_ref()
                    .is_some_and(|id| !self.accounts.contains(id))
                {
                    self.focused_account = None;
                    self.profile = None;
                    self.clear_catalog();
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
                self.focused_account = Some(account_id);
                self.profile = Some(Profile {
                    display_name,
                    email,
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
                self.catalog = Some(models);
                self.model = self
                    .selected
                    .as_ref()
                    .filter(|selected| {
                        selected.account_id == account_id && self.in_catalog(&selected.model_slug)
                    })
                    .map(|selected| selected.model_slug.clone());
                self.page = 0;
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
                    self.selected = None;
                }
                self.profile = None;
                self.clear_catalog();
                self.notice = Some(Notice::Disconnected(remote_revoked));
                Received::Updated
            }
            (Event::Cancelled, Operation::CancelRegistration) => {
                self.registration_prompt = None;
                self.notice = Some(Notice::Cancelled);
                Received::Updated
            }
            (
                Event::Cancelled,
                Operation::SignIn {
                    cancelling: true, ..
                },
            ) => {
                if self.notice.is_none() {
                    self.notice = Some(Notice::Cancelled);
                }
                Received::Updated
            }
            (Event::Failed { message }, _) => {
                self.notice = Some(Notice::Failed(message.into()));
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
    let url = Url::parse(raw).ok()?;
    (url.scheme() == "https"
        && url.host_str() == Some("auth.openai.com")
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/api/accounts/authorize"
        && url.fragment().is_none())
    .then_some(url)
}

impl From<WireFailure> for Failure {
    fn from(failure: WireFailure) -> Self {
        match failure {
            WireFailure::SignInRequired
            | WireFailure::SessionExpired
            | WireFailure::InvalidGrant
            | WireFailure::ReauthorizationRequired => Self::SignInRequired,
            WireFailure::PermissionMissing => Self::PermissionMissing,
            WireFailure::ApprovalRequired => Self::ApprovalRequired,
            WireFailure::RateLimited => Self::RateLimited,
            WireFailure::Connection | WireFailure::CallbackUnavailable | WireFailure::Vault => {
                Self::Unavailable
            }
            WireFailure::SelectionChanged => Self::Changed,
            WireFailure::PlanFinishing => Self::PlanFinishing,
            WireFailure::HostUnavailable
            | WireFailure::DesktopRequired
            | WireFailure::VaultInteraction
            | WireFailure::InvalidAccount
            | WireFailure::Busy
            | WireFailure::InvalidCommand
            | WireFailure::CatalogTooLarge
            | WireFailure::Other(_) => Self::Other,
        }
    }
}
