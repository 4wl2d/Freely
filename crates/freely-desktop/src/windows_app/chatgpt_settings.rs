use super::answer_setup::retire_displaced_credentials;
use super::view::Style;
use super::SetupWindow;
use freely_desktop::chatgpt_plan::{
    DesktopChatGptAccount, DesktopChatGptPlan, DesktopChatGptPlanError, DesktopChatGptSignInChoice,
};
use freely_llm::{ChatGptAuthError, ChatGptModel, ChatGptPlanSignOut, WindowsChatGptPlanVault};
use freely_storage::{ChatGptPlanAnswerSettings, DesktopSettings, DesktopSettingsStore};
use gpui::{div, prelude::*, Context, Div, Task};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::oneshot;
use tokio::task::AbortHandle;
use uuid::Uuid;
use windows::core::{w, HSTRING};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWDEFAULT;

const PAGE_SIZE: usize = 12;

#[derive(Default)]
pub(super) struct ChatGptSettings {
    selected: Option<ChatGptPlanAnswerSettings>,
    accounts: Vec<Uuid>,
    pending_registration: bool,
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

enum Command {
    Inspect,
    SignIn(DesktopChatGptSignInChoice),
    Profile(Uuid),
    Approve(Uuid),
    Withdraw(Uuid),
    Catalog(Uuid),
    Select(Uuid, String),
    Disconnect(Uuid),
    DiscardPending,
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
    Unexpected,
}

impl From<DesktopChatGptPlanError> for Failure {
    fn from(error: DesktopChatGptPlanError) -> Self {
        match error {
            DesktopChatGptPlanError::Settings(_) | DesktopChatGptPlanError::ClockUnavailable => {
                Self::Settings
            }
            DesktopChatGptPlanError::Vault(_) | DesktopChatGptPlanError::Stored(_) => {
                Self::Credentials
            }
            DesktopChatGptPlanError::SignInRequired | DesktopChatGptPlanError::SelectionMissing => {
                Self::SignInRequired
            }
            DesktopChatGptPlanError::PendingExists => Self::PendingExists,
            DesktopChatGptPlanError::PendingMissing => Self::PendingMissing,
            DesktopChatGptPlanError::SelectionChanged => Self::Changed,
            DesktopChatGptPlanError::VerificationFailed | DesktopChatGptPlanError::Response(_) => {
                Self::Verification
            }
            DesktopChatGptPlanError::Authentication(error)
            | DesktopChatGptPlanError::Provider(freely_llm::ChatGptPlanError::Account(error)) => {
                match error {
                    ChatGptAuthError::PlanApprovalRequired => Self::ApprovalRequired,
                    ChatGptAuthError::PlanPermissionMissing => Self::PermissionMissing,
                    ChatGptAuthError::SessionExpired => Self::SignInRequired,
                    ChatGptAuthError::Denied => Self::BrowserCancelled,
                    ChatGptAuthError::TimedOut => Self::TimedOut,
                    _ => Self::Unexpected,
                }
            }
            DesktopChatGptPlanError::Provider(_) => Self::Unexpected,
        }
    }
}

impl ChatGptSettings {
    fn update_selection(&mut self, settings: &DesktopSettings) {
        self.selected = settings.chatgpt_answer.clone();
        self.pending_registration = settings
            .chatgpt
            .as_ref()
            .and_then(|metadata| metadata.pending_registration())
            .is_some();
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
                .is_some_and(|desktop| desktop.meeting.is_none() && !desktop.stopping)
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
        let Some(desktop) = self
            .desktop
            .as_ref()
            .filter(|desktop| desktop.meeting.is_none() && !desktop.stopping)
        else {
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
            let attempt = plan.begin(choice).await?;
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
        Command::DiscardPending => {
            let registration = plan.registrations()?.ok_or(Failure::PendingMissing)?;
            let pending = registration
                .pending_registration()
                .ok_or(Failure::PendingMissing)?;
            plan.cancel_pending(registration.host_id(), pending)?;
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

pub(super) fn render(settings: &ChatGptSettings, style: Style, cx: &Context<SetupWindow>) -> Div {
    let mut view = style
        .box_()
        .child(style.t("ChatGPT plan", "План ChatGPT"))
        .child(style.muted(style.t(
            "Sign in through ChatGPT, allow this account’s plan, then choose a model.",
            "Войдите через ChatGPT, разрешите использование плана аккаунта и выберите модель.",
        )))
        .when_some(settings.selected.as_ref(), |row, selected| {
            row.child(style.muted(format!(
                "{} · {}",
                style.t("Saved ChatGPT model", "Сохранённая модель ChatGPT"),
                selected.model_slug
            )))
        })
        .when_some(settings.notice, |row, notice| {
            row.child(style.muted(notice.label(style)))
        })
        .when_some(settings.error, |row, error| {
            row.child(style.muted(error.label(style)))
        });
    if let Some(job) = &settings.job {
        let progress = match job.mode {
            Operation::Working => {
                style.t("Checking ChatGPT settings…", "Проверяем настройки ChatGPT…")
            }
            Operation::Browser => style.t(
                "Complete sign-in in your browser.",
                "Завершите вход в браузере.",
            ),
        };
        view = view
            .child(style.muted(progress))
            .when(job.abort.is_some(), |view| {
                view.child(style.control(
                    cx,
                    "chatgpt-settings-cancel",
                    style.t("Cancel sign-in", "Отменить вход"),
                    false,
                    SetupWindow::cancel_chatgpt_operation,
                ))
            });
    } else {
        view = view.child(render_accounts(settings, style, cx));
        if let Some(account) = &settings.account {
            view = view.child(render_account(settings, account, style, cx));
        }
    }
    view.child(style.control(
        cx,
        "chatgpt-settings-back",
        style.t("Back to answer settings", "К настройкам ответов"),
        false,
        SetupWindow::close_chatgpt_settings,
    ))
}

fn render_accounts(settings: &ChatGptSettings, style: Style, cx: &Context<SetupWindow>) -> Div {
    let mut row = div().flex().flex_wrap().gap_2();
    if settings.pending_registration {
        row = row
            .child(style.control(
                cx,
                "chatgpt-resume-pending",
                style.t("Resume sign-in", "Продолжить вход"),
                true,
                |view, cx| {
                    view.run_chatgpt_command(
                        Command::SignIn(DesktopChatGptSignInChoice::ResumePending),
                        cx,
                    )
                },
            ))
            .child(style.control(
                cx,
                "chatgpt-discard-pending",
                style.t("Discard incomplete sign-in", "Удалить незавершённый вход"),
                false,
                |view, cx| view.run_chatgpt_command(Command::DiscardPending, cx),
            ));
    } else {
        row = row.child(style.control(
            cx,
            "chatgpt-sign-in",
            style.t(
                "Sign in to ChatGPT in browser",
                "Войти в ChatGPT в браузере",
            ),
            true,
            |view, cx| {
                view.run_chatgpt_command(
                    Command::SignIn(DesktopChatGptSignInChoice::NewAccount),
                    cx,
                )
            },
        ));
    }
    let mut content = div().flex().flex_col().gap_2().child(row);
    for (index, account_id) in settings.accounts.iter().copied().enumerate() {
        let display = account_id.simple().to_string();
        let label = format!("{} · {}", style.t("Account", "Аккаунт"), &display[..8]);
        content = content.child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(style.control(
                    cx,
                    ("chatgpt-profile", index),
                    label,
                    false,
                    move |view, cx| {
                        view.run_chatgpt_command(Command::Profile(account_id), cx);
                    },
                ))
                .child(style.control(
                    cx,
                    ("chatgpt-reauthorize", index),
                    style.t("Sign in again", "Войти снова"),
                    false,
                    move |view, cx| {
                        view.run_chatgpt_command(
                            Command::SignIn(DesktopChatGptSignInChoice::ExistingAccount(
                                account_id,
                            )),
                            cx,
                        )
                    },
                )),
        );
    }
    content
}

fn render_account(
    settings: &ChatGptSettings,
    account: &DesktopChatGptAccount,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let account_id = account.account_id;
    let name = match (&account.display_name, &account.email) {
        (Some(name), Some(email)) => format!("{name} · {email}"),
        (Some(label), None) | (None, Some(label)) => label.clone(),
        (None, None) => format!(
            "{} · {account_id}",
            style.t("Signed-in account", "Аккаунт с выполненным входом")
        ),
    };
    let mut actions = div().flex().flex_wrap().gap_2();
    if account.plan_permission_granted {
        actions = actions.child(style.control(
            cx,
            "chatgpt-load-catalog",
            style.t("Load model catalog", "Загрузить каталог моделей"),
            false,
            move |view, cx| view.run_chatgpt_command(Command::Catalog(account_id), cx),
        ));
        if account.plan_use_approved {
            actions = actions.child(style.control(
                cx,
                "chatgpt-withdraw-plan",
                style.t(
                    "Withdraw plan approval",
                    "Отозвать согласие на использование плана",
                ),
                false,
                move |view, cx| view.run_chatgpt_command(Command::Withdraw(account_id), cx),
            ));
        } else {
            actions = actions.child(style.control(
                cx,
                "chatgpt-approve-plan",
                style.t(
                    "Allow Freely to use this plan",
                    "Разрешить Freely использовать этот план",
                ),
                true,
                move |view, cx| view.run_chatgpt_command(Command::Approve(account_id), cx),
            ));
        }
    } else {
        actions = actions.child(style.muted(style.t(
            "The account did not grant access to ChatGPT plan usage.",
            "Аккаунт не предоставил доступ к использованию плана ChatGPT.",
        )));
    }
    actions = actions.child(style.control(
        cx,
        "chatgpt-disconnect",
        style.t("Disconnect this account", "Отключить этот аккаунт"),
        false,
        move |view, cx| view.run_chatgpt_command(Command::Disconnect(account_id), cx),
    ));
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(name)
        .child(actions)
        .when(!settings.models.is_empty(), |row| {
            row.child(render_models(settings, account_id, style, cx))
        })
}

fn render_models(
    settings: &ChatGptSettings,
    account_id: Uuid,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let start = settings.page * PAGE_SIZE;
    let end = (start + PAGE_SIZE).min(settings.models.len());
    let mut content = div().flex().flex_col().gap_2().child(style.muted(style.t(
        "Verify and use sends a short test that counts toward the selected ChatGPT plan’s limits.",
        "Команда «Проверить и использовать» отправляет короткий тест, который учитывается в лимитах выбранного плана ChatGPT.",
    )));
    for (index, model) in settings.models[start..end].iter().enumerate() {
        let slug = model.slug.clone();
        let selected = settings.selected.as_ref().is_some_and(|selected| {
            selected.account_id == account_id && selected.model_slug == slug
        });
        content = content.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(style.muted(format!("{} · {}", model.display_name, slug)))
                .child(style.control(
                    cx,
                    ("chatgpt-verify-model", start + index),
                    style.t("Verify and use", "Проверить и использовать"),
                    selected,
                    move |view, cx| {
                        view.run_chatgpt_command(Command::Select(account_id, slug.clone()), cx)
                    },
                )),
        );
    }
    content.child(
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .when(start > 0, |row| {
                row.child(style.control(
                    cx,
                    "chatgpt-previous-models",
                    style.t("Previous models", "Предыдущие модели"),
                    false,
                    |view, cx| {
                        if let Some(settings) = view.chatgpt_settings.as_mut() {
                            settings.page = settings.page.saturating_sub(1);
                            cx.notify();
                        }
                    },
                ))
            })
            .when(end < settings.models.len(), |row| {
                row.child(style.control(
                    cx,
                    "chatgpt-next-models",
                    style.t("Next models", "Следующие модели"),
                    false,
                    |view, cx| {
                        if let Some(settings) = view.chatgpt_settings.as_mut() {
                            if (settings.page + 1) * PAGE_SIZE < settings.models.len() {
                                settings.page += 1;
                                cx.notify();
                            }
                        }
                    },
                ))
            }),
    )
}

impl Notice {
    fn label(self, style: Style) -> &'static str {
        match self {
            Self::SignedIn => style.t("ChatGPT account verified.", "Аккаунт ChatGPT проверен."),
            Self::PlanApproved => style.t("Plan usage approved.", "Использование плана разрешено."),
            Self::PlanWithdrawn => style.t(
                "Plan approval withdrawn.",
                "Согласие на использование плана отозвано.",
            ),
            Self::Selected { cleanup_failed: true } => style.t(
                "ChatGPT plan is selected. Windows could not remove the previous answer API key.",
                "Выбрана подписка ChatGPT. Windows не удалось удалить прежний ключ API для ответов.",
            ),
            Self::Selected { cleanup_failed: false } => style.t(
                "Verified ChatGPT plan model saved for the next meeting.",
                "Проверенная модель плана ChatGPT сохранена для следующей встречи.",
            ),
            Self::RemoteSignOut => {
                style.t("ChatGPT account disconnected.", "Аккаунт ChatGPT отключён.")
            }
            Self::LocalSignOut => style.t(
                "Disconnected locally. Check ChatGPT settings for remote sessions.",
                "Аккаунт отключён локально. Проверьте активные сессии в настройках ChatGPT.",
            ),
            Self::PendingDiscarded => style.t(
                "Incomplete sign-in discarded.",
                "Незавершённый вход удалён.",
            ),
        }
    }
}

impl Failure {
    fn label(self, style: Style) -> &'static str {
        match self {
            Self::Settings => style.t("Could not read or save ChatGPT settings.", "Не удалось прочитать или сохранить настройки ChatGPT."),
            Self::Credentials => style.t("Could not access the protected account. Sign in again or close its active meeting.", "Не удалось получить доступ к защищённому аккаунту. Войдите снова или завершите текущую встречу."),
            Self::SignInRequired => style.t("Sign in to the selected ChatGPT account.", "Войдите в выбранный аккаунт ChatGPT."),
            Self::ApprovalRequired => style.t("Allow Freely to use the selected plan first.", "Сначала разрешите Freely использовать выбранный план."),
            Self::PermissionMissing => style.t("The account did not grant plan access.", "Аккаунт не предоставил доступ к плану."),
            Self::PendingExists => style.t("Resume or discard the incomplete sign-in first.", "Сначала продолжите или удалите незавершённый вход."),
            Self::PendingMissing => style.t("That unfinished sign-in is no longer available.", "Этот незавершённый вход уже недоступен."),
            Self::Changed => style.t("The account or selected route changed. Reload the settings and try again.", "Аккаунт или выбранный маршрут изменился. Откройте настройки снова и повторите."),
            Self::Verification => style.t("The selected model failed the test. Check your plan and choose a model from its catalog.", "Выбранная модель не прошла проверку. Проверьте план и выберите модель из его каталога."),
            Self::BrowserCancelled => style.t("ChatGPT sign-in was cancelled.", "Вход в ChatGPT отменён."),
            Self::BrowserLaunch => style.t("Could not open the browser for ChatGPT sign-in.", "Не удалось открыть браузер для входа в ChatGPT."),
            Self::TimedOut => style.t("ChatGPT sign-in timed out. Try again.", "Время ожидания входа в ChatGPT истекло. Повторите попытку."),
            Self::Unexpected => style.t("ChatGPT could not complete the operation. Try again.", "Не удалось завершить операцию ChatGPT. Повторите попытку."),
        }
    }
}
