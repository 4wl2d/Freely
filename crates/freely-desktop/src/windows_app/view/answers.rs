use super::languages::render_answer_language;
use super::Style;
use crate::windows_app::accessibility::{
    Frame as AccessibilityFrame, Target as AccessibilityTarget,
};
use crate::windows_app::answer_setup::{
    AnswerSetup, AnswerSource, CustomAuthChoice, Probe, PAGE_SIZE, PROFILES,
};
use crate::windows_app::{Desktop, SetupWindow};
use freely_storage::ApiAnswerProvider;
use gpui::{div, prelude::*, Context, Div, FontWeight};

pub(super) fn render_answer_preferences(
    desktop: &Desktop,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    style
        .card()
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(style.t("Answer model", "Модель ответов")),
        )
        .child(match selected_answer(desktop, style) {
            Some(saved) => style.muted(saved),
            None => style.muted(style.t(
                "Optional. Connect an answer model.",
                "Необязательно. Подключите модель для ответов.",
            )),
        })
        .when(desktop.answers_rejected(), |card| {
            card.child(style.choice_label(accessibility, reconnect_notice(style)))
        })
        .child(style.setup_control(
            cx,
            accessibility,
            AccessibilityTarget::ConnectAnswers,
            "configure-answers",
            style.t("Connect AI", "Подключить ИИ"),
            false,
        ))
}

pub(super) fn reconnect_notice(style: Style) -> &'static str {
    style.t(
        "Reconnect the saved model or choose transcription only.",
        "Подключите сохранённую модель заново или выберите только расшифровку.",
    )
}

pub(super) fn selected_answer(desktop: &Desktop, style: Style) -> Option<String> {
    if let Some(plan) = &desktop.settings.chatgpt_answer {
        return Some(format!(
            "{} · {}",
            style.t("ChatGPT plan", "Подписка ChatGPT"),
            plan.model_slug,
        ));
    }
    if let Some(saved) = &desktop.settings.grok_build_answer {
        return Some(format!("Grok Build · {}", saved.model));
    }
    if let Some(saved) = &desktop.settings.custom_answer {
        return Some(format!(
            "{} · {} · {} · {}",
            style.t("Custom server", "Свой сервер"),
            saved.endpoint.base_url,
            saved.model,
            style.t("Server billing", "Условия оплаты сервера"),
        ));
    }
    if let Some(saved) = &desktop.settings.api_answer {
        return Some(format!(
            "{} · {} · {}",
            saved.provider.label(),
            saved.model,
            style.t("API billing", "Оплата по API"),
        ));
    }
    desktop
        .settings
        .local_answer
        .as_ref()
        .map(|saved| saved.model.clone())
}

pub(super) fn render_answer_setup(
    desktop: &Desktop,
    editor: &AnswerSetup,
    accessibility: Option<&AccessibilityFrame>,
    in_settings: bool,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let body = editor_header(desktop, editor, accessibility, in_settings, style, cx);
    let body = provider_choices(body, editor, style, cx);
    let (fields, can_load) = connection_fields(desktop, editor, style, cx);
    let cleanup_warning = style.t(
        "Connection updated. Windows could not remove the previous key from Credential Manager.",
        "Подключение обновлено. Windows не удалось удалить предыдущий ключ из диспетчера учётных данных.",
    );
    let body = body
        .child(fields)
        .child(render_answer_language(
            editor.language_owner(),
            &desktop.settings.preferences.ai.answer_language,
            accessibility,
            style,
            cx,
        ))
        .when(can_load && editor.probing().is_none(), |body| {
            body.child(style.control(
                cx,
                "load-answer-models",
                style.t("Load models", "Загрузить модели"),
                true,
                editor.scoped(SetupWindow::load_answer_models),
            ))
        })
        .when_some(editor.error.as_ref(), |body, error| {
            body.child(probe_status(error, accessibility, style))
        })
        .when(editor.cleanup_error, |body| {
            body.child(style.muted(cleanup_warning))
        });
    if let Some(probe) = editor.probing() {
        let status = match probe {
            Probe::Catalog => style.t("Reading model catalog…", "Читаем список моделей…"),
            Probe::Model { .. } => style.t(
                "Testing streaming with a sample prompt…",
                "Проверяем потоковый ответ на тестовый запрос…",
            ),
            Probe::Image => style.t(
                "Testing image input for the saved model…",
                "Проверяем приём изображений в сохранённой модели…",
            ),
        };
        return body.child(probe_status(status, accessibility, style));
    }
    if let Some((model, recipient)) = editor
        .custom_model
        .as_ref()
        .zip(editor.custom_test_destination())
    {
        return body.child(custom_test_review(editor, model, &recipient, style, cx));
    }
    render_catalog(body, editor, style, cx)
}

