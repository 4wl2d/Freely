use super::Style;
use crate::windows_app::accessibility::{
    Frame as AccessibilityFrame, Target as AccessibilityTarget,
};
use crate::windows_app::{AnswerLanguageOwner, SetupWindow, WhisperLanguageSelection};
use freely_storage::DesktopLocalSpeechModel;
use gpui::{div, prelude::*, Context, Div};

fn whisper_code(language: &str) -> &str {
    #[cfg(feature = "whisper-local")]
    let language = freely_stt::whisper_cpp::normalize_whisper_language(Some(language))
        .map_or(language, |code| code.unwrap_or("auto"));
    language
}

fn whisper_choices(style: Style) -> [(AccessibilityTarget, &'static str, &'static str); 3] {
    [
        (
            AccessibilityTarget::WhisperLanguageAuto,
            "whisper-language-auto",
            style.t("Automatically detect", "Определять автоматически"),
        ),
        (
            AccessibilityTarget::WhisperLanguageEnglish,
            "whisper-language-english",
            style.t("English", "Английский"),
        ),
        (
            AccessibilityTarget::WhisperLanguageRussian,
            "whisper-language-russian",
            style.t("Russian", "Русский"),
        ),
    ]
}

pub(super) fn whisper_language_name(saved: &str, style: Style) -> &str {
    let language = whisper_code(saved);
    whisper_choices(style)
        .iter()
        .find_map(|(target, _, label)| {
            (target.whisper_language() == Some(language)).then_some(*label)
        })
        .unwrap_or(language)
}

pub(super) fn render_whisper_language(
    saved: &str,
    meeting: Option<(uuid::Uuid, &DesktopLocalSpeechModel)>,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let language = whisper_code(saved);
    let current = whisper_language_name(saved, style);
    let choices = whisper_choices(style);
    let heading = if meeting.is_some() {
        style.t(
            "Whisper language for the next meeting",
            "Язык распознавания Whisper на следующей встрече",
        )
    } else {
        style.t("Whisper speech language", "Язык распознавания Whisper")
    };
    let title = format!("{heading} · {current}");
    let panel = if meeting.is_some() {
        div().flex().flex_wrap().items_center().gap_2()
    } else {
        style.card()
    };
    panel
        .child(
            div()
                .child(title.clone())
                .when_some(accessibility, |row, frame| {
                    row.relative().child(frame.marker(
                        AccessibilityTarget::WhisperLanguageStatus,
                        title,
                        None,
                    ))
                }),
        )
        .when(meeting.is_none(), |panel| {
            panel.child(style.muted(style.t(
                "Applies when you start the next meeting.",
                "Применится при запуске следующей встречи.",
            )))
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .children(choices.into_iter().map(|(target, id, label)| {
                    let emphasis = target.whisper_language() == Some(language);
                    if let Some((session, model)) = meeting {
                        let expected = WhisperLanguageSelection {
                            model: model.clone(),
                            language: saved.to_owned(),
                        };
                        style
                            .window_control(cx, id, label, emphasis, move |view, window, cx| {
                                if let Some(selected) = target.whisper_language() {
                                    view.choose_next_whisper_language(
                                        session, &expected, selected, window, cx,
                                    );
                                }
                            })
                            .when_some(accessibility, |button, frame| {
                                button.relative().child(frame.marker(
                                    target,
                                    format!("{heading} · {label}"),
                                    None,
                                ))
                            })
                    } else {
                        style.setup_control(cx, accessibility, target, id, label, emphasis)
                    }
                })),
        )
}

pub(super) fn render_answer_language(
    owner: AnswerLanguageOwner,
    saved: &str,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let current = match saved {
        "English" => style.t("English", "Английский"),
        "Russian" => style.t("Russian", "Русский"),
        other => other,
    };
    let label = format!(
        "{} · {current}",
        style.t(
            "Answer language for the next meeting",
            "Язык ответов на следующей встрече"
        ),
    );
    let choices = [
        (
            AccessibilityTarget::NextAnswerLanguageEnglish,
            "next-answer-language-english",
            style.t("English", "Английский"),
            style.t(
                "Answer in English next meeting",
                "Отвечать на английском на следующей встрече",
            ),
        ),
        (
            AccessibilityTarget::NextAnswerLanguageRussian,
            "next-answer-language-russian",
            style.t("Russian", "Русский"),
            style.t(
                "Answer in Russian next meeting",
                "Отвечать на русском на следующей встрече",
            ),
        ),
    ];
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(
            style
                .muted(label.clone())
                .when_some(accessibility, |row, frame| {
                    row.relative().child(frame.marker(
                        AccessibilityTarget::NextAnswerLanguageStatus,
                        label,
                        None,
                    ))
                }),
        )
        .children(choices.into_iter().filter_map(|(target, id, name, label)| {
            let selected = target.next_answer_language()?;
            let expected = saved.to_owned();
            Some(
                style
                    .window_control(cx, id, name, selected == saved, move |view, window, cx| {
                        view.choose_answer_language(owner, &expected, selected, window, cx);
                    })
                    .when_some(accessibility, |button, frame| {
                        button
                            .relative()
                            .child(frame.marker(target, label.into(), None))
                    }),
            )
        }))
}
