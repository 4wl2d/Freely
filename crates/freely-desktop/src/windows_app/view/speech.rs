//! Cloud speech settings and connection verification. Consent for a specific
//! meeting lives separately from this editor.
mod consent;
pub(super) use consent::render_speech_consent;

use super::Style;
use crate::windows_app::accessibility::{
    Choice as AccessibilityChoice, Frame as AccessibilityFrame,
};
use crate::windows_app::audio_choices::Action as AudioChoice;
use crate::windows_app::speech_setup::{exact_locale, ChunkedTestReview, SpeechSetup};
use crate::windows_app::{Desktop, SetupWindow};
use freely_desktop::cloud_speech::{
    chunked_speech_details, streaming_regional_endpoint, ChunkedSpeechDetails,
};
use freely_storage::{
    CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings, CompatibleSpeechAuthentication,
    InterfaceLanguage,
};
use gpui::{div, prelude::*, Context, Div, FontWeight};

impl Style {
    fn speech_region(self, region: CloudSpeechRegion) -> &'static str {
        match region {
            CloudSpeechRegion::Global => self.t("Global", "Весь мир"),
            CloudSpeechRegion::UnitedStates => self.t("United States", "США"),
            CloudSpeechRegion::EuropeanUnion => self.t("European Union", "Европейский союз"),
            CloudSpeechRegion::India => self.t("India", "Индия"),
            CloudSpeechRegion::Singapore => self.t("Singapore", "Сингапур"),
            CloudSpeechRegion::AwsTranscribe(region) => region.code(),
            CloudSpeechRegion::GoogleCloudSpeech(region) => region.code(),
            CloudSpeechRegion::AzureSpeech(region) => region.code(),
            CloudSpeechRegion::YandexSpeechKit(region) => region.code(),
            CloudSpeechRegion::CustomEndpoint => self.t("Configured server", "Настроенный сервер"),
        }
    }
}

fn saved_connection(card: Div, saved: &CloudSpeechSettings, style: Style, selected: bool) -> Div {
    let mut label = format!(
        "{} · {} · {}",
        speech_provider_label(saved.provider, style),
        style.speech_region(saved.region),
        saved.model
    );
    if selected {
        label = format!("{} · {label}", style.t("Selected", "Выбрано"));
    }
    card.child(style.muted(label))
        .when(exact_locale(saved).is_some(), |card| {
            card.child(render_pinned_speech_details(saved, style))
        })
        .when_some(chunked_speech_details(saved).ok(), |card, details| {
            card.child(render_chunked_details(&details, style))
        })
}

fn reconnect_hint(style: Style) -> &'static str {
    style.t(
        "The saved speech connection needs attention. Verify it again or choose local transcription.",
        "Проверьте сохранённое подключение для расшифровки заново или выберите локальное распознавание.",
    )
}

pub(super) fn render_speech_preferences(
    desktop: &Desktop,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    style
        .card()
        .when_some(desktop.settings.cloud_speech.as_ref(), |card, saved| {
            saved_connection(card, saved, style, false)
        })
        .when(desktop.speech_rejected(), |card| {
            card.child(style.choice_label(accessibility, reconnect_hint(style)))
        })
        .child(style.choice_control(
            cx,
            accessibility,
            "configure-cloud-speech",
            style.t(
                "Cloud transcription settings",
                "Настройки облачной расшифровки",
            ),
            false,
            AccessibilityChoice::Audio(AudioChoice::SpeechSettings),
        ))
}

