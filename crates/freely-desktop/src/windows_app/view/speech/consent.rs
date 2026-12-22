//! Asks before a meeting's audio leaves this PC: what is sent, where, and
//! until when. The words on screen and the ones UI Automation reads are the
//! same frozen facts.
use super::{
    bill, billing_note, model_label, region_label, speech_language, speech_provider_label, Style,
    Ui,
};
use crate::windows_app::accessibility::{invoke_setup, Frame as AccessibilityFrame, Target};
use crate::windows_app::meeting_start::PendingSpeechStart;
use crate::windows_app::speech_setup::SpeechConsent;
use crate::windows_app::view::audio::side_names;
use crate::windows_app::view::page::{self, Screen};
use crate::windows_app::{Desktop, SetupWindow};
use freely_desktop::cloud_speech::uses_speech_language;
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::theme::{space, text, Tone};
use freely_storage::{CloudSpeechProvider as Provider, SystemAudioScope};
use gpui::{div, prelude::*, px, rems, rgb, ClickEvent, Context, Div, SharedString, Stateful};

/// Whose sound is sent, by the names the person chose from.
fn sources(desktop: &Desktop, consent: &SpeechConsent, style: Style) -> Vec<String> {
    let audio = &consent.audio;
    let [you, others] = side_names(style);
    let microphone = audio.microphone_enabled.then(|| {
        let name = match audio.microphone_device_uid.as_deref() {
            Some(id) => desktop.sources.microphone_name(id).unwrap_or(id),
            None => style.t("Windows default", "По умолчанию в Windows"),
        };
        format!("{you} · {name}")
    });
    let computer = audio.system_audio_enabled.then(|| {
        let name = match (audio.system_scope, audio.application_bundle_id.as_deref()) {
            (SystemAudioScope::AllSystemAudio, _) => style
                .t("All system audio", "Весь системный звук")
                .to_owned(),
            (SystemAudioScope::Application, Some(id)) => {
                desktop.sources.chosen_application_name(id)
            }
            (SystemAudioScope::Application, None) => style
                .t("No application selected", "Приложение не выбрано")
                .to_owned(),
        };
        format!("{others} · {name}")
    });
    microphone.into_iter().chain(computer).collect()
}

/// The language the audio is heard in.
fn heard_in(start: &PendingSpeechStart, style: Style) -> &str {
    match start.disclosure.language.as_deref() {
        Some("en") => style.t("English", "английский"),
        Some("ru") => style.t("Russian", "русский"),
        Some("multi") | None => style.t("detected automatically", "определяется автоматически"),
        // Any other language keeps the exact code the provider gets.
        Some(code) => code,
    }
}

/// Who receives the audio, the exact address and who pays.
fn destination(start: &PendingSpeechStart, style: Style) -> Vec<String> {
    let settings = &start.consent.settings;
    let provider = speech_provider_label(settings.provider, style);
    let chunks = start.disclosure.chunks();
    // A server of one's own is known by its name on the network.
    let host = chunks
        .filter(|_| settings.provider == Provider::OpenAiCompatibleTranscription)
        .and_then(|details| Some(details.origin.split_once("://")?.1.to_owned()));
    let mut lines = vec![
        match host {
            Some(host) => format!("{} · {host}", style.t("Your server", "Ваш сервер")),
            None => format!("{provider} · {}", region_label(settings.region, style)),
        },
        format!(
            "{} · {}",
            style.t("Model", "Модель"),
            model_label(settings, style)
        ),
    ];
    lines.extend(settings.google_project.as_ref().map(|project| {
        format!(
            "{} · {project}",
            style.t("Google Cloud project", "Проект Google Cloud")
        )
    }));
    lines.extend(
        start
            .disclosure
            .endpoint()
            .map(|endpoint| format!("{} · {endpoint}", style.t("Address", "Адрес"))),
    );
    lines.push(match chunks {
        Some(details) => billing_note(settings.provider, details, style),
        None => bill(settings.provider, style).to_owned(),
    });
    lines
}

