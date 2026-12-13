use super::PanelView;
use crate::preparation::{option, text};
use crate::Message;
use freely_mac_host::protocol::{
    ChatGptSettingsCommand as Command, ChatGptSettingsEvent as Event, ChatGptSettingsModel,
    ChatGptSettingsSelection, MeetingLanguage, PanelEvent, CHATGPT_PLAN_FINISHING,
};
use freely_storage::ChatGptPlanAnswerSettings;
use gpui::{div, prelude::*, rgb, Context, Div, ElementId, KeyDownEvent, SharedString, Stateful};
use reqwest::Url;

const PAGE_SIZE: usize = 8;

#[derive(Clone)]
pub enum Action {
    Open,
    Close,
    Refresh,
    NewAccount,
    ResumePending,
    CancelPending,
    Profile(String),
    Reauthorize,
    Approve,
    Catalog,
    Model { account_id: String, slug: String },
    Verify,
    Disconnect,
    Page(usize),
}

pub(crate) enum Received {
    Ignored,
    Updated,
    OpenBrowser(Url),
    Send(PanelEvent),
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
    registration_pending: bool,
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
        self.registration_pending = false;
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
            if matches!(action, Action::CancelPending) {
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
            Action::NewAccount if !self.registration_pending => {
                self.sign_in(None, Command::BeginNewAccount)
            }
            Action::ResumePending if self.registration_pending => {
                self.sign_in(None, Command::ResumePending)
            }
            Action::CancelPending if self.registration_pending => {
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
            Action::Reauthorize => {
                let account_id = self.focused_account.clone()?;
                self.sign_in(
                    Some(account_id.clone()),
                    Command::Reauthorize { account_id },
                )
            }
            Action::Approve
                if self
                    .profile
                    .as_ref()
                    .is_some_and(|p| p.permission && !p.approved) =>
            {
                let account_id = self.focused_account.clone()?;
                self.start(
                    Operation::Approve(account_id.clone()),
                    Command::ApprovePlanUse { account_id },
                )
            }
            Action::Catalog if self.plan_approved() => {
                let account_id = self.focused_account.clone()?;
                self.clear_catalog();
                self.start(
                    Operation::Catalog(account_id.clone()),
                    Command::Catalog { account_id },
                )
            }
            Action::Model { account_id, slug }
                if self.focused_account.as_ref() == Some(&account_id) && self.in_catalog(&slug) =>
            {
                self.model = Some(slug);
                None
            }
            Action::Page(page) if page < self.page_count() => {
                self.page = page;
                None
            }
            Action::Verify if self.plan_approved() => {
                let account_id = self.focused_account.clone()?;
                let slug = self.model.clone().filter(|slug| self.in_catalog(slug))?;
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
            Action::Disconnect => {
                let account_id = self.focused_account.clone()?;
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
                        Received::Send(request(request_id, Command::CancelPending))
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
                self.registration_pending = registration_pending;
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
                    self.registration_pending = false;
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
                self.registration_pending = false;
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
                self.notice = Some(Notice::Failed(Failure::from_message(&message)));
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
                return Received::Send(refresh);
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

impl Failure {
    fn from_message(message: &str) -> Self {
        match message {
            "Sign in to the selected ChatGPT account."
            | "The ChatGPT session expired. Sign in again."
            | "The ChatGPT authorization code has expired or was already used. Sign in again."
            | "Sign in to this ChatGPT registration again." => Self::SignInRequired,
            "This ChatGPT account did not grant plan usage to Freely." => Self::PermissionMissing,
            "Approve use of the selected ChatGPT plan in Freely." => Self::ApprovalRequired,
            "The selected ChatGPT plan connection is rate limited. Try again shortly." => {
                Self::RateLimited
            }
            "Freely could not reach the ChatGPT identity service."
            | "Freely could not start the local ChatGPT callback listener."
            | "Unable to read or replace the protected ChatGPT plan record." => Self::Unavailable,
            "The selected account or answer route changed. Reload the settings and try again." => {
                Self::Changed
            }
            CHATGPT_PLAN_FINISHING => Self::PlanFinishing,
            _ => Self::Other,
        }
    }
}

fn notice_label(notice: Notice, language: MeetingLanguage) -> &'static str {
    let tr = |en, ru| text(language, en, ru);
    match notice {
        Notice::BrowserUnavailable => tr(
            "The sign-in link could not be opened.",
            "Не удалось открыть ссылку для входа.",
        ),
        Notice::Cancelled => tr("Cancelled.", "Отменено."),
        Notice::Selected => tr(
            "The verified ChatGPT model is selected.",
            "Выбрана проверенная модель ChatGPT.",
        ),
        Notice::CleanupWarning => tr(
            "ChatGPT is selected. The previous answer API key may still be stored in Keychain.",
            "Выбрана модель ChatGPT. Прежний ключ API ответов может оставаться в Связке ключей.",
        ),
        Notice::Disconnected(true) => tr(
            "Disconnected and revoked in ChatGPT.",
            "Подключение отключено, разрешение отозвано в ChatGPT.",
        ),
        Notice::Disconnected(false) => tr(
            "Disconnected from Freely. Remote revocation was not confirmed.",
            "Подключение отключено от Freely. Отзыв разрешения в ChatGPT не подтверждён.",
        ),
        Notice::Failed(Failure::SignInRequired) => tr(
            "Sign in to this ChatGPT account again.",
            "Войдите в этот аккаунт ChatGPT снова.",
        ),
        Notice::Failed(Failure::PermissionMissing) => tr(
            "This account did not grant plan use.",
            "Этот аккаунт не предоставил разрешение на использование плана.",
        ),
        Notice::Failed(Failure::ApprovalRequired) => tr(
            "Approve use of this ChatGPT plan.",
            "Подтвердите использование этого плана ChatGPT.",
        ),
        Notice::Failed(Failure::RateLimited) => tr(
            "This ChatGPT plan reached a limit. Try again shortly.",
            "Достигнут лимит плана ChatGPT. Повторите попытку позже.",
        ),
        Notice::Failed(Failure::Unavailable) => tr(
            "The ChatGPT connection or credential store is unavailable.",
            "Подключение ChatGPT или хранилище учётных данных недоступно.",
        ),
        Notice::Failed(Failure::PlanFinishing) => tr(
            "ChatGPT is finishing work from the previous meeting. Refresh accounts in a moment.",
            "ChatGPT завершает работу с предыдущей встречей. Обновите аккаунты через несколько секунд.",
        ),
        Notice::Failed(Failure::Changed) => tr(
            "The account or answer connection changed. Refresh and retry.",
            "Аккаунт или подключение изменились. Обновите данные и повторите попытку.",
        ),
        Notice::Failed(Failure::Other) => tr(
            "ChatGPT could not complete this operation. Try again.",
            "Не удалось выполнить действие ChatGPT. Повторите попытку.",
        ),
    }
}

pub(crate) fn control(
    cx: &Context<PanelView>,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    action: Action,
) -> Stateful<Div> {
    let keyboard = action.clone();
    option(id, label, selected)
        .on_click(cx.listener(move |view, _, _, _| {
            let _ = view.send.send(Message::ChatGptSettings(action.clone()));
        }))
        .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
            let key = &event.keystroke;
            if matches!(key.key.as_str(), "enter" | "space")
                && !key.modifiers.platform
                && !key.modifiers.alt
                && !key.modifiers.control
            {
                cx.stop_propagation();
                let _ = view.send.send(Message::ChatGptSettings(keyboard.clone()));
            }
        }))
}

pub(super) fn render(
    settings: &ChatGptSettingsPanel,
    language: MeetingLanguage,
    cx: &Context<PanelView>,
) -> Div {
    let tr = |en, ru| text(language, en, ru);
    let idle = settings.pending.is_none();
    let button = |id, title, emphatic, action| control(cx, id, title, emphatic, action);
    let content = div()
        .id("chatgpt-settings-content")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .gap_3()
        .overflow_y_scroll()
        .child(tr("Answers use the approved ChatGPT plan.", "Ответы используют подтверждённый план ChatGPT."))
        .when_some(settings.selected.as_ref(), |body, selected| {
            body.child(format!("{} · {}", tr("Selected model", "Выбранная модель"), selected.model_slug))
        })
        .when_some(settings.pending.as_ref(), |body, pending| {
            match &pending.operation {
                Operation::SignIn { cancelling: true, .. } => body.child(tr("Cancelling sign-in…", "Отменяем вход…")),
                Operation::SignIn { browser_opened, .. } => body
                    .child(if *browser_opened {
                        tr("Finish sign-in in the browser.", "Завершите вход в браузере.")
                    } else {
                        tr("Preparing browser sign-in…", "Готовим вход через браузер…")
                    })
                    .child(button("chatgpt-cancel-sign-in", tr("Cancel sign-in", "Отменить вход"), false, Action::CancelPending)),
                _ => body.child(tr("Working with ChatGPT…", "Выполняем действие ChatGPT…")),
            }
        })
        .when_some(settings.notice, |body, notice| {
            body.child(div().text_sm().text_color(rgb(crate::appearance::colors().muted)).child(notice_label(notice, language)))
        })
        .when(idle, |body| {
            body.child(div().flex().flex_wrap().gap_2()
                .child(button("chatgpt-refresh", tr("Refresh accounts", "Обновить аккаунты"), false, Action::Refresh))
                .when(!settings.registration_pending, |actions| {
                    actions.child(button("chatgpt-sign-in", tr("Sign in to ChatGPT", "Войти в ChatGPT"), true, Action::NewAccount))
                })
                .when(settings.registration_pending, |actions| {
                    actions
                        .child(button("chatgpt-resume-sign-in", tr("Resume sign-in", "Продолжить вход"), true, Action::ResumePending))
                        .child(button("chatgpt-remove-pending", tr("Remove pending registration", "Удалить незавершённую регистрацию"), false, Action::CancelPending))
                }))
                .when(!settings.accounts.is_empty(), |body| {
                    body.child(div().flex().flex_wrap().gap_2().children(
                        settings.accounts.iter().enumerate().map(|(index, id)| {
                            control(cx, ("chatgpt-account", index), format!("{} {} · {}", tr("Account", "Аккаунт"), index + 1, id.chars().take(8).collect::<String>()),
                                settings.focused_account.as_ref() == Some(id), Action::Profile(id.clone()))
                        }),
                    ))
                })
        })
        .when_some(settings.profile.as_ref(), |body, profile| {
            body.child(
                div().flex().flex_col().gap_1()
                    .when_some(profile.display_name.clone(), |identity, name| identity.child(name))
                    .when_some(profile.email.clone(), |identity, email| identity.child(email))
                    .child(if !profile.permission {
                        tr("This account did not grant plan use.", "Этот аккаунт не предоставил разрешение на использование плана.")
                    } else if profile.approved {
                        tr("Plan use approved.", "Использование плана подтверждено.")
                    } else {
                        tr("Approve this account’s plan before loading models.", "Подтвердите использование плана этого аккаунта перед загрузкой моделей.")
                    }),
            )
        })
        .when(idle && settings.focused_account.is_some(), |body| {
            body.child(div().flex().flex_wrap().gap_2()
                .child(button("chatgpt-reauthorize", tr("Sign in again", "Войти снова"), false, Action::Reauthorize))
                .child(button("chatgpt-disconnect", tr("Disconnect", "Отключить"), false, Action::Disconnect))
                .when(settings.profile.as_ref().is_some_and(|p| p.permission && !p.approved), |actions| {
                    actions.child(button("chatgpt-approve", tr("Approve use of this ChatGPT plan", "Разрешить использование этого плана ChatGPT"), true, Action::Approve))
                })
                .when(settings.plan_approved(), |actions| {
                    actions.child(button("chatgpt-catalog", tr("Load account models", "Загрузить модели аккаунта"), false, Action::Catalog))
                }))
        })
        .when_some(settings.catalog.as_ref().zip(settings.focused_account.as_ref()), |body, (models, account_id)| {
            if models.is_empty() {
                return body.child(tr("No models are available for this account.", "Для этого аккаунта нет доступных моделей."));
            }
            body.child(div().flex().flex_col().gap_1().children(
                models.iter().enumerate().skip(settings.page * PAGE_SIZE).take(PAGE_SIZE).map(|(index, model)| {
                    let label = format!("{} · {}", model.display_name, model.slug);
                    let selected = settings.model.as_ref() == Some(&model.slug);
                    if idle {
                        control(cx, ("chatgpt-model", index), label, selected,
                            Action::Model { account_id: account_id.clone(), slug: model.slug.clone() })
                    } else {
                        option(("chatgpt-model", index), label, selected).tab_stop(false).cursor_default()
                    }
                }),
            ))
                .when(idle, |body| {
                    body.child(div().flex().flex_wrap().gap_2()
                        .when(settings.page > 0, |actions| actions.child(button("chatgpt-prev", tr("Previous models", "Предыдущие модели"), false, Action::Page(settings.page.saturating_sub(1)))))
                        .when(settings.page + 1 < settings.page_count(), |actions| actions.child(button("chatgpt-next", tr("Next models", "Следующие модели"), false, Action::Page(settings.page + 1))))
                        .when(settings.model.is_some() && settings.plan_approved(), |actions| {
                            actions.child(button("chatgpt-verify-and-select", tr("Send a test request and select model", "Отправить тестовый запрос и выбрать модель"), true, Action::Verify))
                        }))
                })
        });

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .gap_3()
        .tab_group()
        .on_key_down(|event: &KeyDownEvent, window, cx| {
            let key = &event.keystroke;
            if key.key == "tab"
                && !key.modifiers.platform
                && !key.modifiers.alt
                && !key.modifiers.control
            {
                cx.stop_propagation();
                if key.modifiers.shift {
                    window.focus_prev();
                } else {
                    window.focus_next();
                }
            }
        })
        .child(content)
        .child(button(
            "chatgpt-settings-back",
            tr("Meeting setup", "К подготовке"),
            false,
            Action::Close,
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const AUTHORIZATION: &str = "https://auth.openai.com/api/accounts/authorize?state=example";

    fn signing_in() -> (ChatGptSettingsPanel, u64) {
        let mut panel = ChatGptSettingsPanel {
            open: true,
            ..ChatGptSettingsPanel::default()
        };
        let Some(PanelEvent::ChatGptSettings { request_id, .. }) = panel.action(Action::NewAccount)
        else {
            panic!("expected a sign-in request");
        };
        (panel, request_id)
    }

    fn browser(url: &str) -> Event {
        Event::BrowserAuthorization { url: url.into() }
    }

    #[test]
    fn only_the_current_busy_reply_releases_inspect_for_retry() {
        let mut panel = ChatGptSettingsPanel::default();
        let Some(PanelEvent::ChatGptSettings {
            request_id: id,
            command: Command::Inspect,
        }) = panel.action(Action::Open)
        else {
            panic!("expected the initial inspect request");
        };
        let busy = || Event::Failed {
            message: CHATGPT_PLAN_FINISHING.into(),
        };
        assert!(matches!(
            panel.received(id + 1, busy(), true),
            Received::Ignored
        ));
        assert!(panel.action(Action::Refresh).is_none());
        assert!(matches!(
            panel.received(id, busy(), true),
            Received::Updated
        ));
        assert!(matches!(
            panel.notice,
            Some(Notice::Failed(Failure::PlanFinishing))
        ));
        assert!(matches!(
            panel.action(Action::Refresh),
            Some(PanelEvent::ChatGptSettings { request_id, command: Command::Inspect }) if request_id > id
        ));
    }

    #[test]
    fn only_the_visible_current_sign_in_opens_the_browser_once() {
        let (mut panel, id) = signing_in();
        assert!(matches!(
            panel.received(id + 1, browser(AUTHORIZATION), true),
            Received::Ignored
        ));
        assert!(matches!(
            panel.received(id, browser(AUTHORIZATION), true),
            Received::OpenBrowser(_)
        ));
        assert!(matches!(
            panel.received(id, browser(AUTHORIZATION), true),
            Received::Ignored
        ));
        assert!(matches!(
            panel.action(Action::Close),
            Some(PanelEvent::CloseChatGptSettings)
        ));
        assert!(matches!(
            panel.received(id, browser(AUTHORIZATION), true),
            Received::Ignored
        ));
        assert!(matches!(
            panel.action(Action::Open),
            Some(PanelEvent::ChatGptSettings { request_id, .. }) if request_id > id
        ));
    }

    #[test]
    fn cancellation_and_invisible_authorization_use_the_active_request_id() {
        let (mut panel, id) = signing_in();
        assert!(matches!(
            panel.action(Action::CancelPending),
            Some(PanelEvent::ChatGptSettings { request_id, command: Command::CancelPending }) if request_id == id
        ));
        assert!(matches!(
            panel.received(id, browser(AUTHORIZATION), true),
            Received::Ignored
        ));
        let (mut panel, id) = signing_in();
        assert!(matches!(
            panel.received(id, browser(AUTHORIZATION), false),
            Received::Send(PanelEvent::ChatGptSettings { request_id, command: Command::CancelPending }) if request_id == id
        ));
    }

    #[test]
    fn authorization_url_is_pinned_to_the_chatgpt_browser_endpoint() {
        assert!(authorization_url(AUTHORIZATION).is_some());
        for url in [
            "http://auth.openai.com/api/accounts/authorize",
            "https://auth.openai.com.example/api/accounts/authorize",
            "https://auth.openai.com:8443/api/accounts/authorize",
            "https://user@auth.openai.com/api/accounts/authorize",
            "https://auth.openai.com/api/accounts/oauth/token",
        ] {
            assert!(authorization_url(url).is_none());
        }
    }

    #[test]
    fn selecting_a_model_requires_the_account_approval_and_its_exact_catalog_entry() {
        let id = "saved-account";
        let slug = "plan:Meeting\u{301}/v1";
        let mut panel = ChatGptSettingsPanel {
            open: true,
            accounts: vec![id.into()],
            ..ChatGptSettingsPanel::default()
        };
        let account = |approved| Event::Account {
            account_id: id.into(),
            display_name: None,
            email: None,
            plan_permission_granted: true,
            plan_use_approved: approved,
        };
        let Some(PanelEvent::ChatGptSettings {
            request_id,
            command: Command::Profile { .. },
        }) = panel.action(Action::Profile(id.into()))
        else {
            panic!("expected profile request");
        };
        assert!(matches!(
            panel.received(request_id, account(false), true),
            Received::Updated
        ));
        assert!(panel.action(Action::Catalog).is_none());
        let Some(PanelEvent::ChatGptSettings {
            request_id,
            command: Command::ApprovePlanUse { .. },
        }) = panel.action(Action::Approve)
        else {
            panic!("expected approval request");
        };
        assert!(matches!(
            panel.received(request_id, account(true), true),
            Received::Updated
        ));
        let Some(PanelEvent::ChatGptSettings {
            request_id,
            command: Command::Catalog { .. },
        }) = panel.action(Action::Catalog)
        else {
            panic!("expected catalog request");
        };
        let catalog = |account_id: &str| Event::Catalog {
            account_id: account_id.into(),
            models: vec![ChatGptSettingsModel {
                slug: slug.into(),
                display_name: "Meeting".into(),
            }],
        };
        assert!(matches!(
            panel.received(request_id, catalog("other-account"), true),
            Received::Ignored
        ));
        assert!(matches!(
            panel.received(request_id, catalog(id), true),
            Received::Updated
        ));
        panel.action(Action::Model {
            account_id: id.into(),
            slug: "plan:Meeting/v1".into(),
        });
        assert!(panel.action(Action::Verify).is_none());
        panel.action(Action::Model {
            account_id: id.into(),
            slug: slug.into(),
        });
        let Some(PanelEvent::ChatGptSettings {
            request_id,
            command:
                Command::VerifyAndSelect {
                    account_id,
                    model_slug,
                },
        }) = panel.action(Action::Verify)
        else {
            panic!("expected verification request");
        };
        assert_eq!(account_id, id);
        assert_eq!(model_slug.as_bytes(), slug.as_bytes());
        assert!(matches!(
            panel.received(
                request_id,
                Event::Selected {
                    saved: ChatGptSettingsSelection {
                        account_id,
                        model_slug: "other-model".into(),
                    },
                    cleanup_failed: true,
                    retired_custom_answer: None,
                },
                true
            ),
            Received::Ignored
        ));
        assert!(panel.selected().is_none());
        assert!(matches!(
            panel.received(
                request_id,
                Event::Selected {
                    saved: ChatGptSettingsSelection {
                        account_id: id.into(),
                        model_slug,
                    },
                    cleanup_failed: true,
                    retired_custom_answer: None,
                },
                true
            ),
            Received::Selected { .. }
        ));
        assert_eq!(panel.selected().unwrap().model_slug, slug);
        assert!(matches!(panel.notice, Some(Notice::CleanupWarning)));
    }
}