fn probe_status(text: &str, accessibility: Option<&AccessibilityFrame>, style: Style) -> Div {
    style
        .muted(text.to_owned())
        .when_some(accessibility, |status, frame| {
            status.relative().child(frame.marker(
                AccessibilityTarget::AnswerProbeStatus,
                text.to_owned(),
                None,
            ))
        })
}

fn editor_header(
    desktop: &Desktop,
    editor: &AnswerSetup,
    accessibility: Option<&AccessibilityFrame>,
    in_settings: bool,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let back = if in_settings {
        style.t("Back to answer models", "К моделям ответов")
    } else {
        style.t("Back to preparation", "К подготовке встречи")
    };
    let header = style
        .card()
        .child(
            div()
                .text_xl()
                .font_weight(FontWeight::SEMIBOLD)
                .child(style.t("Answer model", "Модель ответов")),
        )
        .child(style.setup_control(
            cx,
            accessibility,
            AccessibilityTarget::BackFromAnswers,
            "answer-back",
            back,
            false,
        ))
        .when_some(selected_answer(desktop, style), |body, configured| {
            body.child(style.muted(format!(
                "{} · {}",
                style.t("Selected", "Выбрано"),
                configured
            )))
            .when(desktop.answers_rejected(), |body| {
                body.child(style.choice_label(accessibility, reconnect_notice(style)))
            })
            .when(
                editor.confirmed && !desktop.answers_rejected() && editor.error.is_none(),
                |body| {
                    body.child(style.muted(style.t(
                        "Test passed. The selected model is saved.",
                        "Проверка пройдена. Выбранная модель сохранена.",
                    )))
                },
            )
            .when(
                desktop.settings.chatgpt_answer.is_some()
                    || desktop.settings.grok_build_answer.is_some(),
                |body| {
                    body.child(style.choice_label(
                        accessibility,
                        style.t(
                            "Open the selected plan’s settings to disconnect the account.",
                            "Чтобы отключить аккаунт, откройте настройки выбранной подписки.",
                        ),
                    ))
                },
            )
            .when(
                editor.probing().is_none()
                    && desktop.settings.grok_build_answer.is_none()
                    && desktop.settings.chatgpt_answer.is_none(),
                |body| {
                    body.child(style.control(
                        cx,
                        "answer-disconnect",
                        style.t("Disconnect", "Отключить"),
                        false,
                        editor.scoped(SetupWindow::disconnect_answers),
                    ))
                },
            )
        });
    if desktop.answers_rejected() {
        return header;
    }
    let Some(saved) = desktop.settings.api_answer.as_ref().filter(|saved| {
        saved.provider.supports_image_probe() && editor.source == AnswerSource::Api(saved.provider)
    }) else {
        return header;
    };
    if saved.image_input_verified() && editor.probing().is_none() && editor.error.is_none() {
        return header.child(probe_status(
            style.t("Image input verified", "Приём изображений проверен"),
            accessibility,
            style,
        ));
    }
    if !editor.can_verify_saved_image(saved, cx) {
        return header;
    }
    let shown = saved.clone();
    let label = style.t("Test image input", "Проверить приём изображений");
    let disclosure = style.t(
        "This sends a synthetic image to the saved model and may incur API charges.",
        "Проверка отправляет искусственное изображение в сохранённую модель. За запрос может взиматься плата по API.",
    );
    header.child(style.muted(disclosure)).child(
        style
            .control(
                cx,
                "verify-saved-answer-image",
                label,
                false,
                move |view, cx| view.verify_saved_answer_image(&shown, cx),
            )
            .when_some(accessibility, |button, frame| {
                let name = format!(
                    "{label} · {} · {}. {disclosure}",
                    saved.provider.label(),
                    saved.model
                );
                button
                    .relative()
                    .child(frame.marker(AccessibilityTarget::TestImage, name, None))
            }),
    )
}

