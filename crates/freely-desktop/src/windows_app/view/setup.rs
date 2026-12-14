use super::answers::render_answer_preferences;
use super::appearance::configured_hint_label;
use super::audio::{render_model, render_sources};
use super::speech::render_speech_preferences;
use super::style::transcription_status;
use super::Style;
use crate::windows_app::accessibility::{
    Frame as AccessibilityFrame, Target as AccessibilityTarget,
};
use crate::windows_app::meeting_context::{self, MeetingContextDraft};
use crate::windows_app::{Desktop, ModelState, SetupWindow};
use gpui::{div, prelude::*, Context, Div, FontWeight};

pub(super) fn render_welcome(
    desktop: &Desktop,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let title = style.t("Welcome to Freely", "Добро пожаловать в Freely");
    let sources = style.t(
        "When you select Start meeting, Freely listens to the microphone and meeting app you choose.",
        "После нажатия «Начать встречу» Freely захватывает звук с выбранного микрофона и из выбранного приложения.",
    );
    let privacy = style.t(
        "Local transcription keeps audio on this PC. Cloud transcription needs separate approval to send audio. The selected AI receives conversation context for requested answers and automatic hints when enabled.",
        "При локальной расшифровке звук остаётся на компьютере. Для облачной расшифровки нужно отдельное согласие на отправку звука. Выбранный ИИ получает контекст разговора для ответов по запросу и для автоматических подсказок, если они включены.",
    );
    div()
        .flex()
        .flex_col()
        .gap_4()
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .text_xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(style.setup_control(
                    cx,
                    accessibility,
                    AccessibilityTarget::WelcomeLanguage,
                    "welcome-language",
                    style.alternate_language(),
                    false,
                )),
        )
        .child(
            div()
                .relative()
                .flex()
                .flex_col()
                .gap_4()
                .child(style.muted(sources))
                .child(style.muted(privacy))
                .when_some(accessibility, |intro, frame| {
                    intro.child(frame.marker(
                        AccessibilityTarget::WelcomeIntro,
                        format!("{title}. {sources} {privacy}"),
                        None,
                    ))
                }),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(style.setup_control(
                    cx,
                    accessibility,
                    AccessibilityTarget::WelcomeLocal,
                    "welcome-local",
                    style.t(
                        "Start with local transcription",
                        "Начать с локальной расшифровки",
                    ),
                    true,
                ))
                .child(style.setup_control(
                    cx,
                    accessibility,
                    AccessibilityTarget::WelcomeConnectAnswers,
                    "welcome-connect-ai",
                    style.t("Connect AI", "Подключить ИИ"),
                    false,
                )),
        )
        .when_some(desktop.error.as_ref(), |welcome, error| {
            welcome.child(style.muted(error.clone()))
        })
}

pub(super) fn render_setup(
    desktop: &Desktop,
    transcription_only: bool,
    model_options_open: bool,
    context_draft: Option<&MeetingContextDraft>,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_4()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(style.t("Prepare a meeting", "Подготовка к встрече")),
                )
                .child(div().flex().flex_wrap().gap_2()
                    .child(style.setup_control(
                        cx,
                        accessibility,
                        AccessibilityTarget::Language,
                        "language",
                        style.alternate_language(),
                        false,
                    ))
                    .child(style.setup_control(
                        cx,
                        accessibility,
                        AccessibilityTarget::OpenSettings,
                        "open-settings",
                        style.t("Settings", "Настройки"),
                        false,
                    )),
                ),
        )
        .child(style.muted(if desktop.settings.cloud_speech.is_some() {
            style.t(
                "Confirm which audio to share with the transcription provider before you start.",
                "Перед началом подтвердите, какие источники звука получит провайдер расшифровки.",
            )
        } else {
            style.t(
                "Transcription is local by default. Cloud transcription requires your approval before audio is sent. Capture starts when you start the meeting.",
                "По умолчанию расшифровка локальная. Для отправки звука в облачный сервис нужно ваше согласие. Захват начнётся после запуска встречи.",
            )
        }))
        .when(
            desktop.settings.cloud_speech.is_none()
                || matches!(desktop.local_model.state, ModelState::Downloading),
            |panel| {
                panel.child(render_model(
                    desktop,
                    model_options_open,
                    true,
                    accessibility,
                    style,
                    cx,
                ))
            },
        )
        .child(render_speech_preferences(desktop, accessibility, style, cx))
        .child(render_sources(desktop, accessibility, style, cx))
        .child(meeting_context::render(context_draft, style, cx))
        .child(render_answer_preferences(desktop, accessibility, style, cx).when(
            desktop.settings.has_answer_provider(),
            |card| {
                let (status, target, label) = if transcription_only {
                    (
                        style.t(
                            "Transcription only for this meeting. Freely will skip the saved answer model.",
                            "На этой встрече будет только расшифровка. Freely не будет использовать сохранённую модель ответов.",
                        ),
                        AccessibilityTarget::UseSavedAnswerModel,
                        style.t("Use saved answer model", "Использовать сохранённую модель ответов"),
                    )
                } else {
                    (
                        style.t(
                            "Answers are enabled for this meeting.",
                            "На этой встрече включены ответы.",
                        ),
                        AccessibilityTarget::UseTranscriptionOnly,
                        style.t("Transcription only", "Только расшифровка"),
                    )
                };
                card.child(transcription_status(status, accessibility, style))
                    .child(style.setup_control(cx, accessibility, target, "meeting-answer-mode", label, false))
            },
        ))
        .child(style.setup_control(
            cx,
            accessibility,
            AccessibilityTarget::OpenShortcuts,
            "hint-shortcut-settings",
            &format!(
                "{} · {}",
                style.t("Interface and shortcuts", "Интерфейс и клавиши"),
                configured_hint_label(desktop, style),
            ),
            false,
        ))
        .when(desktop.can_start(), |container| {
            container.child(style.setup_control(
                cx,
                accessibility,
                AccessibilityTarget::StartMeeting,
                "start",
                style.t("Start meeting", "Начать встречу"),
                true,
            ))
        })
}
