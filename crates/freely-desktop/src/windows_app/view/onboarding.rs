//! First-run pages keep the ordinary provider editors and exact meeting start path.
use super::answers::{reconnect_notice, selected_answer};
use super::audio::{render_model, render_sources, source_labels};
use super::languages::{render_whisper_language, whisper_language_name};
use super::speech::{render_speech_preferences, speech_provider_label};
use super::Style;
use crate::windows_app::accessibility::{Frame, Target};
use crate::windows_app::{can_choose_whisper_language, Desktop, ModelState, SetupWindow, Step};
use freely_desktop::onboarding::whisper_name;
use freely_desktop::windows_onboarding::{Action, Audio, Guide};
use freely_storage::{AudioPreferences, DesktopLocalSpeechModel, SystemAudioScope};
use gpui::{div, prelude::*, px, rgb, Context, Div, FontWeight};

fn heading(
    step: Step,
    desktop: &Desktop,
    frame: Option<&Frame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let copy = step.copy(style.russian());
    let description = if let (Step::Speech, Some(saved)) = (step, &desktop.settings.cloud_speech) {
        format!(
            "{} · {}. {}",
            speech_provider_label(saved.provider, style),
            saved.model,
            style.t(
                "Freely asks before sharing audio for each meeting.",
                "Freely запросит согласие на отправку звука перед каждой встречей.",
            )
        )
    } else {
        copy.description.to_owned()
    };
    let progress = format!(
        "{} {} / {}",
        style.t("Step", "Шаг"),
        step.number(),
        Step::COUNT
    );
    let privacy = style.t(
        "Freely listens only after you start a meeting. Local transcription keeps audio on this PC. Cloud transcription needs your approval.",
        "Захват начнётся после нажатия «Начать встречу». При локальной расшифровке звук остаётся на компьютере. Для облачной нужно ваше согласие.",
    );
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(style.accent))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(progress.clone()),
                )
                .child(if step == Step::Welcome {
                    style.setup_control(
                        cx,
                        frame,
                        Target::WelcomeLanguage,
                        "welcome-language",
                        style.alternate_language(),
                        false,
                    )
                } else {
                    style.setup_control(
                        cx,
                        frame,
                        Target::GuideBack,
                        "guide-back",
                        style.t("Back", "Назад"),
                        false,
                    )
                }),
        )
        .child(
            div()
                .flex()
                .gap_1()
                .children((1..=Step::COUNT).map(|index| {
                    div()
                        .flex_1()
                        .h(px(3.))
                        .rounded_md()
                        .bg(rgb(if index <= step.number() {
                            style.accent
                        } else {
                            style.outline
                        }))
                })),
        )
        .child(
            div()
                .mt_2()
                .text_xl()
                .font_weight(FontWeight::SEMIBOLD)
                .child(copy.title),
        )
        .child(style.muted(description.clone()))
        .when(step == Step::Welcome, |header| {
            header.child(style.muted(privacy))
        })
        .when_some(frame, |header, frame| {
            let privacy = if step == Step::Welcome { privacy } else { "" };
            header.relative().child(frame.marker(
                Target::WelcomeIntro,
                format!("{}. {description} {privacy} {progress}", copy.title),
                None,
            ))
        })
}

