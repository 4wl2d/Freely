use super::{Action, ApiAnswers, Failure, Status, PAGE_SIZE};
use crate::appearance::{scaled_length, PANEL_GAP};
use crate::appearance::{ENDPOINT_FIELD_HEIGHT, ENDPOINT_LABEL_WIDTH, PROFILE_ROW_HEIGHT};
use crate::native::meeting_accessibility::{Choice, Frame, Target};
use crate::view::{option, text, PanelView};
use crate::Message;
use freely_mac_host::protocol::MeetingLanguage;
use freely_storage::ApiAnswerProvider;
use gpui::{div, prelude::*, px, rgb, Context, Div};

pub(crate) fn render(
    api: &ApiAnswers,
    language: MeetingLanguage,
    accessibility: Option<&Frame>,
    cx: &Context<PanelView>,
) -> Div {
    let tr = |en, ru| text(language, en, ru);
    let control = |id: &'static str, label: &'static str, selected, action| {
        crate::view::sharing_control(
            cx,
            accessibility,
            id,
            label,
            selected,
            Choice::ApiAnswer(action),
        )
    };
    let probe = api.image_probe_target(api.revision);
    let disclosure = tr(
        "The image test sends a synthetic picture to the saved model and uses API billing.",
        "Проверка отправляет тестовое изображение в сохранённую модель и оплачивается по тарифу API.",
    );
    let accessible_text = |target, label: &'static str, value: String| {
        div()
            .text_sm()
            .child(value.clone())
            .when_some(accessibility, |row, frame| {
                row.relative()
                    .child(frame.marker(target, label.into(), Some(value)))
            })
    };
    let mut choices = div()
        .flex()
        .flex_none()
        .gap_2()
        .h(scaled_length(PROFILE_ROW_HEIGHT));
    if !matches!(api.status, Status::Saving(_)) {
        choices = choices.child(control(
            "api-answer-back",
            tr("Back", "Назад"),
            false,
            Action::Back,
        ));
    }
    choices =
        choices.child(
            div()
                .id("api-answer-providers")
                .flex()
                .flex_1()
                .min_w_0()
                .overflow_x_scroll()
                .gap_2()
                .children(ApiAnswerProvider::ALL.into_iter().enumerate().map(
                    |(index, provider)| {
                        let label = provider.label();
                        if api.busy() || api.requires_reload() {
                            option(label, label, api.provider == provider).flex_none()
                        } else {
                            crate::view::sharing_control(
                                cx,
                                accessibility,
                                format!("api-provider-{index}"),
                                label,
                                api.provider == provider,
                                Choice::ApiAnswer(Action::Provider(provider)),
                            )
                            .flex_none()
                        }
                    },
                )),
        );
    let key_row = div()
        .flex()
        .flex_none()
        .h(scaled_length(ENDPOINT_FIELD_HEIGHT))
        .items_center()
        .child(
            control(
                "focus-api-key",
                tr("API key", "Ключ API"),
                false,
                Action::FocusKey,
            )
            .w(scaled_length(ENDPOINT_LABEL_WIDTH)),
        );
    let mut body = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .gap(px(PANEL_GAP))
        .tab_group()
        .on_key_down(crate::view::navigate_tab)
        .child(choices)
        .when(
            api.credentials.is_none() && !api.busy() && !api.requires_reload(),
            |body| body.child(key_row),
        )
        .child(accessible_text(
            Target::ApiDisclosure,
            tr("API access and billing", "Доступ и оплата API"),
            format!("{} · {}", api.provider.label(), tr(
                "Loading models sends your key. The test uses a short sample. Answers share relevant meeting text. API charges apply.",
                "При загрузке моделей передаётся ключ. Тест отправляет короткий пример, ответы — нужный текст встречи. API оплачивается отдельно.",
            )),
        ))
        .when_some(api.saved.as_ref(), |body, saved| {
            let description = format!(
                "{} · {} · {}",
                tr("Saved", "Сохранено"),
                saved.provider.label(),
                saved.model
            );
            body.child(accessible_text(
                Target::ApiSavedModel,
                tr("Saved API model", "Сохранённая модель API"),
                description,
            )).when(
                saved.image_input_verified() && !api.rejected(),
                |body| {
                    body.child(accessible_text(
                        Target::ApiImageStatus,
                        tr("Image input", "Приём изображений"),
                        tr("Image input verified", "Приём изображений проверен").into(),
                    ))
                },
            )
        })
        .when(probe.is_some(), |body| {
            body.child(div().text_sm().child(disclosure))
        });
    let status = if api.rejected() && matches!(api.status, Status::Idle) && api.models.is_empty() {
        Some(tr(
            "Load models and run a new test to reconnect.",
            "Чтобы восстановить доступ, загрузите список моделей и повторите проверку.",
        ))
    } else {
        status_text(&api.status, language)
    };
    if let Some(status) = status {
        body = body.child(
            accessible_text(
                Target::ApiProbeStatus,
                tr("Connection test", "Проверка подключения"),
                status.into(),
            )
            .text_color(rgb(crate::appearance::colors().muted)),
        );
    }
    if !api.models.is_empty() {
        let start = api.page * PAGE_SIZE;
        let end = (start + PAGE_SIZE).min(api.models.len());
        body = body.child(
            div()
                .id("api-answer-models")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .gap_1()
                .children(
                    api.models[start..end]
                        .iter()
                        .enumerate()
                        .map(|(offset, model)| {
                            let index = start + offset;
                            let id = format!("api-model-{index}");
                            if api.busy() {
                                option(
                                    gpui::SharedString::from(id),
                                    model.clone(),
                                    api.selected == Some(index),
                                )
                            } else {
                                crate::view::sharing_control(
                                    cx,
                                    accessibility,
                                    id,
                                    model.clone(),
                                    api.selected == Some(index),
                                    Choice::ApiAnswer(Action::SelectModel {
                                        revision: api.revision,
                                        index,
                                    }),
                                )
                            }
                        }),
                ),
        );
    }
    if api.busy() || api.requires_reload() {
        return body;
    }
    let mut controls = div().flex().flex_wrap().flex_none().gap_2();
    if api.models.is_empty() {
        controls = controls.child(control(
            "api-answer-load",
            if api.credentials.is_some() {
                tr("Retry loading models", "Повторить загрузку моделей")
            } else {
                tr("Load models", "Загрузить модели")
            },
            true,
            Action::LoadModels(api.revision),
        ));
    }
    if api.credentials.is_some() {
        controls = controls.child(control(
            "api-answer-reset",
            tr("Use another key", "Использовать другой ключ"),
            false,
            Action::UseAnotherKey,
        ));
        if api.page > 0 {
            controls = controls.child(control(
                "api-answer-prev",
                tr("Previous models", "Предыдущие модели"),
                false,
                Action::Page {
                    revision: api.revision,
                    page: api.page - 1,
                },
            ));
        }
        if (api.page + 1) * PAGE_SIZE < api.models.len() {
            controls = controls.child(control(
                "api-answer-next",
                tr("Next models", "Следующие модели"),
                false,
                Action::Page {
                    revision: api.revision,
                    page: api.page + 1,
                },
            ));
        }
        if let Some(index) = api.selected {
            controls = controls.child(control(
                "api-answer-verify",
                tr("Send test and save", "Отправить тест и сохранить"),
                true,
                Action::Verify {
                    revision: api.revision,
                    index,
                },
            ));
        }
    }
    if api.saved.is_some() {
        controls = controls.child(control(
            "api-answer-disconnect",
            tr("Disconnect", "Отключить"),
            false,
            Action::Disconnect(api.revision),
        ));
    }
    if let Some(saved) = probe {
        let label = tr("Test image input", "Проверить приём изображений");
        controls = controls.child(
            option("api-answer-verify-image", label, false)
                .when_some(accessibility, |button, frame| {
                    let name = format!(
                        "{label} · {} · {}. {disclosure}",
                        saved.provider.label(),
                        saved.model
                    );
                    button
                        .relative()
                        .child(frame.image_probe_marker(name, api.revision))
                })
                .on_click(cx.listener({
                    let revision = api.revision;
                    move |view, _, _, _| {
                        let _ = view
                            .send
                            .send(Message::ApiAnswer(Action::VerifyImage(revision)));
                    }
                })),
        );
    }
    body.child(controls)
}

