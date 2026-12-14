use super::{Action, ApiAnswers, Failure, Status, PAGE_SIZE};
use crate::appearance::{scaled_length, PANEL_GAP};
use crate::appearance::{ENDPOINT_FIELD_HEIGHT, ENDPOINT_LABEL_WIDTH, PROFILE_ROW_HEIGHT};
use crate::native::meeting_accessibility::{Frame, Target};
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
    let action = |action| {
        cx.listener(move |view, _, _, _| {
            let _ = view.send.send(Message::ApiAnswer(action));
        })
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
        choices = choices.child(
            option("api-answer-back", tr("Back", "Назад"), false).on_click(action(Action::Back)),
        );
    }
    choices = choices.child(
        div()
            .id("api-answer-providers")
            .flex()
            .flex_1()
            .min_w_0()
            .overflow_x_scroll()
            .gap_2()
            .children(ApiAnswerProvider::ALL.into_iter().map(|provider| {
                let item = option(provider.label(), provider.label(), api.provider == provider)
                    .flex_none();
                if api.busy() || api.requires_reload() {
                    item
                } else {
                    item.on_click(action(Action::Provider(provider)))
                }
            })),
    );
    let key_row = div()
        .flex()
        .flex_none()
        .h(scaled_length(ENDPOINT_FIELD_HEIGHT))
        .items_center()
        .child(
            option("focus-api-key", tr("API key", "Ключ API"), false)
                .w(scaled_length(ENDPOINT_LABEL_WIDTH))
                .on_click(action(Action::FocusKey)),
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
            api.models.is_empty() && !api.busy() && !api.requires_reload(),
            |body| body.child(key_row),
        )
        .child(div().text_sm().child(tr(
            "Freely sends the text needed for your answer to the selected provider. The provider bills API use.",
            "Freely отправляет выбранному поставщику текст, нужный для ответа. Использование API оплачивается у этого поставщика.",
        )))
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
                saved.image_input_verified(),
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
    if let Some(status) = status_text(&api.status, language) {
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
                            let expected_id = model.clone();
                            let item = option(
                                ("api-answer-model", index),
                                model.clone(),
                                api.selected == Some(index),
                            );
                            if api.busy() {
                                item
                            } else {
                                item.on_click(cx.listener(move |view, _, _, cx| {
                                    if let Some(api) = view.api_answers.as_mut().filter(|api| {
                                        !api.busy() && api.models.get(index) == Some(&expected_id)
                                    }) {
                                        api.selected = Some(index);
                                        cx.notify();
                                    }
                                }))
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
        controls = controls.child(
            option(
                "api-answer-load",
                tr("Load models", "Загрузить модели"),
                true,
            )
            .on_click(action(Action::LoadModels)),
        );
    } else {
        controls = controls.child(
            option(
                "api-answer-reset",
                tr("Use another key", "Использовать другой ключ"),
                false,
            )
            .on_click(action(Action::UseAnotherKey)),
        );
        if api.page > 0 {
            controls = controls.child(page_control(
                false,
                tr("Previous models", "Предыдущие модели"),
                cx,
            ));
        }
        if (api.page + 1) * PAGE_SIZE < api.models.len() {
            controls = controls.child(page_control(
                true,
                tr("Next models", "Следующие модели"),
                cx,
            ));
        }
        if api.selected.is_some() {
            controls = controls.child(
                option(
                    "api-answer-verify",
                    tr("Send test and save", "Отправить тест и сохранить"),
                    true,
                )
                .on_click(action(Action::Verify)),
            );
        }
    }
    if api.saved.is_some() {
        controls = controls.child(
            option(
                "api-answer-disconnect",
                tr("Disconnect", "Отключить"),
                false,
            )
            .on_click(action(Action::Disconnect)),
        );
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
                .on_click(action(Action::VerifyImage(api.revision))),
        );
    }
    body.child(controls)
}

fn page_control(next: bool, label: &'static str, cx: &Context<PanelView>) -> impl IntoElement {
    let id = if next {
        "api-answer-next"
    } else {
        "api-answer-prev"
    };
    option(id, label, false).on_click(cx.listener(move |view, _, _, cx| {
        if let Some(api) = view.api_answers.as_mut().filter(|api| !api.busy()) {
            if next && (api.page + 1) * PAGE_SIZE < api.models.len() {
                api.page += 1;
            } else if !next {
                api.page = api.page.saturating_sub(1);
            }
            cx.notify();
        }
    }))
}

fn status_text(status: &Status, language: MeetingLanguage) -> Option<&'static str> {
    let tr = |en, ru| text(language, en, ru);
    Some(match status {
        Status::Idle => return None,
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
            "The selection changed. Disk confirmation was unavailable.",
            "Выбор применён. Диск не подтвердил запись настроек.",
        ),
        Status::RetirementWarning => tr(
            "The unused credential could not be removed from Keychain.",
            "Не удалось удалить отключённый ключ из Связки ключей.",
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
        Status::Error(Failure::Worker) => tr(
            "The connection test could not start. Retry.",
            "Не удалось запустить проверку подключения. Повторите попытку.",
        ),
    })
}
