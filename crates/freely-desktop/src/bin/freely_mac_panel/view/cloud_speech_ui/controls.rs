//! GPUI layout and user-facing text for provider setup and per-meeting consent.
use super::{
    allowed, credential_label, Action, CloudSpeechPanel, Failure, PendingChunkedProbe, Status,
};
use crate::appearance::{
    scaled_length, ENDPOINT_FIELD_HEIGHT, ENDPOINT_LABEL_WIDTH, PANEL_GAP, PROFILE_ROW_HEIGHT,
};
use crate::native::provider_fields::{Field, ProviderFields};
use crate::view::PanelView;
use crate::view::{option, text};
use crate::Message;
use freely_cloud_stt::chunked::{ChunkedSpeechProfile, ChunkedSpeechTiming};
use freely_desktop::cloud_speech::{chunked_speech_details, ChunkedSpeechDetails};
use freely_mac_host::protocol::MeetingLanguage;
use freely_storage::{
    CloudSpeechProvider as Provider, CloudSpeechRegion as Region, CloudSpeechSettings,
    CompatibleSpeechAuthentication as Authentication,
};
use freely_stt::CloudSpeechError;
use gpui::{div, prelude::*, px, rgb, Context, Div, Stateful};

pub(crate) fn summary(saved: &CloudSpeechSettings, language: MeetingLanguage) -> String {
    let mut summary = format!(
        "{} · {} · {}",
        provider_label(saved.provider, language),
        region_label(saved.region, language),
        model_label(saved, language)
    );
    if let Some(code) = saved.aws_language_code.as_ref().or(saved.locale.as_ref()) {
        summary.push_str(" · ");
        summary.push_str(code);
    }
    if let Some(project) = &saved.google_project {
        summary.push_str(" · ");
        summary.push_str(project);
    }
    if saved.provider == Provider::OpenAiCompatibleTranscription {
        if let Ok(details) = chunked_speech_details(saved) {
            summary.push_str(" · ");
            summary.push_str(&details.origin);
        }
    }
    summary
}

fn provider_label(provider: Provider, language: MeetingLanguage) -> &'static str {
    if provider == Provider::OpenAiCompatibleTranscription {
        text(language, "Compatible server", "Совместимый сервер")
    } else {
        provider.label()
    }
}

fn model_label(settings: &CloudSpeechSettings, language: MeetingLanguage) -> &str {
    if settings.provider == Provider::AzureFast {
        text(language, "Managed by Azure", "Модель под управлением Azure")
    } else {
        &settings.model
    }
}

fn region_label(region: Region, language: MeetingLanguage) -> &'static str {
    match region {
        Region::Global => text(language, "Global", "Глобальный"),
        Region::UnitedStates => text(language, "United States", "США"),
        Region::EuropeanUnion => text(language, "European Union", "Европейский союз"),
        Region::India => text(language, "India", "Индия"),
        Region::Singapore => text(language, "Singapore", "Сингапур"),
        Region::AwsTranscribe(region) => region.code(),
        Region::GoogleCloudSpeech(region) => region.code(),
        Region::AzureSpeech(region) => region.code(),
        Region::YandexSpeechKit(region) => region.code(),
        Region::CustomEndpoint => text(language, "Configured server", "Настроенный сервер"),
    }
}

pub(crate) fn control(
    id: &'static str,
    label: &'static str,
    selected: bool,
    action: Action,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    option(id, label, selected).on_click(cx.listener(move |view, _, _, _| {
        let _ = view.send.send(Message::CloudSpeech(action));
    }))
}

fn keyboard_panel() -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .gap(px(PANEL_GAP))
        .tab_group()
        .on_key_down(crate::view::navigate_tab)
}