fn status_text(status: &Status, language: MeetingLanguage) -> Option<&'static str> {
    let tr = |en, ru| text(language, en, ru);
    Some(match status {
        Status::Idle => return None,
        Status::Saved => tr("Test passed. The selected model is saved.", "Проверка пройдена. Выбранная модель сохранена."),
        Status::Loading => tr("Loading models…", "Загружаем список моделей…"),
        Status::Testing => tr(
            "Sending a short test prompt…",
            "Отправляем короткий тестовый запрос…",
        ),
        Status::TestingImage => tr(
            "Testing image input with a synthetic picture…",
            "Проверяем приём изображений с помощью тестовой картинки…",
        ),
        Status::Saving(_) => tr("Saving settings…", "Сохраняем настройки…"),
        Status::DurabilityWarning => tr(
            "The save is unconfirmed. Hide and reopen Freely to reload the selected model.",
            "Сохранение не подтверждено. Скройте и снова откройте Freely, чтобы проверить выбор.",
        ),
        Status::RetirementWarning => tr(
            "The unused credential could not be removed from Keychain.",
            "Не удалось удалить отключённый ключ из Связки ключей.",
        ),
        Status::Error(Failure::Connection(issue)) => freely_desktop::answer_check::message(*issue, language == MeetingLanguage::Russian),
        Status::Error(Failure::EmptyCatalog) => tr(
            "This account lists no available models. Check model access with your provider.",
            "У этого аккаунта нет доступных моделей. Проверьте права доступа у провайдера.",
        ),
        Status::Error(Failure::Key) => {
            tr("Enter a valid API key.", "Введите действительный ключ API.")
        }
        Status::Error(Failure::Catalog) => tr(
            "No model list was returned. Check the API key and connection.",
            "Список моделей недоступен. Проверьте ключ API и подключение.",
        ),
        Status::Error(Failure::Verification) => tr(
            "The test request failed. Check model access and API billing.",
            "Тестовый запрос не прошёл. Проверьте доступ к модели и оплату API.",
        ),
        Status::Error(Failure::PendingKey) => tr(
            "Clear the new key to test the saved connection, or load models and save the new key first.",
            "Очистите поле ключа для проверки сохранённого подключения или загрузите модели и сохраните новый ключ.",
        ),
        Status::Error(Failure::ImageVerification) => tr(
            "The saved model did not pass the image test.",
            "Сохранённая модель не прошла проверку изображений.",
        ),
        Status::Error(Failure::Vault) => tr(
            "The credential could not be accessed. Unlock Keychain and retry.",
            "Не удалось использовать ключ. Разблокируйте Связку ключей и повторите попытку.",
        ),
        Status::Error(Failure::Publication) => tr(
            "Settings could not be saved. Check local storage and retry.",
            "Не удалось сохранить настройки. Проверьте локальное хранилище и повторите попытку.",
        ),
        Status::Error(Failure::PublicationCleanupFailed) => tr(
            "Settings could not be saved. An unused credential remains in Keychain.",
            "Не удалось сохранить настройки. В Связке ключей остался неиспользуемый ключ.",
        ),
        Status::Error(Failure::PublicationUnknown) => tr(
            "Hide and reopen Freely to confirm the saved answer connection.",
            "Скройте и снова откройте Freely, чтобы подтвердить сохранённое подключение.",
        ),
        Status::Error(Failure::ReloadCleanupFailed) => tr(
            "A key may remain in Keychain. Hide and reopen Freely to reload the selected model.",
            "Ключ мог остаться в Связке ключей. Скройте и снова откройте Freely для обновления настроек.",
        ),
        Status::Error(Failure::Worker) => tr(
            "The connection test could not start. Retry.",
            "Не удалось запустить проверку подключения. Повторите попытку.",
        ),
    })
}