fn provider_choices(
    body: Div,
    editor: &AnswerSetup,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    body.child(style.control(
        cx,
        "open-chatgpt-settings",
        style.t("Use a ChatGPT plan", "Использовать план ChatGPT"),
        false,
        SetupWindow::open_chatgpt_settings,
    ))
    .child(style.control(
        cx,
        "open-grok-build-settings",
        style.t("Connect Grok Build", "Подключить Grok Build"),
        false,
        SetupWindow::open_grok_build_settings,
    ))
    .child(style.muted(style.t("Local servers", "Локальные серверы")))
    .child(
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .children(
                PROFILES
                    .into_iter()
                    .enumerate()
                    .map(|(index, (profile, label))| {
                        let source = AnswerSource::Local(profile);
                        style.control(
                            cx,
                            ("answer-profile", index),
                            label,
                            editor.source == source,
                            move |view, cx| {
                                view.choose_answer_source(source, cx);
                            },
                        )
                    }),
            ),
    )
    .child(style.control(
        cx,
        "answer-custom-server",
        style.t(
            "Custom OpenAI-compatible server",
            "Свой сервер, совместимый с OpenAI",
        ),
        editor.source == AnswerSource::Custom,
        |view, cx| view.choose_answer_source(AnswerSource::Custom, cx),
    ))
    .child(style.muted(style.t(
        "Cloud providers · API key",
        "Облачные провайдеры · ключ API",
    )))
    .child(
        div().flex().flex_wrap().gap_2().children(
            ApiAnswerProvider::ALL
                .into_iter()
                .enumerate()
                .map(|(index, provider)| {
                    let source = AnswerSource::Api(provider);
                    style.control(
                        cx,
                        ("answer-api-provider", index),
                        provider.label(),
                        editor.source == source,
                        move |view, cx| {
                            view.choose_answer_source(source, cx);
                        },
                    )
                }),
        ),
    )
}

fn connection_fields(
    desktop: &Desktop,
    editor: &AnswerSetup,
    style: Style,
    cx: &Context<SetupWindow>,
) -> (Div, bool) {
    match editor.source {
        AnswerSource::Local(_) => {
            let guidance = style.t(
                "Start your local server. LM Studio can use remote machines if LM Link is configured.",
                "Запустите локальный сервер. LM Studio может использовать другие компьютеры через LM Link.",
            );
            let fields = div()
                .flex()
                .flex_col()
                .gap_2()
                .child(style.muted(guidance))
                .child(style.muted(style.t("Server address", "Адрес сервера")))
                .child(editor.address.clone());
            (fields, true)
        }
        AnswerSource::Api(provider) => {
            let saved = editor.allow_saved_key
                && desktop
                    .settings
                    .api_answer
                    .as_ref()
                    .is_some_and(|saved| saved.provider == provider);
            let can_load = editor.has_pending_key() || saved || editor.key.read(cx).has_secret();
            let fields = api_fields(editor, provider, saved, style, cx);
            (fields, can_load)
        }
        AnswerSource::Custom => custom_fields(desktop, editor, style, cx),
    }
}