pub(crate) fn render(
    view: &CloudSpeechPanel,
    language: MeetingLanguage,
    fields: &ProviderFields,
    cx: &Context<PanelView>,
) -> Div {
    if let Status::ConfirmingChunked(probe) = &view.status {
        return render_probe_consent(view.revision, probe, language, cx);
    }
    let tr = |english, russian| text(language, english, russian);
    let options = std::iter::once((
        "speech-local",
        tr("Local speech", "Локальное распознавание"),
        None,
    ))
    .chain(Provider::catalog().map(|provider| {
        (
            provider.label(),
            provider_label(provider, language),
            Some(provider),
        )
    }));
    let aws = view.provider == Some(Provider::AwsTranscribe);
    let custom = view.provider == Some(Provider::OpenAiCompatibleTranscription);
    let regional = view
        .provider
        .is_some_and(|provider| Provider::REGIONAL_PROVIDERS.contains(&provider));
    keyboard_panel()
        .child(div().id("speech-providers").flex().flex_none().min_w_0().overflow_x_scroll().items_center().h(scaled_length(PROFILE_ROW_HEIGHT)).gap_2().children(
            options.map(|(id, label, provider)| {
                control(id, label, view.provider == provider, Action::Select(provider), cx).flex_none()
            }),
        ))
        .child(fields.body("speech-settings-details")
        .when_some(view.provider, |body, provider| {
            body.when(provider != Provider::AzureFast, |body| body.child(fields.row(Field::Model, native_row("speech-model-focus", if aws { tr("AWS language model", "Языковая модель AWS") } else { tr("Exact model ID", "Точный ID модели") }, Action::FocusModel, cx))))
                .when(provider == Provider::AzureFast, |body| body.child(
                    div().flex().flex_none().h(scaled_length(ENDPOINT_FIELD_HEIGHT)).items_center().text_sm()
                        .child(tr("Model managed by Azure", "Модель под управлением Azure"))
                ))
                .when(!custom, |body| body.child(fields.row(Field::Key, native_row("speech-key-focus", credential_label(provider, language), Action::FocusKey, cx))))
                .when(custom, |body| body.child(fields.row(Field::Key, authentication_row(view.authentication, language, cx))))
        })
        .when(aws, |body| {
            body.child(fields.row(Field::Route, native_row("speech-aws-language-focus", tr("AWS speech language", "Язык речи AWS"), Action::FocusRouteDetail, cx)))
        })
        .when(custom, |body| {
            body.child(fields.row(Field::Route, native_row("speech-url-focus", tr("Transcription URL", "Адрес распознавания"), Action::FocusRouteDetail, cx)))
        })
        .when(regional, |body| {
            body.child(fields.row(Field::Route, native_row("speech-locale-focus", tr("Speech locale", "Локаль речи"), Action::FocusRouteDetail, cx)))
        })
        .when(view.provider == Some(Provider::GoogleCloudSpeech), |body| {
            body.child(fields.row(Field::Project, native_row("speech-project-focus", tr("Project ID or number", "ID или номер проекта"), Action::FocusProject, cx)))
        })
        .child(div().flex().flex_col().flex_none().gap_2()
            .when_some(view.provider, |details, provider| {
                details.when(!custom, |details| {
                        details.child(div().flex().flex_wrap().items_center().gap_2().child(tr("Region", "Регион")).children(
                            provider.regions().iter().copied().map(|region| {
                                control(region.label(), region_label(region, language), view.region == region, Action::Region(region), cx)
                            }),
                        ))
                    })
                    .when(aws, |details| {
                        details.child(div().text_sm().child(tr(
                            "Choose an AWS Region and enter a speech language code such as en-US. Use (standard) or enter the exact custom language model name in that region.",
                            "Выберите регион AWS и введите код языка речи, например en-US. Укажите (standard) или точное имя пользовательской языковой модели в этом регионе.",
                        )))
                        .child(div().text_sm().child(tr(
                            "Paste a one-line JSON object with accessKeyId and secretAccessKey. For temporary IAM credentials, include sessionToken. Freely stores these credentials in Keychain.",
                            "Вставьте JSON одной строкой с полями accessKeyId и secretAccessKey. Для временных данных IAM добавьте sessionToken. Freely сохранит эти данные в Связке ключей.",
                        )))
                        .child(div().text_sm().child(tr(
                            "Amazon Transcribe bills the AWS account for transcription. Meeting audio is sent to the selected AWS Region after you allow it.",
                            "Amazon Transcribe выставляет счёт за распознавание аккаунту AWS. С вашего разрешения аудио встречи отправляется в выбранный регион AWS.",
                        )))
                    })
                    .when_some(regional_note(provider, language), |details, note| {
                        details.child(div().text_sm().child(note))
                    })
                    .when(provider.is_chunked(), |details| {
                        let profile = match provider {
                            Provider::AzureFast => ChunkedSpeechProfile::AzureFast,
                            Provider::OpenAiCompatibleTranscription => ChunkedSpeechProfile::OpenAiCompatible,
                            _ => ChunkedSpeechProfile::Groq,
                        };
                        details.child(div().text_sm().child(timing_note(profile.timing(), language)))
                    })
                    .when(!provider.is_chunked() && provider != Provider::GoogleCloudSpeech, |details| {
                        details.child(div().text_sm().child(tr(
                            "Verify opens a connection without sending audio. A successful check saves the connection.",
                            "Проверка открывает подключение без отправки аудио. После успешной проверки подключение сохраняется.",
                        )))
                    })
            })
            .when_some(status_label(&view.status, language), |details, notice| {
                details.child(div().text_sm().text_color(rgb(crate::appearance::colors().muted)).child(notice))
            }),
        )
        .child(div().flex().flex_none().flex_wrap().gap_2()
            .when(!view.busy() && !view.needs_reload(), |actions| {
                if let Some(provider) = view.provider {
                    actions.when(allowed(provider, view.region), |actions| {
                        let label = match provider {
                            Provider::AzureFast => tr("Check regional key", "Проверить ключ региона"),
                            provider if provider.is_chunked() => tr("Review test", "Перейти к проверке"),
                            _ => tr("Verify and save", "Проверить и сохранить"),
                        };
                        actions.child(control("speech-verify", label, true, Action::Verify, cx))
                    })
                } else if view.saved.is_some() {
                    actions.child(control("speech-use-local", tr("Use local speech", "Перейти на локальное распознавание"), true, Action::UseLocal, cx))
                } else {
                    actions
                }
            })
            .child(control("speech-close", tr("Back", "Назад"), false, Action::Close, cx)),
        ))
}