pub(super) fn render_speech_setup(
    desktop: &Desktop,
    editor: &SpeechSetup,
    in_settings: bool,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let card = style
        .card()
        .child(
            div()
                .text_xl()
                .font_weight(FontWeight::SEMIBOLD)
                .child(style.t("Cloud transcription", "Облачная расшифровка")),
        )
        .child(style.control(
            cx,
            "speech-back",
            if editor.verifying() {
                style.t("Cancel verification", "Отменить проверку")
            } else if in_settings {
                style.t("Back to audio and speech", "К настройкам звука и речи")
            } else {
                style.t("Back to preparation", "К подготовке встречи")
            },
            false,
            SetupWindow::close_speech_setup,
        ))
        .when_some(desktop.settings.cloud_speech.as_ref(), |card, saved| {
            saved_connection(card, saved, style, true).when(editor.editing(), |card| {
                card.child(style.control(
                    cx,
                    "use-local-speech",
                    style.t(
                        "Use local transcription",
                        "Использовать локальную расшифровку",
                    ),
                    false,
                    SetupWindow::use_local_speech,
                ))
            })
        })
        .when(
            desktop.speech_rejected() && editor.error.is_none(),
            |card| card.child(style.muted(reconnect_hint(style))),
        )
        .when_some(editor.error.as_ref(), |card, error| {
            card.child(style.muted(error.clone()))
        });
    if editor.verifying() {
        return card.child(style.muted(if editor.checking_azure_key() {
            style.t(
                "Checking the Azure key for the selected region…",
                "Проверяем ключ Azure для выбранного региона…",
            )
        } else if editor.provider.is_chunked() {
            style.t(
                "Sending the generated audio and checking the response…",
                "Отправляем искусственный звук и проверяем ответ…",
            )
        } else {
            style.t("Checking connection…", "Проверяем подключение…")
        }));
    }
    if let Some(review) = editor.review() {
        return review_connection(card, editor, review, style, cx);
    }
    let description = if editor.provider.is_chunked() {
        style.t(
            "This mode uploads completed audio chunks and displays final transcripts after the server responds.",
            "В этом режиме Freely отправляет завершённые фрагменты и показывает готовый текст после ответа сервера.",
        )
    } else {
        style.t(
            "Verification opens a connection without sending audio. Freely saves verified credentials in Windows Credential Manager.",
            "При проверке Freely подключается к сервису без отправки звука. Проверенные данные сохраняются в диспетчере учётных данных Windows.",
        )
    };
    let card = card
        .child(style.muted(style.t("Realtime transcription", "Потоковая расшифровка")))
        .child(provider_choices(
            "speech-provider",
            CloudSpeechProvider::catalog().filter(|provider| !provider.is_chunked()),
            editor.provider,
            style,
            cx,
        ))
        .child(style.muted(style.t("Completed audio chunks", "Завершённые фрагменты звука")))
        .child(provider_choices(
            "chunked-speech-provider",
            CloudSpeechProvider::catalog().filter(|provider| provider.is_chunked()),
            editor.provider,
            style,
            cx,
        ))
        .child(style.muted(description));
    let card = connection_region(card, editor, style, cx);
    credentials(card, desktop, editor, style, cx)
}

fn provider_choices(
    id: &'static str,
    providers: impl Iterator<Item = CloudSpeechProvider>,
    selected: CloudSpeechProvider,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    div()
        .flex()
        .flex_wrap()
        .gap_2()
        .children(providers.enumerate().map(|(index, provider)| {
            style.control(
                cx,
                (id, index),
                speech_provider_label(provider, style),
                selected == provider,
                move |view, cx| view.choose_speech_provider(provider, cx),
            )
        }))
}

fn review_connection(
    card: Div,
    editor: &SpeechSetup,
    review: &ChunkedTestReview,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let next = if review.azure_key_needed() {
        style.control(
            cx,
            "check-azure-speech-key",
            style.t("Check Azure key", "Проверить ключ Azure"),
            true,
            SetupWindow::check_azure_speech_key,
        )
    } else {
        style.control(
            cx,
            "confirm-chunked-test",
            style.t(
                "Send test audio and save",
                "Отправить тестовый звук и сохранить",
            ),
            true,
            SetupWindow::confirm_chunked_test,
        )
    };
    let disclosure = if review.azure_key_needed() {
        style.t(
            "First check the key with Azure in the selected region. The key check sends no audio.",
            "Сначала проверьте ключ в выбранном регионе Azure. На этом шаге звук не отправляется.",
        )
    } else {
        style.t(
            "Freely will upload generated audio to this exact endpoint. The service may charge for the request. The test uses silence generated by Freely.",
            "Freely отправит искусственный звук по этому адресу. Сервис может начислить плату за запрос. В тесте используется сгенерированная тишина.",
        )
    };
    card.child(
        div()
            .font_weight(FontWeight::SEMIBOLD)
            .child(style.t("Review the transcription test", "Проверьте параметры теста")),
    )
    .child(format!(
        "{} · {} · {}",
        review.details.recipient.provider,
        style.speech_region(editor.region),
        review.details.recipient.model_id
    ))
    .child(format!(
        "{} · {}",
        style.t("Speech language", "Язык речи"),
        review
            .speech_language()
            .as_deref()
            .unwrap_or_else(|| style.t("Provider default", "По умолчанию у провайдера"))
    ))
    .child(render_chunked_details(&review.details, style))
    .child(style.muted(disclosure))
    .when(
        editor.provider == CloudSpeechProvider::AzureFast && !review.azure_key_needed(),
        |card| {
            card.child(style.muted(style.t(
                "Azure accepted the key for this region.",
                "Azure принял ключ для этого региона.",
            )))
        },
    )
    .child(
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(style.control(
                cx,
                "cancel-chunked-test",
                style.t("Back to connection", "К параметрам подключения"),
                false,
                SetupWindow::cancel_chunked_test,
            ))
            .child(next),
    )
}

