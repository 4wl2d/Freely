use super::appearance::hint_issue_message;
use super::style::transcription_status;
use super::Style;
use crate::windows_app::accessibility::{
    readable_answer_text, Choice as AccessibilityChoice, Frame as AccessibilityFrame,
    Target as AccessibilityTarget,
};
use crate::windows_app::presentation::{self, completed_answer};
use crate::windows_app::{LiveMeeting, SetupWindow};
use freely_app::AnswerRetry;
use freely_core::AnswerLifecycle;
use freely_desktop::answer_actions::AnswerAction;
use freely_desktop::scene_trace::{self, TextScene};
use gpui::{div, prelude::*, Context, Div, FontWeight};

pub(super) fn render_answer(
    live: &LiveMeeting,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    if live.transcription_only {
        return transcription_status(
            style.t(
                "Transcription only for this meeting.",
                "На этой встрече только расшифровка.",
            ),
            accessibility,
            style,
        );
    }
    if !live.has_answers {
        return style.muted(style.t(
            "Connect an answer model before the next meeting.",
            "Подключите модель ответов перед следующей встречей.",
        ));
    }
    let card = style
        .card()
        .p_3()
        .when_some(live.hotkey_issue, |card, issue| {
            card.child(style.muted(hint_issue_message(issue, style)))
                .when(
                    !live.preferences_open && !live.screen_control.blocks_questions(),
                    |card| {
                        card.child(style.setup_control(
                            cx,
                            accessibility,
                            AccessibilityTarget::OpenShortcuts,
                            "fix-hint-shortcut",
                            style.t("Change shortcut", "Изменить сочетание"),
                            false,
                        ))
                    },
                )
        });
    let header = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(style.t("Answer", "Ответ")),
        )
        .children(answer_controls(live, accessibility, style, cx));
    let composer = live.question.as_ref().map(|question| {
        div()
            .id("question-composer")
            .anchor_scroll(Some(question.anchor.clone()))
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .child(style.muted(style.t("Your question", "Ваш вопрос")))
                    .when(live.can_request_answer(), |row| {
                        row.child(style.control(
                            cx,
                            "submit-meeting-question",
                            style.t("Send · Enter", "Отправить · Enter"),
                            true,
                            SetupWindow::submit_question,
                        ))
                        .child(style.muted(
                            style.t("Shift+Enter for a new line", "Shift+Enter для новой строки"),
                        ))
                    }),
            )
            .child(question.input.clone())
    });
    let Some(answer) = live.answer.presentation.displayed() else {
        return card.child(header).children(composer);
    };
    let presentation_output = completed_answer(&live.answer)
        .and_then(|_| live.presentation.status(cx))
        .filter(|output| output.ready && output.approved.is_none())
        .map(|output| output.id);
    let answer_identity = answer.identity;
    let frozen = live.answer.presentation.is_pinned().then(|| {
        let (en, ru) = freely_desktop::answer_actions::frozen_status(
            live.answer.controls.new_answer_available,
        );
        style.t(en, ru)
    });
    let state = match answer.lifecycle {
        AnswerLifecycle::Waiting => style.t("Waiting…", "Ожидание…"),
        AnswerLifecycle::Streaming => style.t("Generating…", "Генерируем…"),
        AnswerLifecycle::Completed => style.t("Complete", "Готово"),
        AnswerLifecycle::Interrupted => style.t("Interrupted", "Ответ прерван"),
        AnswerLifecycle::Cancelled => style.t("Stopped", "Остановлено"),
        AnswerLifecycle::Failed => style.t("Connection failed", "Ошибка подключения"),
    };
    card.child(header.child(style.muted(frozen.unwrap_or(state))))
        .when_some(
            live.answer_text
                .as_ref()
                .filter(|_| !answer.text.is_empty()),
            |card, field| {
                let text = scene_trace::observe(
                    field.clone(),
                    Some(TextScene::Answer {
                        generation_id: answer_identity.generation_id.raw_value(),
                        completed: answer.lifecycle == AnswerLifecycle::Completed,
                    }),
                );
                if let (Some(frame), Some(value)) = (accessibility, readable_answer_text(answer)) {
                    card.child(div().relative().child(text).child(frame.marker(
                        AccessibilityTarget::Answer,
                        frozen.unwrap_or_else(|| style.t("Answer", "Ответ")).into(),
                        Some(value.to_owned()),
                    )))
                } else {
                    card.child(text)
                }
            },
        )
        .when_some(answer.error.as_ref(), |card, error| {
            card.child(style.muted(error.user_action.clone()))
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_1()
                .text_sm()
                .children(AnswerAction::ALL.into_iter().filter_map(|action| {
                    // Clear is deliberately available through Actions only.
                    if action == AnswerAction::Clear {
                        return None;
                    }
                    let generation = live.answer_action(action)?;
                    let (english, russian) = action.name();
                    let label = style.t(english, russian);
                    let target = AccessibilityTarget::from(action);
                    Some(
                        style
                            .control(cx, action.id(), label, false, move |view, cx| {
                                view.perform_answer_action(action, generation, cx)
                            })
                            .when_some(accessibility, |button, frame| {
                                button
                                    .relative()
                                    .child(frame.marker(target, label.into(), None))
                            }),
                    )
                }))
                .when_some(presentation_output, |element, output_id| {
                    element.child(style.choice_control(
                        cx,
                        accessibility,
                        "approve-presentation-answer",
                        style.t(
                            "Show this answer in the presentation",
                            "Показать этот ответ",
                        ),
                        false,
                        AccessibilityChoice::Presentation(presentation::Action::Approve(
                            output_id,
                            answer_identity,
                        )),
                    ))
                }),
        )
        .children(composer)
}

fn answer_controls(
    live: &LiveMeeting,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Option<Div> {
    let freely_app::AnswerControls { stop, retry, .. } = live.answer_controls();
    if stop.is_none() && retry.is_none() {
        return None;
    }
    Some(
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .when_some(stop, |controls, generation| {
                let label = style.t("Stop answer", "Остановить ответ");
                controls.child(
                    style
                        .control(cx, "answer-stop", label, false, move |view, cx| {
                            view.stop_answer(generation, cx)
                        })
                        .when_some(accessibility, |button, frame| {
                            button.relative().child(frame.marker(
                                AccessibilityTarget::StopAnswer,
                                label.into(),
                                None,
                            ))
                        }),
                )
            })
            .when_some(retry, |controls, retry| {
                let label = match retry {
                    AnswerRetry::Text(_) => style.t("Retry", "Повторить"),
                    AnswerRetry::Screen(_) => {
                        style.t("Retry with a new frame", "Повторить с новым кадром")
                    }
                };
                controls.child(
                    style
                        .window_control(
                            cx,
                            "answer-retry",
                            label,
                            false,
                            move |view, window, cx| view.repeat_answer(retry, window, cx),
                        )
                        .when_some(accessibility, |button, frame| {
                            button.relative().child(frame.marker(
                                AccessibilityTarget::RetryAnswer,
                                label.into(),
                                None,
                            ))
                        }),
                )
            }),
    )
}