pub(in crate::windows_app::view) fn render_speech_consent(
    desktop: &Desktop,
    start: &PendingSpeechStart,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Screen {
    let ui = Ui {
        style,
        frame: accessibility,
        cx,
    };
    let consent = &start.consent;
    let can_confirm = consent.matches(&desktop.settings);
    let provider = consent.settings.provider;
    let title = match (provider, style.russian()) {
        (Provider::OpenAiCompatibleTranscription, _) => ui
            .tr(
                "Send this meeting's audio to your server?",
                "Отправлять звук этой встречи на ваш сервер?",
            )
            .to_owned(),
        (_, false) => format!(
            "Send this meeting's audio to {}?",
            speech_provider_label(provider, style)
        ),
        (_, true) => format!(
            "Отправлять звук этой встречи в {}?",
            speech_provider_label(provider, style)
        ),
    };
    let changed = (!can_confirm).then(|| {
        ui.tr(
            "Transcription settings changed. Cancel and review the connection before starting.",
            "Настройки расшифровки изменились. Отмените запуск и проверьте подключение.",
        )
    });

    // What is sent: the chosen sources, in the language they are heard in.
    let mut what = sources(desktop, consent, style);
    let answers = what.len();
    let spoken = format!(
        "{} · {}",
        ui.tr("Speech language", "Язык речи"),
        heard_in(start, style)
    );
    what.extend(start.disclosure.chunks().map(|_| {
        ui.tr(
            "Text appears after each phrase, not while people speak.",
            "Текст появляется после каждой фразы, а не по ходу речи.",
        )
        .to_owned()
    }));
    // A service that takes Freely's language can still get another one here;
    // the others keep theirs with the connection.
    let language = (can_confirm && uses_speech_language(provider))
        .then(|| speech_language(&consent.audio.speech_language, Some(start.id), ui));
    if language.is_none() {
        what.insert(answers, spoken.clone());
    }
    let until = vec![
        ui.tr("Until this meeting ends", "До конца этой встречи")
            .to_owned(),
        ui.tr(
            "You can stop sending at any time in the meeting panel. The next meeting asks again.",
            "Отправку можно остановить в любой момент в панели встречи. Перед следующей Freely спросит снова.",
        )
        .to_owned(),
    ];
    let rows = [
        (
            Icon::CallAudio,
            ui.tr("What is sent", "Что отправляется"),
            what,
            answers,
        ),
        (
            Icon::Cloud,
            ui.tr("Where", "Куда"),
            destination(start, style),
            1,
        ),
        (
            Icon::Clock,
            ui.tr("Until when", "До какого момента"),
            until,
            1,
        ),
    ];
    let mut lines = vec![title.clone()];
    lines.extend(changed.map(str::to_owned));
    for (_, title, answer, _) in &rows {
        lines.push((*title).to_owned());
        lines.extend(answer.iter().cloned());
    }
    if language.is_some() {
        lines.push(spoken);
    }
    let summary = ui.announces(Target::SpeechConsentDisclosure, &lines.join("\n"));

    let mut language = language;
    let mut facts = page::stack();
    for (index, (glyph, title, answer, answers)) in rows.into_iter().enumerate() {
        if index > 0 {
            facts = facts.child(page::hairline_over(2.125));
        }
        // The language is part of what is sent.
        facts = facts.child(row(style, glyph, title, answer, answers, language.take()));
    }
    let body = page::stack()
        .relative()
        .children(summary)
        .children(changed.map(|copy| page::trouble(Tone::Warning, copy, None)))
        .child(facts);

    let bind = ConsentButtons {
        request: start.id,
        accessibility,
        cx,
    };
    let cancel = ui.tr("Cancel", "Отмена");
    let agree = ui.tr("Agree and start meeting", "Согласиться и начать встречу");
    // A changed connection keeps Agree visible but unavailable, with the
    // reason in the page.
    Screen::new("cloud-speech-consent", title, body)
        .back(Some(page::way_back(
            bind.id("cancel-cloud-speech-consent"),
            cancel,
            false,
            |back| bind.bind(Target::CancelSpeechConsent, cancel, back, true),
        )))
        .primary(
            agree,
            bind.bind(
                Target::ConfirmSpeechConsent,
                agree,
                page::primary(bind.id("confirm-cloud-speech-consent"), agree)
                    .disabled(!can_confirm)
                    .build(style.theme),
                can_confirm,
            ),
        )
}

/// One answer of the page: its question, the short answer in its first
/// `answers` lines, then the exact names it rests on. A `choice` stands
/// between them.
fn row(
    style: Style,
    glyph: Icon,
    title: &'static str,
    lines: Vec<String>,
    answers: usize,
    choice: Option<Div>,
) -> page::Adaptive {
    let p = style.theme.palette;
    page::adaptive(move |room, _| {
        let label = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(space::L))
            .child(
                icon_sized(glyph, rems(1.125))
                    .flex_none()
                    .text_color(rgb(p.muted)),
            )
            // The question is muted and its answer is in ink, on one line.
            .child(page::paragraph(title, text::body(), rems(1.375), p.muted));
        // A long address wraps, so nothing of it is ever hidden.
        let mut lines = lines.into_iter();
        let short: Vec<_> = lines.by_ref().take(answers).collect();
        let answer = div()
            .flex()
            .flex_col()
            .min_w_0()
            .gap(px(space::XXS))
            .children(
                short
                    .into_iter()
                    .map(|line| page::paragraph(line, text::body(), rems(1.375), p.ink)),
            )
            .children(choice.map(|choice| choice.py(px(space::XS))))
            .children(
                lines.map(|line| page::paragraph(line, text::caption(), rems(1.125), p.muted)),
            );
        let row = div().flex().py(px(space::L));
        if room.wide() {
            row.items_start()
                .gap(px(space::L))
                .child(label.w(rems(11.5)))
                .child(answer.flex_1())
        } else {
            row.flex_col()
                .gap(px(space::S))
                .child(label)
                .child(answer.pl(rems(1.125)).ml(px(space::L)))
        }
    })
}