fn connection_region(
    card: Div,
    editor: &SpeechSetup,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let aws = editor.provider == CloudSpeechProvider::AwsTranscribe;
    let azure = editor.provider == CloudSpeechProvider::AzureFast;
    let google = editor.provider == CloudSpeechProvider::GoogleCloudSpeech;
    let yandex = editor.provider == CloudSpeechProvider::YandexSpeechKit;
    let regional = CloudSpeechProvider::REGIONAL_PROVIDERS.contains(&editor.provider);
    let compatible = editor.provider == CloudSpeechProvider::OpenAiCompatibleTranscription;
    let card =
        card.child(style.muted(style.t("Service region", "Регион сервиса")))
            .when(editor.provider.regions().len() > 1, |card| {
                card.child(
                    div().flex().flex_wrap().gap_2().children(
                        editor.provider.regions().iter().copied().enumerate().map(
                            |(index, region)| {
                                style.control(
                                    cx,
                                    ("speech-region", index),
                                    style.speech_region(region),
                                    editor.region == region,
                                    move |view, cx| view.choose_speech_region(region, cx),
                                )
                            },
                        ),
                    ),
                )
            })
            .when(editor.provider.regions().len() == 1, |card| {
                card.child(style.muted(style.speech_region(editor.region)))
            })
            .when(aws || regional, |card| {
                card.child(style.muted(if yandex {
                    style.t(
                        "Speech language code (for example, ru-RU or auto)",
                        "Код языка речи (например, ru-RU или auto)",
                    )
                } else {
                    style.t(
                        "Speech language code (for example, en-US)",
                        "Код языка речи (например, ru-RU)",
                    )
                }))
                .child(editor.speech_locale.clone())
            })
            .when(google, |card| {
                card.child(style.muted(style.t(
                    "Google Cloud project ID or number",
                    "Идентификатор или номер проекта Google Cloud",
                )))
                .child(editor.google_project.clone())
            })
            .when_some(
                streaming_regional_endpoint(
                    editor.region,
                    Some(editor.google_project.read(cx).value()),
                ),
                |card, endpoint| {
                    card.child(
                        style.muted(format!("{} · {endpoint}", style.t("Endpoint", "Адрес"))),
                    )
                },
            );
    let card = if azure {
        let details = style.t(
            "Azure uses its managed Fast Transcription model for the selected resource region. The regional key check and the audio test are separate.",
            "Azure использует управляемую модель Fast Transcription для выбранного региона ресурса. Проверка регионального ключа и тест со звуком выполняются отдельно.",
        );
        card.child(style.muted(details)).when_some(
            azure_endpoint(editor.region),
            |card, endpoint| {
                card.child(style.muted(format!("{} · {endpoint}", style.t("Endpoint", "Адрес"))))
            },
        )
    } else {
        card
    };
    card.when(
        editor.provider == CloudSpeechProvider::GroqWhisper,
        |card| {
            card.child(style.muted(format!(
                "{} · {}",
                style.t("Endpoint", "Адрес"),
                freely_cloud_stt::chunked::GROQ_ENDPOINT,
            )))
        },
    )
    .when(compatible, |card| {
        card.child(style.muted(style.t(
            "Full transcription URL ending in /audio/transcriptions",
            "Полный адрес распознавания с окончанием /audio/transcriptions",
        )))
        .child(editor.endpoint.clone())
        .child(style.muted(style.t("Authentication", "Аутентификация")))
        .child(
            div().flex().flex_wrap().gap_2().children(
                [
                    CompatibleSpeechAuthentication::ApiKey,
                    CompatibleSpeechAuthentication::NoAuth,
                ]
                .into_iter()
                .enumerate()
                .map(|(index, auth)| {
                    style.control(
                        cx,
                        ("chunked-speech-auth", index),
                        speech_authentication(auth, style),
                        editor.authentication == Some(auth),
                        move |view, cx| view.choose_speech_authentication(auth, cx),
                    )
                }),
            ),
        )
    })
}

