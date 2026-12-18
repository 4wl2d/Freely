use super::{AccountAction, Action, ChatGptSettingsPanel, Failure, Notice, Operation, PAGE_SIZE};
use crate::native::meeting_accessibility::{Choice, Frame, Target};
use crate::view::{option, sharing_control, sharing_text, text, PanelView};
use crate::Message;
use freely_mac_host::protocol::MeetingLanguage;
use gpui::{div, prelude::*, rgb, Context, Div, ElementId, SharedString, Stateful};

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
        Notice::Failed(Failure::SignedBuildRequired) => tr(
            "Freely could not verify its ChatGPT helpers.",
            "Freely не удалось проверить компоненты ChatGPT.",
        ),
        Notice::Failed(Failure::Denied) => tr(
            "ChatGPT sign-in was declined. Sign in again to continue.",
            "Вход в ChatGPT отклонён. Чтобы продолжить, войдите снова.",
        ),
        Notice::Failed(Failure::ClientRejected) => tr(
            "ChatGPT rejected this registration. Remove any pending registration and start a new sign-in.",
            "ChatGPT отклонил регистрацию. Удалите незавершённую регистрацию, если она есть, и начните новый вход.",
        ),
        Notice::Failed(Failure::TimedOut) => tr(
            "The ChatGPT request timed out. Try again.",
            "Время ожидания ответа ChatGPT истекло. Повторите попытку.",
        ),
        Notice::Failed(Failure::InvalidIdentity) => tr(
            "ChatGPT could not verify this identity. Sign in with the selected account.",
            "Не удалось подтвердить личность в ChatGPT. Войдите в выбранный аккаунт.",
        ),
        Notice::Failed(Failure::SignOutPending) => tr(
            "Choose Disconnect to finish signing out, then sign in again.",
            "Нажмите «Отключить», чтобы завершить выход, затем войдите снова.",
        ),
        Notice::Failed(Failure::AccessDenied) => tr(
            "ChatGPT denied access. Check your plan and reload the account’s models.",
            "ChatGPT отказал в доступе. Проверьте план и обновите список моделей аккаунта.",
        ),
        Notice::Failed(Failure::ModelUnavailable) => tr(
            "This model is unavailable. Reload the account’s models and choose another.",
            "Эта модель недоступна. Обновите список моделей аккаунта и выберите другую.",
        ),
        Notice::Failed(Failure::Verification) => tr(
            "The test ended without a complete answer. Try again or choose another model.",
            "Проверка завершилась без полного ответа. Повторите попытку или выберите другую модель.",
        ),
        Notice::Failed(Failure::RequestRejected) => tr(
            "ChatGPT rejected the test request. Reload models and choose another model.",
            "ChatGPT отклонил тестовый запрос. Обновите список и выберите другую модель.",
        ),
        Notice::Failed(Failure::MalformedStream) => tr(
            "Freely couldn’t read the response from ChatGPT. Try another model.",
            "Freely не удалось прочитать ответ ChatGPT. Попробуйте другую модель.",
        ),
        Notice::Failed(Failure::GenerationFailed) => tr(
            "ChatGPT couldn’t generate the test answer. Check usage limits or try again later.",
            "ChatGPT не смог ответить на тестовый запрос. Проверьте лимиты или повторите попытку позже.",
        ),
        Notice::Failed(Failure::Settings) => tr(
            "Freely couldn’t read or save your settings. Reopen settings and check the saved model.",
            "Не удалось прочитать или сохранить настройки. Откройте настройки ещё раз и проверьте сохранённую модель.",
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
        Notice::Failed(Failure::Connection) => tr(
            "Could not reach ChatGPT. Check your connection and try again.",
            "Не удалось связаться с ChatGPT. Проверьте подключение и повторите попытку.",
        ),
        Notice::Failed(Failure::CallbackUnavailable) => tr(
            "Could not start the local browser callback. Close other sign-in attempts and try again.",
            "Не удалось запустить локальный обработчик входа. Завершите другие попытки входа и повторите.",
        ),
        Notice::Failed(Failure::Vault) => tr(
            "Freely couldn’t open the saved sign-in. Select your account and request Keychain access, or use Continue with ChatGPT.",
            "Не удалось открыть сохранённые данные входа. Выберите аккаунт и запросите доступ к Связке ключей или нажмите «Продолжить с ChatGPT».",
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
    option(id, label, selected).on_click(cx.listener(move |view, _, _, _| {
        let _ = view.send.send(Message::ChatGptSettings(action.clone()));
    }))
}

pub(crate) fn render(
    settings: &ChatGptSettingsPanel,
    language: MeetingLanguage,
    accessibility: Option<&Frame>,
    cx: &Context<PanelView>,
) -> Div {
    let tr = |en, ru| text(language, en, ru);
    let idle = settings.pending.is_none();
    let button = |id: &'static str, title: &'static str, emphatic, action| {
        sharing_control(
            cx,
            accessibility,
            id,
            title,
            emphatic,
            Choice::ChatGpt(action),
        )
    };
    let content = div()
        .flex()
        .flex_col()
        .flex_none()
        .gap_3()
        .child(sharing_text(accessibility, Target::ChatGptDisclosure, tr("ChatGPT plan", "План ChatGPT"), if settings.signed_build_required {
            tr("Freely couldn’t verify its helpers. Reinstall the complete app from GitHub, choose another provider or use transcription only.",
               "Не удалось проверить компоненты Freely. Переустановите приложение целиком из релиза на GitHub, выберите другой сервис или только расшифровку.")
        } else {
            tr("Sign in through ChatGPT, then approve plan use and choose a model. Tests and meeting answers count toward your plan limits.",
               "Войдите через ChatGPT, разрешите использование плана и выберите модель. Проверки и ответы на встречах расходуют лимит плана.")
        }.into()))
        .when_some(settings.selected.as_ref(), |body, selected| {
            let label = if settings.rejected() {
                tr("Verify again", "Проверьте снова")
            } else {
                tr("Saved model", "Сохранённая модель")
            };
            body.child(format!("{label} · {}", selected.model_slug))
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
                    .child(button("chatgpt-cancel-sign-in", tr("Cancel sign-in", "Отменить вход"), false, Action::CancelSignIn(pending.id))),
                Operation::Verify { .. } => body,
                _ => body.child(tr("Working with ChatGPT…", "Выполняем действие ChatGPT…")),
            }
        })
        .when(idle, |body| {
            body.child(div().flex().flex_wrap().gap_2()
                .child(button("chatgpt-refresh", tr("Refresh accounts", "Обновить аккаунты"), false, Action::Refresh))
                .when(!settings.accounts.is_empty() && !settings.signed_build_required, |actions| {
                    actions.child(button("chatgpt-usage", tr("Manage usage", "Управление лимитами"), false, Action::ManageUsage))
                })
                .when(settings.registration_prompt.is_none() && !settings.signed_build_required, |actions| {
                    actions.child(button("chatgpt-sign-in", tr("Continue with ChatGPT", "Продолжить с ChatGPT"), settings.accounts.is_empty(), Action::NewAccount))
                })
                .when_some(settings.registration_prompt.filter(|_| !settings.signed_build_required), |actions, request_id| {
                    actions
                        .child(button("chatgpt-resume-sign-in", tr("Resume sign-in", "Продолжить вход"), true, Action::ResumePending(request_id)))
                        .child(button("chatgpt-remove-pending", tr("Remove pending registration", "Удалить незавершённую регистрацию"), false, Action::RemovePendingRegistration(request_id)))
                }))
                .when(!settings.accounts.is_empty() && !settings.signed_build_required, |body| {
                    body.child(div().flex().flex_wrap().gap_2().children(
                        settings.accounts.iter().enumerate().map(|(index, id)| {
                            sharing_control(cx, accessibility, format!("chatgpt-account-{index}"), format!("{} {} · {}", tr("Account", "Аккаунт"), index + 1, id.chars().take(8).collect::<String>()),
                                settings.focused_account.as_ref() == Some(id), Choice::ChatGpt(Action::Profile(id.clone())))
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
        .when_some(settings.focused_account.as_ref().filter(|_| idle && !settings.signed_build_required), |body, account| {
            let scoped = |action| Action::ForAccount(account.clone(), action);
            body.child(div().flex().flex_wrap().gap_2()
                .when(matches!(settings.notice, Some(Notice::Failed(Failure::Vault))), |actions| {
                    actions.child(button("chatgpt-keychain", tr("Request Keychain access", "Запросить доступ к Связке ключей"), true, scoped(AccountAction::RequestKeychainAccess)))
                })
                .child(button("chatgpt-reauthorize", tr("Sign in again", "Войти снова"), settings.profile.is_none(), scoped(AccountAction::Reauthorize)))
                .child(button("chatgpt-disconnect", tr("Disconnect", "Отключить"), false, scoped(AccountAction::Disconnect)))
                .when(settings.profile.as_ref().is_some_and(|p| p.permission && !p.approved), |actions| {
                    actions.child(button("chatgpt-approve", tr("Approve use of this ChatGPT plan", "Разрешить использование этого плана ChatGPT"), true, scoped(AccountAction::Approve)))
                })
                .when(settings.plan_approved(), |actions| {
                    actions.child(button("chatgpt-catalog", tr("Load account models", "Загрузить модели аккаунта"), settings.catalog.is_none(), scoped(AccountAction::Catalog)))
                }))
        })
        .when_some(settings.catalog.as_ref().zip(settings.focused_account.as_ref()), |body, (models, account_id)| {
            let scoped = |action| Action::ForAccount(account_id.clone(), action);
            if models.is_empty() {
                return body.child(tr("No models are available for this account.", "Для этого аккаунта нет доступных моделей."));
            }
            body.child(div().text_sm().child(tr(
                "The test uses a short sample and counts toward your plan limits. Meeting answers share the relevant transcript with ChatGPT.",
                "Проверка отправляет короткий пример и учитывается в лимитах плана. Для ответов ChatGPT получит нужные фрагменты расшифровки встречи.",
            )))
            .child(div().flex().flex_col().gap_1().children(
                models.iter().enumerate().skip(settings.page * PAGE_SIZE).take(PAGE_SIZE).map(|(index, model)| {
                    let label = format!("{} · {}", model.display_name, model.slug);
                    let selected = settings.model.as_ref() == Some(&model.slug);
                    if idle {
                        sharing_control(cx, accessibility, format!("chatgpt-model-{index}"), label, selected,
                            Choice::ChatGpt(scoped(AccountAction::Model(model.slug.clone()))))
                    } else {
                        option(("chatgpt-model", index), label, selected).tab_stop(false).cursor_default()
                    }
                }),
            ))
                .when(idle, |body| {
                    body.child(div().flex().flex_wrap().gap_2()
                        .when(settings.page > 0, |actions| actions.child(button(
                            "chatgpt-prev", tr("Previous models", "Предыдущие модели"), false,
                            scoped(AccountAction::Page(settings.page.saturating_sub(1))),
                        )))
                        .when(settings.page + 1 < settings.page_count(), |actions| actions.child(button(
                            "chatgpt-next", tr("Next models", "Следующие модели"), false,
                            scoped(AccountAction::Page(settings.page + 1)),
                        )))
                    )
                })
        });

    let status = match settings.pending.as_ref().map(|p| &p.operation) {
        Some(Operation::Verify { .. }) => {
            Some(tr("Testing model…", "Проверяем модель…").to_owned())
        }
        _ => settings
            .notice
            .map(|notice| notice_label(notice, language).to_owned()),
    };
    let test = settings
        .focused_account
        .as_ref()
        .zip(settings.model.as_ref())
        .filter(|_| idle && settings.plan_approved());

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .gap_3()
        .tab_group()
        .on_key_down(crate::view::navigate_tab)
        .child(
            div()
                .id("chatgpt-settings-content")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(content),
        )
        .when_some(status, |body, status| {
            body.child(
                sharing_text(
                    accessibility,
                    Target::ChatGptStatus,
                    tr("ChatGPT connection", "Подключение ChatGPT"),
                    status,
                )
                .flex_none()
                .text_sm()
                .text_color(rgb(crate::appearance::colors().muted)),
            )
        })
        .when(!settings.saving(), |body| {
            let saved = matches!(
                settings.notice,
                Some(Notice::Selected | Notice::CleanupWarning)
            );
            body.child(
                div()
                    .flex()
                    .flex_none()
                    .gap_2()
                    .when_some(test, |actions, (account, slug)| {
                        actions.child(
                            sharing_control(
                                cx,
                                accessibility,
                                "chatgpt-verify-and-select",
                                format!(
                                    "{} · {slug}",
                                    tr("Test and select", "Проверить и выбрать")
                                ),
                                !saved,
                                Choice::ChatGpt(Action::ForAccount(
                                    account.clone(),
                                    AccountAction::Verify(slug.clone()),
                                )),
                            )
                            .flex_1()
                            .min_w_0(),
                        )
                    })
                    .child(
                        button(
                            "chatgpt-settings-back",
                            tr("Meeting setup", "К подготовке"),
                            saved,
                            Action::Close,
                        )
                        .flex_none(),
                    ),
            )
        })
}