fn api_fields(
    editor: &AnswerSetup,
    provider: ApiAnswerProvider,
    saved_key: bool,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let disclosure = style.t(
                "The provider receives a short test prompt during verification and conversation context when you request answers. Successful connections store the key in Windows Credential Manager.",
                "Провайдер получает короткий тестовый запрос при проверке и контекст разговора при запросе ответа. После проверки ключ сохраняется в диспетчере учётных данных Windows.",
    );
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(style.muted(format!(
            "{} · {}",
            provider.label(),
            style.t("API billing", "Оплата по API"),
        )))
        .child(style.muted(disclosure))
        .when(!editor.has_pending_key(), |setup| {
            let label = if saved_key {
                style.t(
                    "API key · Leave empty to use the saved key",
                    "Ключ API · Оставьте пустым, чтобы использовать сохранённый ключ",
                )
            } else {
                style.t("API key", "Ключ API")
            };
            setup.child(style.muted(label)).child(editor.key.clone())
        })
        .when(editor.has_pending_key(), |setup| {
            setup.child(style.control(
                cx,
                "change-answer-key",
                style.t("Enter a different API key", "Ввести другой ключ API"),
                false,
                SetupWindow::change_answer_key,
            ))
        })
}

fn custom_fields(
    desktop: &Desktop,
    editor: &AnswerSetup,
    style: Style,
    cx: &Context<SetupWindow>,
) -> (Div, bool) {
    let custom_base = editor.canonical_custom_base(cx);
    let saved_custom_key = editor.can_reuse_custom_key(&desktop.settings, cx);
    let can_load = custom_base.is_some()
        && match editor.custom_auth {
            Some(CustomAuthChoice::ApiKey) => {
                editor.has_staged_custom_key()
                    || saved_custom_key
                    || editor.key.read(cx).has_secret()
            }
            Some(CustomAuthChoice::NoAuth) => true,
            None => false,
        };
    let base_description = style.t(
                "OpenAI-compatible API base address, including its prefix such as /v1. Use HTTPS, or HTTP for a server on this PC.",
                "Базовый адрес API, совместимого с OpenAI, с префиксом, например /v1. Используйте HTTPS или HTTP для сервера на этом компьютере.",
    );
    let disclosure = style.t(
                        "The server receives this key when Freely reads its catalog, checks a model, or requests answers.",
                        "Сервер получает этот ключ при загрузке каталога, проверке модели и запросах ответов.",
    );
    let reuse = style.t(
        "Leave empty to reuse the saved key for this exact API address.",
        "Оставьте поле пустым, чтобы использовать сохранённый ключ для этого адреса API.",
    );
    let fields = div()
        .flex()
        .flex_col()
        .gap_2()
        .child(style.muted(base_description))
        .child(editor.address.clone())
        .when_some(custom_base.as_deref(), |setup, base| {
            setup.child(style.muted(format!(
                "{} · {base}",
                style.t("API destination", "Адрес подключения")
            )))
        })
        .child(
            div().flex().flex_wrap().gap_2().children(
                [CustomAuthChoice::ApiKey, CustomAuthChoice::NoAuth]
                    .into_iter()
                    .enumerate()
                    .map(|(index, choice)| {
                        let label = match choice {
                            CustomAuthChoice::ApiKey => style.t("API key", "Ключ API"),
                            CustomAuthChoice::NoAuth => {
                                style.t("No authentication", "Без аутентификации")
                            }
                        };
                        style.control(
                            cx,
                            ("custom-answer-auth", index),
                            label,
                            editor.custom_auth == Some(choice),
                            move |view, cx| view.choose_custom_answer_auth(choice, cx),
                        )
                    }),
            ),
        )
        .when(
            editor.custom_auth == Some(CustomAuthChoice::ApiKey),
            |setup| {
                setup
                    .child(style.muted(disclosure))
                    .when(editor.has_staged_custom_key(), |setup| {
                        setup.child(style.control(
                            cx,
                            "change-custom-answer-key",
                            style.t("Enter a different API key", "Ввести другой ключ API"),
                            false,
                            SetupWindow::change_answer_key,
                        ))
                    })
                    .when(!editor.has_staged_custom_key(), |setup| {
                        setup
                            .when(saved_custom_key, |setup| setup.child(style.muted(reuse)))
                            .child(editor.key.clone())
                    })
            },
        );
    (fields, can_load)
}