fn credentials(
    card: Div,
    desktop: &Desktop,
    editor: &SpeechSetup,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let aws = editor.provider == CloudSpeechProvider::AwsTranscribe;
    let azure = editor.provider == CloudSpeechProvider::AzureFast;
    let google = editor.provider == CloudSpeechProvider::GoogleCloudSpeech;
    let regional = CloudSpeechProvider::REGIONAL_PROVIDERS.contains(&editor.provider);
    let chunked = editor.provider.is_chunked();
    let compatible = editor.provider == CloudSpeechProvider::OpenAiCompatibleTranscription;
    let entered = editor.key.read(cx).has_secret();
    let matching_saved =
        !entered && editor.saved_key_matches_scope(desktop.settings.cloud_speech.as_ref(), cx);
    let can_reuse = editor.allow_saved_key && matching_saved;
    let show_key =
        !compatible || editor.authentication == Some(CompatibleSpeechAuthentication::ApiKey);
    let credential_ready = if show_key {
        entered || can_reuse
    } else {
        editor.authentication == Some(CompatibleSpeechAuthentication::NoAuth)
    };
    let model_label = if aws {
        style.t(
            "AWS language model. Use (standard) or the exact custom model name in the selected region.",
            "Языковая модель AWS. Укажите (standard) или точное имя пользовательской модели в выбранном регионе.",
        )
    } else {
        style.t("Model ID", "Идентификатор модели")
    };
    let billing = style.t(
        "AWS bills the AWS account for transcription. Meeting audio is sent to the selected region after you allow it.",
        "Плата за распознавание начисляется аккаунту AWS. С вашего разрешения звук встречи отправляется в выбранный регион.",
    );
    card.child(style.muted(model_label))
        .when(!azure, |card| card.child(editor.model.clone()))
        .when(azure, |card| {
            card.child(style.muted(editor.model.read(cx).value().to_owned()))
        })
        .when(show_key, |card| {
            card.child(style.muted(speech_credential_label(editor.provider, style)))
                .child(editor.key.clone())
        })
        .when(can_reuse, |card| {
            card.child(style.muted(style.t(
                "Leave this field empty to verify the saved credentials for this connection.",
                "Оставьте поле пустым, чтобы проверить сохранённые данные для этого подключения.",
            )))
        })
        .when(show_key && !entered && !editor.allow_saved_key, |card| {
            card.child(style.muted(style.t(
                "The previous entry was cleared. Re-enter your credentials to try again.",
                "Поле очищено. Для повторной проверки заново введите данные.",
            )))
            .when(matching_saved, |card| {
                let field = editor.key.entity_id();
                card.child(style.control(
                    cx,
                    "use-saved-speech-key",
                    style.t("Use saved credentials", "Использовать сохранённые данные"),
                    false,
                    move |view, cx| view.use_saved_speech_key(field, cx),
                ))
            })
        })
        .when(aws, |card| card.child(style.muted(billing)))
        .when(
            editor.provider.regions().contains(&editor.region)
                && !editor.model.read(cx).value().trim().is_empty()
                && (!compatible || !editor.endpoint.read(cx).value().is_empty())
                && (!regional || !editor.speech_locale.read(cx).value().is_empty())
                && (!google || !editor.google_project.read(cx).value().is_empty())
                && credential_ready,
            |card| {
                card.child(style.control(
                    cx,
                    "verify-cloud-speech",
                    if azure {
                        style.t("Review Azure connection", "Проверить параметры Azure")
                    } else if chunked {
                        style.t("Review audio test", "Проверить параметры теста")
                    } else {
                        style.t("Verify and save", "Проверить и сохранить")
                    },
                    true,
                    SetupWindow::verify_speech_setup,
                ))
            },
        )
}

pub(super) fn speech_provider_label(provider: CloudSpeechProvider, style: Style) -> &'static str {
    match provider {
        CloudSpeechProvider::GoogleCloudSpeech => "Google Cloud Speech-to-Text V2",
        CloudSpeechProvider::YandexSpeechKit => "Yandex SpeechKit v3",
        CloudSpeechProvider::OpenAiCompatibleTranscription => {
            style.t("OpenAI-compatible server", "Сервер, совместимый с OpenAI")
        }
        _ => provider.label(),
    }
}