fn regional_note(provider: Provider, language: MeetingLanguage) -> Option<&'static str> {
    let tr = |english, russian| text(language, english, russian);
    match provider {
        Provider::GoogleCloudSpeech => Some(tr(
            "Use a short-lived Google Cloud OAuth access token. Replace and verify it after expiry. Verify checks the regional model catalog without audio.",
            "Используйте краткосрочный токен OAuth Google Cloud. После истечения срока замените и проверьте его. Проверка обращается к каталогу моделей региона без аудио.",
        )),
        Provider::AzureFast => Some(tr(
            "Use a Speech resource key for this region. The key check sends no audio. The following step asks before sending a test file.",
            "Используйте ключ ресурса Speech для этого региона. Проверка ключа проходит без аудио. Отправка пробного файла требует отдельного подтверждения.",
        )),
        Provider::YandexSpeechKit => Some(tr(
            "Use an API key with the yc.ai.speechkitStt.execute scope from a service account in the selected region. Its folder must grant ai.speechkit-stt.user.",
            "Используйте ключ API с областью yc.ai.speechkitStt.execute от сервисного аккаунта выбранного региона. Аккаунту нужна роль ai.speechkit-stt.user в его каталоге.",
        )),
        _ => None,
    }
}

fn authentication_row(
    selected: Authentication,
    language: MeetingLanguage,
    cx: &Context<PanelView>,
) -> Div {
    let tr = |english, russian| text(language, english, russian);
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(scaled_length(ENDPOINT_FIELD_HEIGHT))
        .gap_1()
        .text_sm()
        .child(control(
            "speech-auth-api-key",
            tr("API key", "Ключ"),
            selected == Authentication::ApiKey,
            Action::SetAuthentication(Authentication::ApiKey),
            cx,
        ))
        .child(control(
            "speech-auth-none",
            tr("No key", "Без ключа"),
            selected == Authentication::NoAuth,
            Action::SetAuthentication(Authentication::NoAuth),
            cx,
        ))
}

fn timing_note(timing: ChunkedSpeechTiming, language: MeetingLanguage) -> String {
    let quiet = timing.quiet_period.as_millis();
    let duration = timing.max_utterance.as_secs();
    match language {
        MeetingLanguage::English => format!(
            "Text arrives after each chunk is sent and processed. Freely sends after about {quiet} ms of silence or at {duration} s of audio."
        ),
        MeetingLanguage::Russian => format!(
            "Текст появляется после обработки фрагмента. Freely отправляет его после паузы примерно в {quiet} мс или по достижении {duration} с аудио."
        ),
    }
}

