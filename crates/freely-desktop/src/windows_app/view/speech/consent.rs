//! Render the frozen meeting recipient. Visible text and the UI Automation
//! disclosure use the same provider, upload terms and enabled source labels.

use super::{chunked_lines, speech_provider_label, Style};
use crate::windows_app::accessibility::{
    invoke_setup, Frame as AccessibilityFrame, Target as AccessibilityTarget,
};
use crate::windows_app::meeting_start::PendingSpeechStart;
use crate::windows_app::speech_setup::SpeechConsent;
use crate::windows_app::{Desktop, SetupWindow};
use freely_core::AudioSource;
use freely_storage::{CloudSpeechProvider, SystemAudioScope};
use gpui::{div, prelude::*, Context, Div, FontWeight, SharedString};

fn sources(desktop: &Desktop, consent: &SpeechConsent, style: Style) -> Vec<String> {
    let audio = &consent.audio;
    let mic = audio.microphone_device_uid.as_deref().map_or_else(
        || {
            style
                .t("Windows default", "По умолчанию в Windows")
                .to_owned()
        },
        |id| {
            desktop
                .sources
                .microphone_name(id)
                .map_or_else(|| id.to_owned(), |name| format!("{name} · {id}"))
        },
    );
    let system = match audio.system_scope {
        SystemAudioScope::AllSystemAudio => style
            .t("All system audio", "Весь системный звук")
            .to_owned(),
        SystemAudioScope::Application => audio.application_bundle_id.as_deref().map_or_else(
            || {
                style
                    .t("No application selected", "Приложение не выбрано")
                    .to_owned()
            },
            |id| {
                desktop
                    .sources
                    .application_name(id)
                    .map_or_else(|| id.to_owned(), |name| format!("{name} · {id}"))
            },
        ),
    };
    let mic = audio
        .microphone_enabled
        .then(|| format!("{} · {mic}", style.source_name(AudioSource::LocalUser)));
    let system = audio
        .system_audio_enabled
        .then(|| format!("{} · {system}", style.source_name(AudioSource::SystemAudio)));
    mic.into_iter().chain(system).collect()
}

fn connection_details(start: &PendingSpeechStart, style: Style) -> Vec<String> {
    let language = start
        .disclosure
        .language
        .as_deref()
        .unwrap_or_else(|| style.t("Provider default", "По умолчанию у провайдера"));
    let mut lines = vec![format!(
        "{} · {language}",
        style.t("Speech language", "Язык речи")
    )];
    if let Some(project) = &start.consent.settings.google_project {
        lines.push(format!(
            "{} · {project}",
            style.t("Google Cloud project", "Проект Google Cloud")
        ));
    }
    if let Some(details) = start.disclosure.chunks() {
        lines.extend(chunked_lines(details, style));
    } else if let Some(endpoint) = start.disclosure.endpoint() {
        lines.push(format!("{} · {endpoint}", style.t("Endpoint", "Адрес")));
    }
    lines
}

pub(in crate::windows_app::view) fn render_speech_consent(
    desktop: &Desktop,
    start: &PendingSpeechStart,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let consent = &start.consent;
    let can_confirm = consent.matches(&desktop.settings);
    let chunked = start.disclosure.chunks().is_some();
    let title = style.t(
        "Share audio for transcription?",
        "Отправлять звук на расшифровку?",
    );
    let disclosure = if chunked {
        style.t(
                "During this meeting, Freely uploads completed audio chunks from the listed sources to this endpoint. The service may charge for each request.",
                "Во время встречи Freely отправляет завершённые фрагменты звука из указанных источников по этому адресу. Сервис может начислять плату за каждый запрос.",
            )
    } else if consent.settings.provider == CloudSpeechProvider::AwsTranscribe {
        style.t(
                "During this meeting, Freely sends audio from the listed sources to the selected AWS Region. Transcription is billed to the AWS account.",
                "Во время этой встречи Freely отправляет звук из указанных источников в выбранный регион AWS. Плата за распознавание начисляется аккаунту AWS.",
            )
    } else {
        style.t(
                "During this meeting, Freely will send live audio from these sources to the provider below. API charges may apply.",
                "Во время этой встречи Freely будет отправлять звук из указанных источников выбранному провайдеру. За использование API может взиматься плата.",
            )
    };
    let provider = format!(
        "{} · {}",
        style.t("Provider", "Провайдер"),
        speech_provider_label(consent.settings.provider, style)
    );
    let region = format!(
        "{} · {}",
        style.t("Region", "Регион"),
        style.speech_region(consent.settings.region)
    );
    let model = format!(
        "{} · {}",
        style.t("Model", "Модель"),
        consent.settings.model
    );
    let mut details = connection_details(start, style);
    if !can_confirm {
        details.push(
            style
                .t(
                    "Speech settings changed. Cancel and review the connection before starting.",
                    "Настройки речи изменились. Отмените запуск и проверьте подключение.",
                )
                .to_owned(),
        );
    }
    let sources = sources(desktop, consent, style);
    let summary = accessibility.map(|frame| {
        let mut lines = vec![title, disclosure, &provider, &region, &model];
        lines.extend(details.iter().chain(&sources).map(String::as_str));
        frame.marker(
            AccessibilityTarget::SpeechConsentDisclosure,
            lines.join("\n"),
            None,
        )
    });
    style
        .card()
        .relative()
        .children(summary)
        .child(
            div()
                .text_xl()
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(style.muted(disclosure))
        .child(provider)
        .child(region)
        .child(model)
        .children(details.into_iter().map(|line| style.muted(line)))
        .children(sources)
        .child(consent_buttons(
            start,
            can_confirm,
            accessibility,
            style,
            cx,
        ))
}

fn consent_buttons(
    start: &PendingSpeechStart,
    can_confirm: bool,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let request = start.id;
    let button = |target, id: &'static str, label: &'static str, selected| {
        // Keep click and keyboard activation bound to the same disclosure as
        // UI Automation, even if the next meeting has identical settings.
        style
            .window_control(
                cx,
                SharedString::from(format!("{id}:{request}")),
                label,
                selected,
                move |view, window, cx| {
                    if view
                        .speech_consent
                        .as_ref()
                        .is_some_and(|pending| pending.id == request)
                    {
                        invoke_setup(target, view, window, cx);
                    }
                },
            )
            .when_some(accessibility, |control, frame| {
                control
                    .relative()
                    .child(frame.marker(target, label.into(), None))
            })
    };
    div()
        .flex()
        .flex_wrap()
        .gap_2()
        .child(button(
            AccessibilityTarget::CancelSpeechConsent,
            "cancel-cloud-speech-consent",
            style.t("Cancel", "Отмена"),
            false,
        ))
        .when(can_confirm, |actions| {
            actions.child(button(
                AccessibilityTarget::ConfirmSpeechConsent,
                "confirm-cloud-speech-consent",
                style.t("Agree and start meeting", "Согласиться и начать встречу"),
                true,
            ))
        })
}