fn speech_credential_label(provider: CloudSpeechProvider, style: Style) -> &'static str {
    match provider {
        CloudSpeechProvider::AwsTranscribe => style.t(
            "Paste one-line IAM JSON with accessKeyId and secretAccessKey. Include sessionToken for temporary credentials.",
            "Вставьте JSON одной строкой с полями accessKeyId и secretAccessKey. Для временных данных добавьте sessionToken.",
        ),
        CloudSpeechProvider::GoogleCloudSpeech => style.t(
            "OAuth access token for the selected Google Cloud project. When the token expires, enter a new one and verify it.",
            "Токен доступа OAuth для выбранного проекта Google Cloud. По истечении срока действия введите и проверьте новый токен.",
        ),
        CloudSpeechProvider::AzureFast => style.t(
            "Speech resource key for the selected Azure region.",
            "Ключ ресурса Speech для выбранного региона Azure.",
        ),
        CloudSpeechProvider::YandexSpeechKit => style.t(
            "API key of a service account with the ai.speechkit-stt.user role in the selected Yandex Cloud region.",
            "Ключ API сервисного аккаунта с ролью ai.speechkit-stt.user в выбранном регионе Yandex Cloud.",
        ),
        _ => style.t("API key", "Ключ API"),
    }
}

fn azure_endpoint(region: CloudSpeechRegion) -> Option<String> {
    let CloudSpeechRegion::AzureSpeech(region) = region else {
        return None;
    };
    freely_cloud_stt::chunked::azure_fast_endpoint(region.code())
        .ok()
        .map(|url| url.to_string())
}

fn render_pinned_speech_details(settings: &CloudSpeechSettings, style: Style) -> Div {
    div()
        .when_some(exact_locale(settings), |details, locale| {
            details.child(style.muted(format!(
                "{} · {locale}",
                style.t("Speech language", "Язык речи")
            )))
        })
        .when_some(settings.google_project.as_deref(), |details, project| {
            details.child(style.muted(format!(
                "{} · {project}",
                style.t("Google Cloud project", "Проект Google Cloud")
            )))
        })
        .when_some(
            streaming_regional_endpoint(settings.region, settings.google_project.as_deref()),
            |details, endpoint| {
                details.child(style.muted(format!("{} · {endpoint}", style.t("Endpoint", "Адрес"))))
            },
        )
}

fn speech_authentication(
    authentication: CompatibleSpeechAuthentication,
    style: Style,
) -> &'static str {
    match authentication {
        CompatibleSpeechAuthentication::ApiKey => style.t("API key", "Ключ API"),
        CompatibleSpeechAuthentication::NoAuth => {
            style.t("No authentication", "Без аутентификации")
        }
    }
}

fn render_chunked_details(details: &ChunkedSpeechDetails, style: Style) -> Div {
    div().children(
        chunked_lines(details, style)
            .into_iter()
            .map(|line| style.muted(line)),
    )
}

fn chunked_lines(details: &ChunkedSpeechDetails, style: Style) -> Vec<String> {
    let quiet = details.timing.quiet_period.as_millis();
    let maximum = details.timing.max_utterance.as_secs();
    let delay = match style.language {
        InterfaceLanguage::English => format!("Freely uploads after about {quiet} ms of silence or at the {maximum} s chunk limit. Final text appears after upload and server processing."),
        InterfaceLanguage::Russian => format!("Freely отправляет фрагмент примерно после {quiet} мс тишины или по достижении лимита в {maximum} с. Готовый текст появляется после отправки и обработки на сервере."),
    };
    let mut lines = vec![
        format!(
            "{} · {}",
            style.t("Endpoint", "Адрес"),
            details.recipient.endpoint
        ),
        format!(
            "{} · {}",
            style.t("Authentication", "Аутентификация"),
            speech_authentication(details.authentication, style)
        ),
        delay,
    ];
    if let Some(minimum) = details.minimum_billed_audio_per_request {
        let seconds = minimum.as_secs();
        lines.push(match style.language {
            InterfaceLanguage::English => {
                format!("Groq bills at least {seconds} s of audio per request.")
            }
            InterfaceLanguage::Russian => {
                format!("Groq тарифицирует не менее {seconds} с звука за запрос.")
            }
        });
    }
    lines
}