/// Keeps click and keyboard activation bound to the same disclosure as UI
/// Automation, even if the next meeting has identical settings.
struct ConsentButtons<'a> {
    request: uuid::Uuid,
    accessibility: Option<&'a AccessibilityFrame>,
    cx: &'a Context<'a, SetupWindow>,
}

impl ConsentButtons<'_> {
    /// Focus on one request's button never moves to the next request's.
    fn id(&self, name: &str) -> SharedString {
        format!("{name}:{}", self.request).into()
    }

    fn bind(
        &self,
        target: Target,
        label: &'static str,
        button: Stateful<Div>,
        enabled: bool,
    ) -> Stateful<Div> {
        let request = self.request;
        button
            .relative()
            .children(self.accessibility.map(|frame| {
                match enabled {
                    true => frame.marker(target, label.into(), None).into_any_element(),
                    false => frame
                        .disabled_marker(target, label.to_owned())
                        .into_any_element(),
                }
            }))
            .when(enabled, |button| {
                button.on_click(
                    self.cx
                        .listener(move |view, click: &ClickEvent, window, cx| {
                            // This page opens under the pointer that pressed
                            // Start, so the rest of a double click is not an
                            // answer.
                            if click.click_count() < 2
                                && view.actions.is_none()
                                && view.settings_accepts_control(window)
                                && view
                                    .speech_consent
                                    .as_ref()
                                    .is_some_and(|pending| pending.id == request)
                            {
                                invoke_setup(target, view, window, cx);
                            }
                        }),
                )
            })
    }
}