fn billing_note(
    provider: Provider,
    details: &ChunkedSpeechDetails,
    language: MeetingLanguage,
) -> String {
    if provider == Provider::AzureFast {
        return text(
            language,
            "Azure may bill the selected Speech resource for this audio.",
            "Azure может начислить плату за это аудио выбранному ресурсу Speech.",
        )
        .into();
    }
    if let Some(minimum) = details.minimum_billed_audio_per_request {
        let seconds = minimum.as_secs();
        match language {
            MeetingLanguage::English => {
                format!("Groq bills at least {seconds} seconds of audio per request.")
            }
            MeetingLanguage::Russian => {
                format!("Groq тарифицирует не менее {seconds} с аудио за запрос.")
            }
        }
    } else {
        text(
            language,
            "Your server may charge for requests.",
            "Сервер может взимать плату за запросы.",
        )
        .into()
    }
}

fn render_probe_consent(
    revision: u64,
    probe: &PendingChunkedProbe,
    language: MeetingLanguage,
    cx: &Context<PanelView>,
) -> Div {
    let tr = |english, russian| text(language, english, russian);
    let effective_language = freely_desktop::cloud_speech::recognition_language(
        &probe.settings,
        &probe.verified_language,
    )
    .unwrap_or_else(|| tr("Provider default", "По умолчанию у провайдера").into());
    let authentication = match probe.details.authentication {
        Authentication::ApiKey => credential_label(probe.settings.provider, language),
        Authentication::NoAuth => tr("No key", "Без ключа"),
    };
    keyboard_panel()
        .child(div().id("speech-test-consent").flex().flex_col().min_h_0().flex_1().gap_2().overflow_y_scroll()
            .child(div().text_xl().child(tr("Send a test file?", "Отправить пробный файл?")))
            .child(div().child(format!("{} · {}", tr("Provider", "Поставщик"), provider_label(probe.settings.provider, language))))
            .child(div().child(format!("{} · {}", tr("Region", "Регион"), region_label(probe.settings.region, language))))
            .child(div().child(format!("{} · {}", tr("Model", "Модель"), model_label(&probe.settings, language))))
            .child(div().child(format!("{} · {effective_language}", tr("Speech language", "Язык речи"))))
            .child(div().child(format!("{} · {authentication}", tr("Authentication", "Авторизация"))))
            .child(div().id("speech-test-url").overflow_x_scroll().min_w_0().child(probe.details.recipient.endpoint.clone()))
            .when(probe.settings.provider == Provider::AzureFast, |details| {
                details.child(div().text_sm().child(tr(
                    "Azure accepted the resource key for this region.",
                    "Azure принял ключ ресурса для этого региона.",
                )))
            })
            .child(div().text_sm().child(tr(
                "Freely sends half a second of generated silence. It saves the connection if the check succeeds.",
                "Freely отправит полсекунды синтетической тишины и сохранит подключение после успешной проверки.",
            )))
            .child(div().text_sm().child(billing_note(probe.settings.provider, &probe.details, language)))
        )
        .child(div().flex().flex_none().flex_wrap().gap_2()
            .child(control("speech-send-test", tr("Send test and save", "Отправить тест и сохранить"), true, Action::ConfirmChunkedProbe(revision), cx))
            .child(control("speech-edit-test", tr("Edit connection", "Изменить подключение"), false, Action::CancelChunkedProbe(revision), cx)))
}

fn native_row(
    id: &'static str,
    label: &'static str,
    action: Action,
    cx: &Context<PanelView>,
) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(scaled_length(ENDPOINT_FIELD_HEIGHT))
        .child(
            control(id, label, false, action, cx)
                .w(scaled_length(ENDPOINT_LABEL_WIDTH - 8.0))
                .text_sm(),
        )
}

