//! Account controls and localized status messages. Clicks capture the account
//! or pending registration displayed in this render pass.
use super::super::view::Style;
use super::{ChatGptSettings, Command, Failure, Notice, Operation, SetupWindow, SignIn};
use freely_desktop::chatgpt_plan::DesktopChatGptAccount;
use gpui::{div, prelude::*, Context, Div};
use uuid::Uuid;

const PAGE_SIZE: usize = 12;

pub(in super::super) fn render(
    settings: &ChatGptSettings,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let mut view = style
        .card()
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
            Operation::Saving => style.t(
                "Updating the ChatGPT connection…",
                "Обновляем подключение ChatGPT…",
            ),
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
    let done = matches!(settings.notice, Some(Notice::Selected { .. }));
    view.when(!settings.saving(), |view| {
        view.child(style.control(
            cx,
            "chatgpt-settings-back",
            if done {
                style.t("Done", "Готово")
            } else {
                style.t("Back to answer settings", "К настройкам ответов")
            },
            done,
            SetupWindow::close_chatgpt_settings,
        ))
    })
}

fn render_accounts(settings: &ChatGptSettings, style: Style, cx: &Context<SetupWindow>) -> Div {
    let mut row = div().flex().flex_wrap().gap_2();
    if let Some(pending) = &settings.pending_registration {
        let resume = pending.clone();
        let discard = pending.clone();
        row = row
            .child(style.control(
                cx,
                "chatgpt-resume-pending",
                style.t("Resume sign-in", "Продолжить вход"),
                true,
                move |view, cx| {
                    view.run_chatgpt_command(Command::SignIn(SignIn::Resume(resume.clone())), cx)
                },
            ))
            .child(style.control(
                cx,
                "chatgpt-discard-pending",
                style.t("Discard incomplete sign-in", "Удалить незавершённый вход"),
                false,
                move |view, cx| {
                    view.run_chatgpt_command(Command::DiscardPending(discard.clone()), cx)
                },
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
            |view, cx| view.run_chatgpt_command(Command::SignIn(SignIn::New), cx),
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
                    settings.focused_account == Some(account_id),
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
                        view.run_chatgpt_command(Command::SignIn(SignIn::Existing(account_id)), cx)
                    },
                ))
                .when(
                    settings.account.is_none() && settings.focused_account == Some(account_id),
                    |row| {
                        row.child(style.control(
                            cx,
                            ("chatgpt-disconnect-account", index),
                            style.t("Disconnect this account", "Отключить этот аккаунт"),
                            false,
                            move |view, cx| {
                                view.run_chatgpt_command(Command::Disconnect(account_id), cx)
                            },
                        ))
                    },
                ),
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
        if account.plan_use_approved {
            actions = actions.child(style.control(
                cx,
                "chatgpt-load-catalog",
                style.t("Load model catalog", "Загрузить каталог моделей"),
                true,
                move |view, cx| view.run_chatgpt_command(Command::Catalog(account_id), cx),
            ));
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
        .when(
            settings.approved(account_id) && !settings.models.is_empty(),
            |row| row.child(render_models(settings, account_id, style, cx)),
        )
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
            Self::NoModels => style.t(
                "This account has no available models. Check its plan or choose another account.",
                "В этом аккаунте нет доступных моделей. Проверьте план или выберите другой аккаунт.",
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
            Self::ClientRejected => style.t("ChatGPT rejected this registration. Discard any incomplete sign-in and start a new one.", "ChatGPT отклонил регистрацию. Удалите незавершённый вход, если он есть, и начните новый."),
            Self::SignOutPending => style.t("Choose Disconnect to finish signing out, then sign in again.", "Нажмите «Отключить», чтобы завершить выход, затем войдите снова."),
            Self::InvalidIdentity => style.t("ChatGPT could not verify this identity. Sign in with the selected account.", "Не удалось подтвердить личность в ChatGPT. Войдите в выбранный аккаунт."),
            Self::AccessDenied => style.t("ChatGPT denied access. Check your plan and reload the account’s models.", "ChatGPT отказал в доступе. Проверьте план и обновите список моделей аккаунта."),
            Self::ModelUnavailable => style.t("This model is unavailable. Reload the account’s models and choose another.", "Эта модель недоступна. Обновите список моделей аккаунта и выберите другую."),
            Self::ApprovalRequired => style.t("Allow Freely to use the selected plan first.", "Сначала разрешите Freely использовать выбранный план."),
            Self::PermissionMissing => style.t("The account did not grant plan access.", "Аккаунт не предоставил доступ к плану."),
            Self::PendingExists => style.t("Resume or discard the incomplete sign-in first.", "Сначала продолжите или удалите незавершённый вход."),
            Self::PendingMissing => style.t("That unfinished sign-in is no longer available.", "Этот незавершённый вход уже недоступен."),
            Self::Changed => style.t("The account or selected route changed. Reload the settings and try again.", "Аккаунт или выбранный маршрут изменился. Откройте настройки снова и повторите."),
            Self::Verification => style.t("The selected model failed the test. Check your plan and choose a model from its catalog.", "Выбранная модель не прошла проверку. Проверьте план и выберите модель из его каталога."),
            Self::BrowserCancelled => style.t("ChatGPT sign-in was cancelled.", "Вход в ChatGPT отменён."),
            Self::BrowserLaunch => style.t("Could not open the browser for ChatGPT sign-in.", "Не удалось открыть браузер для входа в ChatGPT."),
            Self::TimedOut => style.t("The ChatGPT request timed out. Try again.", "Время ожидания ответа ChatGPT истекло. Повторите попытку."),
            Self::Connection => style.t("Could not connect to ChatGPT. Check your connection and try again.", "Не удалось подключиться к ChatGPT. Проверьте соединение и повторите попытку."),
            Self::RateLimited => style.t("ChatGPT has limited requests. Try again later.", "ChatGPT ограничил число запросов. Повторите попытку позже."),
            Self::Unexpected => style.t("ChatGPT could not complete the operation. Try again.", "Не удалось завершить операцию ChatGPT. Повторите попытку."),
        }
    }
}