fn custom_test_review(
    editor: &AnswerSetup,
    model: &str,
    recipient: &str,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let description = style.t(
                    "The test sends a synthetic text prompt and may incur charges set by this server. Future answers you request send your question and relevant meeting text to this server.",
                    "Тест отправляет искусственный текстовый запрос. Сервер может начислить плату. Когда вы запрашиваете ответ, Freely отправляет этому серверу ваш вопрос и относящийся к нему текст встречи.",
    );
    style
        .card()
        .child(style.muted(format!("{} · {model}", style.t("Model", "Модель"))))
        .child(style.muted(format!(
            "{} · {recipient}",
            style.t("Test destination", "Адрес тестового запроса")
        )))
        .child(style.muted(description))
        .child(style.control(
            cx,
            "cancel-custom-answer-test",
            style.t("Back to models", "К списку моделей"),
            false,
            editor.scoped(SetupWindow::cancel_custom_answer_test),
        ))
        .child(style.control(
            cx,
            "confirm-custom-answer-test",
            style.t(
                "Send text test and use model",
                "Отправить текстовый тест и подключить модель",
            ),
            true,
            editor.scoped(SetupWindow::confirm_custom_answer_test),
        ))
}

fn render_catalog(
    mut body: Div,
    editor: &AnswerSetup,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    if let Some(models) = &editor.models {
        if models.is_empty() {
            return body.child(style.muted(style.t(
                "The connection lists no available models.",
                "Подключение не вернуло доступных моделей.",
            )));
        }
        let api = matches!(editor.source, AnswerSource::Api(_));
        body = if editor.source == AnswerSource::Custom {
            body.child(style.muted(style.t(
                "Choose an exact model to review the text test.",
                "Выберите точную модель, чтобы проверить параметры текстового теста.",
            )))
        } else if api {
            body.child(style.muted(style.t(
                "Select a model to send a short test. The provider may charge for this request.",
                "Выберите модель для короткого теста. Провайдер может взимать плату за этот запрос.",
            )))
        } else {
            body.child(style.muted(style.t(
                "Choose a model to test and use",
                "Выберите модель для проверки и подключения",
            )))
        };
        let from = editor.page * PAGE_SIZE;
        body = body.children(models.iter().enumerate().skip(from).take(PAGE_SIZE).map(
            |(index, model)| {
                let model = model.clone();
                let label = if api {
                    format!(
                        "{} · {model}",
                        style.t("Test and select", "Проверить и выбрать")
                    )
                } else {
                    model.clone()
                };
                style.control(
                    cx,
                    ("answer-model", index),
                    label,
                    false,
                    editor.scoped(move |view, cx| {
                        view.verify_answer_model(&model, cx);
                    }),
                )
            },
        ));
        body = body.child(
            div()
                .flex()
                .gap_2()
                .when(from != 0, |element| {
                    element.child(style.control(
                        cx,
                        "answer-prev",
                        style.t("Previous", "Назад"),
                        false,
                        |view, cx| view.answer_model_page(false, cx),
                    ))
                })
                .when(from + PAGE_SIZE < models.len(), |element| {
                    element.child(style.control(
                        cx,
                        "answer-next",
                        style.t("Next", "Далее"),
                        false,
                        |view, cx| view.answer_model_page(true, cx),
                    ))
                }),
        );
    }
    body
}