pub(crate) fn render_consent(
    view: &CloudSpeechPanel,
    language: MeetingLanguage,
    accessibility: Option<&crate::native::meeting_accessibility::Frame>,
    cx: &Context<PanelView>,
) -> Div {
    use super::ConsentDecision;
    use crate::native::meeting_accessibility::Target;

    let tr = |english, russian| text(language, english, russian);
    let body = keyboard_panel();
    let Some(consent) = view.consent.as_ref() else {
        return body;
    };
    let connection = &consent.connection;
    let title = tr(
        "Send audio for this meeting?",
        "Передавать аудио этой встречи?",
    );
    let effective_language = consent
        .disclosure
        .language
        .as_deref()
        .unwrap_or_else(|| tr("Provider default", "По умолчанию у провайдера"));
    let details = [
        format!(
            "{} · {}",
            tr("Recipient", "Получатель"),
            provider_label(connection.provider, language)
        ),
        format!(
            "{} · {}",
            tr("Region", "Регион"),
            region_label(connection.region, language)
        ),
        format!(
            "{} · {}",
            tr("Model", "Модель"),
            model_label(connection, language)
        ),
        format!(
            "{} · {effective_language}",
            tr("Speech language", "Язык речи")
        ),
    ];
    let aws = connection.aws_language_code.is_some().then(|| {
        tr(
            "Amazon Transcribe bills the AWS account for transcription.",
            "Amazon Transcribe выставляет счёт за распознавание аккаунту AWS.",
        )
    });
    let project = connection.google_project.as_ref().map(|project| {
        format!(
            "{} · {project}",
            tr("Google Cloud project", "Проект Google Cloud")
        )
    });
    let endpoint = consent
        .disclosure
        .endpoint()
        .map(|url| format!("{} · {url}", tr("Endpoint", "Адрес")));
    let chunked = consent.disclosure.chunks().map(|route| {
        (
            timing_note(route.timing, language),
            billing_note(connection.provider, route, language),
        )
    });
    let notice = tr(
        "Only these selected sources are sent for this meeting. You can stop transmission from the meeting panel.",
        "Передаются только выбранные источники и только для этой встречи. Передачу можно остановить в панели встречи.",
    );
    let label = accessibility.map(|frame| {
        let mut copy = details.to_vec();
        copy.extend(aws.map(str::to_owned));
        copy.extend(project.clone());
        copy.extend(endpoint.clone());
        if let Some((timing, billing)) = &chunked {
            copy.extend([timing.to_string(), billing.to_string()]);
        }
        copy.extend(consent.source_labels.clone());
        copy.push(notice.to_owned());
        frame.marker(Target::SpeechConsent, title.into(), Some(copy.join("\n")))
    });

    let disclosure = div()
        .id("speech-consent-details")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .gap_2()
        .relative()
        .children(label)
        .child(div().text_xl().child(title))
        .children(details.into_iter().map(|detail| div().child(detail)))
        .when_some(aws, |panel, text| panel.child(div().text_sm().child(text)))
        .when_some(project, |panel, project| panel.child(div().child(project)))
        .when_some(endpoint, |panel, endpoint| {
            panel.child(
                div()
                    .id("speech-consent-url")
                    .overflow_x_scroll()
                    .min_w_0()
                    .child(endpoint),
            )
        })
        .when_some(chunked, |panel, (timing, billing)| {
            panel
                .child(div().text_sm().child(timing))
                .child(div().text_sm().child(billing))
        })
        .children(
            consent
                .source_labels
                .iter()
                .cloned()
                .map(|source| div().child(source)),
        )
        .child(div().text_sm().child(notice));
    let button = |id, label, selected, choice| {
        control(id, label, selected, Action::Consent(choice), cx)
            .relative()
            .when_some(accessibility, |button, frame| {
                button.child(frame.speech_consent_marker(label, choice))
            })
    };
    let request_id = consent.start.request_id;
    body.child(disclosure).child(
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .gap_2()
            .child(button(
                "speech-confirm-start",
                tr("Allow audio and start", "Разрешить аудио и начать"),
                true,
                ConsentDecision::Allow(request_id),
            ))
            .child(button(
                "speech-cancel-start",
                tr("Cancel", "Отмена"),
                false,
                ConsentDecision::Cancel(request_id),
            )),
    )
}

