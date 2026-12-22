//! The language people speak in a call and the language of the answers.
use super::setup::parts::{card, group, Press, Ui};
use super::{controls, page, Style};
use crate::windows_app::accessibility::{
    Frame as AccessibilityFrame, Target as AccessibilityTarget,
};
use crate::windows_app::speech_setup::Step as CloudStep;
use crate::windows_app::{AnswerLanguageOwner, SetupWindow, WhisperLanguageSelection};
use freely_desktop::kit::{self, Mark};
use freely_desktop::theme::{space, text};
use freely_storage::DesktopLocalSpeechModel;
use gpui::{div, prelude::*, px, rems, Context, Div, SharedString};

/// The least width of a choice's name beside its segments, in rems. With less
/// they stand under it, so no word of it breaks.
const NAME: f32 = 12.;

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

/// The same choices as words for the segments, in the same order.
fn whisper_segments(style: Style) -> [&'static str; 3] {
    [
        style.t("Auto", "Авто"),
        style.t("English", "Английский"),
        style.t("Russian", "Русский"),
    ]
}

/// The track of the choices. In a narrow window they go on in a second line.
fn segments(style: Style) -> Div {
    kit::segmented(style.theme).max_w_full().flex_wrap()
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

/// The speech language as one small choice: a word before it, or a row of its
/// own label. `request` is the consent page that asks about this language.
pub(super) fn speech_language_choices(saved: &str, request: Option<uuid::Uuid>, ui: Ui<'_>) -> Div {
    let language = whisper_code(saved);
    let style = ui.style;
    // The selected segment is lifted and bold, never colour alone.
    segments(style).children(
        whisper_choices(style)
            .into_iter()
            .zip(whisper_segments(style))
            .filter_map(|((target, id, name), label)| {
                let code = target.whisper_language()?;
                let press: Press = match request {
                    Some(request) => CloudStep::ConsentLanguage(request, code).into(),
                    None => target.into(),
                };
                Some(ui.segment(id, label, name, code == language, press))
            }),
    )
}

fn speech_language_label(style: Style) -> &'static str {
    style.t("Speech language", "Язык речи")
}

/// The same choice with its name, for the pages of setup.
pub(super) fn speech_language(saved: &str, request: Option<uuid::Uuid>, ui: Ui<'_>) -> Div {
    let label = speech_language_label(ui.style);
    let spoken = format!("{label} · {}", whisper_language_name(saved, ui.style));
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(space::M))
        .child(page::whole(
            kit::help(ui.style.theme, label)
                .relative()
                .children(ui.announces(AccessibilityTarget::WhisperLanguageStatus, &spoken)),
        ))
        .child(page::whole(speech_language_choices(saved, request, ui)))
}

/// The speech language of the next meeting in the Settings window.
fn speech_language_settings(saved: &str, ui: Ui<'_>) -> Div {
    let style = ui.style;
    let label = speech_language_label(style);
    let spoken = format!("{label} · {}", whisper_language_name(saved, style));
    let words = page::row_text(
        ui.tr("What people speak", "На каком языке говорят"),
        Some(
            ui.tr(
                "Applies from the next meeting",
                "Действует со следующей встречи",
            )
            .into(),
        ),
    );
    group(style, label, None).child(card(
        style,
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(space::M))
            .px(px(page::ROW_REACH))
            .py(px(space::S))
            .child(
                words
                    .flex_basis(rems(NAME))
                    .text_size(text::body())
                    .relative()
                    .children(ui.announces(AccessibilityTarget::WhisperLanguageStatus, &spoken)),
            )
            .child(speech_language_choices(saved, None, ui)),
    ))
}

/// The name of a choice between the rows of a page, in their type.
fn row_title(title: impl Into<SharedString>) -> Div {
    page::row_text(title, None)
        .flex_basis(rems(NAME))
        .text_size(text::body())
        .line_height(rems(1.3125))
}

pub(super) fn render_whisper_language(
    saved: &str,
    meeting: Option<(uuid::Uuid, &DesktopLocalSpeechModel)>,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let Some((session, model)) = meeting else {
        let ui = Ui {
            style,
            frame: accessibility,
            cx,
        };
        return speech_language_settings(saved, ui);
    };
    let language = whisper_code(saved);
    let heading = style.t(
        "Whisper language for the next meeting",
        "Язык расшифровки Whisper на следующей встрече",
    );
    let title = format!("{heading} · {}", whisper_language_name(saved, style));
    // The lit segment beside it says the language.
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(row_title(heading).when_some(accessibility, |row, frame| {
            row.relative().child(frame.marker(
                AccessibilityTarget::WhisperLanguageStatus,
                title,
                None,
            ))
        }))
        .child(
            // The selected segment is lifted and bold, never colour alone.
            segments(style).children(
                whisper_choices(style)
                    .into_iter()
                    .zip(whisper_segments(style))
                    .map(|((target, id, label), short)| {
                        let selected = target.whisper_language() == Some(language);
                        let segment = kit::segment(style.theme, id, short, selected);
                        let expected = WhisperLanguageSelection {
                            model: model.clone(),
                            language: saved.to_owned(),
                        };
                        controls::activate(segment, true, cx, move |view, window, cx| {
                            if let Some(selected) = target.whisper_language() {
                                view.choose_next_whisper_language(
                                    session, &expected, selected, window, cx,
                                );
                            }
                        })
                        .when_some(accessibility, |button, frame| {
                            button.relative().child(frame.row_marker(
                                target,
                                format!("{heading} · {label}"),
                                Mark::Radio,
                                selected,
                            ))
                        })
                    }),
            ),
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
    // The lit segment beside it says the language.
    let shown = match saved {
        "English" | "Russian" => style
            .t(
                "Answer language, next meeting",
                "Язык ответов, следующая встреча",
            )
            .to_owned(),
        _ => label.clone(),
    };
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
        .child(row_title(shown).when_some(accessibility, |row, frame| {
            row.relative().child(frame.marker(
                AccessibilityTarget::NextAnswerLanguageStatus,
                label,
                None,
            ))
        }))
        .child(segments(style).children(choices.into_iter().filter_map(
            |(target, id, name, label)| {
                let selected = target.next_answer_language()?;
                let expected = saved.to_owned();
                let on = selected == saved;
                let segment = kit::segment(style.theme, id, name, on);
                // These stay buttons, which the hosted probes invoke by
                // name. The current choice adds its state to the name.
                let label = if on {
                    format!("{label} · {}", style.t("Selected", "Выбрано"))
                } else {
                    label.to_owned()
                };
                Some(
                    controls::activate(segment, true, cx, move |view, window, cx| {
                        view.choose_answer_language(owner, &expected, selected, window, cx);
                    })
                    .when_some(accessibility, |button, frame| {
                        button.relative().child(frame.marker(target, label, None))
                    }),
                )
            },
        )))
}