pub(super) fn render(
    guide: Guide,
    desktop: &Desktop,
    view: &SetupWindow,
    frame: Option<&Frame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    if desktop.onboarding == Some(Step::Answers) && desktop.sources.busy {
        return style.card().child(style.choice_label(
            frame,
            style.t(
                "Checking that your audio sources are still available…",
                "Проверяем доступность выбранных источников звука…",
            ),
        ));
    }
    let step = guide.step;
    let copy = step.copy(style.russian());
    let button = |target, id: &'static str, label: &str, primary| {
        style.setup_control(cx, frame, target, id, label, primary)
    };
    let page = div()
        .flex()
        .flex_col()
        .gap_3()
        .child(heading(step, desktop, frame, style, cx));
    let actions = div().flex().flex_wrap().items_center().gap_2();
    match step {
        Step::Welcome => page.child(actions.child(button(
            Target::WelcomeStart,
            "welcome-start",
            copy.next,
            true,
        ))),
        Step::Audio => {
            let audio = &desktop.settings.preferences.audio;
            let message = audio_message(guide.audio, audio, style);
            page.child(render_sources(desktop, frame, style, cx))
                .child(style.choice_label(frame, message))
                .when(audio.microphone_enabled, |page| page.child(style.choice_label(frame, style.t(
                    "Allow desktop apps to use the microphone in Windows. Freely checks access at meeting start.",
                    "Разрешите классическим приложениям доступ к микрофону в Windows. Freely проверит его при запуске встречи.",
                ))))
                .child(actions
                    .when(guide.next(Action::ConfirmAudio).is_some(), |row| row.child(button(
                        Target::GuideConfirmAudio, "guide-confirm-audio", copy.next, true,
                    )))
                    .when(matches!(guide.audio, Audio::MissingApplication | Audio::MissingMicrophone)
                        && desktop.chooser.is_none(), |row| row.child(button(
                            Target::GuideRefresh, "guide-refresh", style.t("Refresh sources", "Обновить список"), true,
                        )))
                    .when(audio.microphone_enabled, |row| row.child(button(
                        Target::GuidePrivacy, "guide-mic-settings", style.t("Microphone settings", "Настройки микрофона"), false,
                    ))))
        }
        Step::Speech => page
            .when(
                desktop.settings.cloud_speech.is_none()
                    || matches!(desktop.local_model.state, ModelState::Downloading),
                |page| {
                    page.child(render_model(
                        desktop,
                        view.local_model_options_open,
                        true,
                        frame,
                        style,
                        cx,
                    ))
                },
            )
            .when(can_choose_whisper_language(&desktop.settings), |page| {
                page.child(render_whisper_language(
                    &desktop.settings.preferences.audio.speech_language,
                    None,
                    frame,
                    style,
                    cx,
                ))
            })
            .when(guide.next(Action::ConfirmSpeech).is_some(), |page| {
                page.child(actions.child(button(
                    Target::GuideConfirmSpeech,
                    "guide-confirm-speech",
                    copy.next,
                    true,
                )))
            })
            .child(render_speech_preferences(desktop, frame, style, cx)),
        Step::Answers => {
            let saved = selected_answer(desktop, style);
            let can_use = guide.next(Action::UseAnswers).is_some();
            page.child(style.card()
                .when_some(saved.filter(|_| can_use), |card, selected| card.child(style.choice_label(frame, format!(
                    "{} · {selected}", style.t("Selected", "Выбрано"),
                ))))
                .when(desktop.answers_rejected(), |card| card.child(style.choice_label(frame, reconnect_notice(style))))
                .child(style.choice_label(frame, style.t(
                    "The selected AI receives conversation context for requested answers and any automatic hints you enable.",
                    "Выбранный ИИ получает контекст разговора для ответов по запросу и автоматических подсказок, если вы их включите.",
                ))))
                .child(actions
                    .when(can_use, |row| row.child(button(
                        Target::GuideUseAnswers, "guide-use-answers", style.t("Use selected AI", "Использовать выбранный ИИ"), true,
                    )))
                    .child(button(Target::GuideTranscriptionOnly, "guide-transcript", copy.next, !can_use))
                    .child(button(Target::ConnectAnswers, "guide-connect", if desktop.answers_rejected() {
                        style.t("Reconnect AI", "Подключить ИИ заново")
                    } else if can_use {
                        style.t("Change AI connection", "Изменить подключение ИИ")
                    } else {
                        style.t("Connect AI", "Подключить ИИ")
                    }, false)))
        }
        Step::Ready => page
            .child(review(desktop, view.transcription_only, frame, style))
            .child(
                actions
                    .when(desktop.can_start(view.transcription_only), |actions| {
                        actions.child(button(Target::StartMeeting, "start", copy.next, true))
                    })
                    .child(button(
                        Target::GuideMoreOptions,
                        "guide-options",
                        style.t("More meeting options", "Другие настройки встречи"),
                        false,
                    )),
            ),
    }
}

fn audio_message(state: Audio, audio: &AudioPreferences, style: Style) -> &'static str {
    match state {
        Audio::Checking => style.t("Looking for sources…", "Ищем источники звука…"),
        Audio::Disabled => style.t(
            "Choose at least one source to continue.",
            "Чтобы продолжить, выберите хотя бы один источник.",
        ),
        Audio::MissingMicrophone => style.t(
            "Connect the microphone and refresh, or turn it off to use computer audio alone.",
            "Подключите микрофон и обновите список или отключите его и оставьте только звук компьютера.",
        ),
        Audio::MissingApplication => style.t(
            "Open the meeting app and refresh, or turn computer audio off.",
            "Откройте приложение встречи и обновите список или отключите звук компьютера.",
        ),
        Audio::Selected if !audio.system_audio_enabled => style.t(
            "Microphone only. Add a meeting app to include other speakers.",
            "Только микрофон. Чтобы слышать собеседников, добавьте приложение встречи.",
        ),
        Audio::Selected if audio.system_scope == SystemAudioScope::AllSystemAudio => style.t(
            "All computer audio selected. This includes sounds from other apps.",
            "Выбран весь звук компьютера, включая звуки других приложений.",
        ),
        Audio::Selected => style.t(
            "Meeting app selected. A browser can include audio from other tabs.",
            "Приложение выбрано. Браузер может передавать звук других вкладок.",
        ),
    }
}

fn review(desktop: &Desktop, transcription_only: bool, frame: Option<&Frame>, style: Style) -> Div {
    let (mic, app) = source_labels(desktop, style);
    let speech = match &desktop.settings.cloud_speech {
        Some(saved) => format!(
            "{} · {}",
            speech_provider_label(saved.provider, style),
            saved.model
        ),
        None => match &desktop.settings.local_speech {
            DesktopLocalSpeechModel::Parakeet => "Parakeet TDT v3".to_owned(),
            DesktopLocalSpeechModel::Whisper { model_id } => {
                let language = whisper_language_name(
                    &desktop.settings.preferences.audio.speech_language,
                    style,
                );
                format!("{} · {language}", whisper_name(model_id))
            }
        },
    };
    let answer = selected_answer(desktop, style)
        .filter(|_| !transcription_only)
        .unwrap_or_else(|| Step::Answers.copy(style.russian()).next.to_owned());
    let rows = [
        (style.t("Microphone", "Микрофон"), mic),
        (style.t("Computer audio", "Звук компьютера"), app),
        (style.t("Transcription", "Расшифровка"), speech.as_str()),
        (style.t("AI answers", "Ответы ИИ"), answer.as_str()),
    ];
    style
        .card()
        .children(
            rows.into_iter()
                .map(|(label, value)| style.choice_label(frame, format!("{label} · {value}"))),
        )
        .when(desktop.settings.cloud_speech.is_some(), |card| {
            card.child(style.choice_label(
                frame,
                style.t(
                    "You’ll review the audio destination before capture starts.",
                    "Перед запуском вы сможете проверить, куда будет отправляться звук.",
                ),
            ))
        })
}