fn status_label(status: &Status, language: MeetingLanguage) -> Option<&'static str> {
    let tr = |english, russian| text(language, english, russian);
    Some(match status {
        Status::Idle | Status::ConfirmingChunked(_) => return None,
        Status::Verifying => tr("Checking connection…", "Проверяем подключение…"),
        Status::Saving(_) => tr("Saving…", "Сохраняем…"),
        Status::Saved => tr("Speech settings saved.", "Настройки речи сохранены."),
        Status::Reload => tr(
            "Hide and reopen Freely to confirm the saved speech settings.",
            "Скройте и снова откройте Freely, чтобы подтвердить сохранённые настройки речи.",
        ),
        Status::Error(error) => match error {
            Failure::InvalidSavedRoute | Failure::SelectionChanged => tr(
                "Verify the speech connection again or select local transcription.",
                "Проверьте подключение заново или выберите локальную расшифровку.",
            ),
            Failure::MissingSavedCredential => tr(
                "The saved credentials are missing. Enter them again and verify the connection.",
                "Сохранённые данные не найдены. Введите их заново и проверьте подключение.",
            ),
            Failure::SavedAuthentication => tr(
                "Freely couldn’t authenticate with the saved credentials. Check Keychain access or enter new credentials, then verify again.",
                "Не удалось войти с сохранёнными данными. Проверьте доступ к Связке ключей или введите новые данные, затем повторите проверку.",
            ),
            Failure::ReenterReplacement => tr(
                "Re-enter the new credentials to retry. To use the saved ones, go back and reopen speech settings.",
                "Для повторной проверки введите новые данные. Чтобы использовать сохранённые, вернитесь и снова откройте настройки речи.",
            ),
            Failure::Model => tr("Enter an exact model ID.", "Введите точный ID модели."),
            Failure::Key => tr(
                "Enter the provider API key.",
                "Введите ключ API поставщика.",
            ),
            Failure::Endpoint => tr(
                "Enter the full /audio/transcriptions URL. Use HTTPS or a local loopback HTTP address.",
                "Введите полный адрес /audio/transcriptions. Используйте HTTPS или локальный адрес HTTP.",
            ),
            Failure::AwsCredential => tr(
                "Enter an IAM credential JSON with accessKeyId and secretAccessKey. Include sessionToken for temporary credentials.",
                "Введите JSON с полями accessKeyId и secretAccessKey. Для временных данных добавьте sessionToken.",
            ),
            Failure::AwsLanguage => tr(
                "Enter an AWS speech language code, such as en-US.",
                "Введите код языка речи AWS, например en-US.",
            ),
            Failure::RegionalFields(provider) => match provider {
                Provider::GoogleCloudSpeech => tr(
                    "Check the Google Cloud project ID or number, speech locale and model ID.",
                    "Проверьте ID или номер проекта Google Cloud, локаль речи и ID модели.",
                ),
                Provider::AzureFast => tr(
                    "Enter a supported Azure speech locale such as en-US.",
                    "Укажите поддерживаемую локаль Azure, например en-US.",
                ),
                _ => tr(
                    "Enter a SpeechKit locale such as ru-RU or auto, and the exact model ID.",
                    "Укажите локаль SpeechKit, например ru-RU или auto, и точный ID модели.",
                ),
            },
            Failure::RegionalCredential(provider) => match provider {
                Provider::GoogleCloudSpeech => tr(
                    "Enter a valid Google Cloud OAuth access token for the selected project.",
                    "Введите действующий токен OAuth Google Cloud для выбранного проекта.",
                ),
                Provider::AzureFast => tr(
                    "Enter the Speech resource key for the selected Azure region.",
                    "Введите ключ ресурса Speech для выбранного региона Azure.",
                ),
                _ => tr(
                    "Enter the API key of a service account in the selected Yandex Cloud region.",
                    "Введите ключ API сервисного аккаунта выбранного региона Yandex Cloud.",
                ),
            },
            Failure::Connection(CloudSpeechError::Authentication) => {
                tr("Access denied. Check the region and account permissions, then enter fresh credentials and verify again.", "В доступе отказано. Проверьте регион и права аккаунта, введите новые данные и повторите проверку.")
            }
            Failure::AuthenticationRequired => tr(
                "The server denied access without credentials. Check the URL or select API key and verify again.",
                "Сервер отклонил запрос без авторизации. Проверьте адрес или выберите ключ API и повторите проверку.",
            ),
            Failure::Connection(CloudSpeechError::RateLimited) => tr(
                "The provider limited the connection. Try again later.",
                "Поставщик ограничил подключение. Повторите позже.",
            ),
            Failure::Connection(CloudSpeechError::Configuration | CloudSpeechError::Rejected) => {
                tr(
                    "Check the model, region, and speech language.",
                    "Проверьте модель, регион и язык речи.",
                )
            }
            Failure::Connection(_) => tr(
                "Could not verify the speech connection.",
                "Не удалось проверить подключение распознавания.",
            ),
            Failure::Vault => tr(
                "Could not access the speech key in Keychain.",
                "Не удалось получить доступ к ключу распознавания в Связке ключей.",
            ),
            Failure::Settings => tr(
                "Could not read the stored speech settings.",
                "Не удалось прочитать сохранённые настройки речи.",
            ),
            Failure::Worker => tr(
                "Could not start the connection check.",
                "Не удалось начать проверку подключения.",
            ),
            Failure::Publication => tr(
                "The speech settings could not be saved.",
                "Не удалось сохранить настройки речи.",
            ),
            Failure::Cleanup => tr(
                "An unused speech key remains in Keychain.",
                "Неиспользуемый ключ распознавания остался в Связке ключей.",
            ),
        },
    })
}
