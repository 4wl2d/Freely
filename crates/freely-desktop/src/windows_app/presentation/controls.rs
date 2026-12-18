//! Render controls and bind their callbacks to the picker or output the
//! user saw. Mouse and UI Automation actions follow the same dispatch path.

use super::{LiveMeeting, Presentation, PresentationError, SetupWindow};
use crate::windows_app::accessibility::{Choice, Frame};
use crate::windows_app::view::Style;
use freely_core::GenerationIdentity;
use gpui::{div, prelude::*, px, Context, Div, FontWeight, WindowId};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::windows_app) enum Action {
    Open,
    Refresh(Uuid),
    Close(Uuid),
    Select(Uuid, usize),
    Start(Uuid, usize),
    Approve(WindowId, GenerationIdentity),
    Clear(WindowId, GenerationIdentity),
    Stop(WindowId),
}

impl Action {
    pub(in crate::windows_app) fn invoke(
        self,
        view: &mut SetupWindow,
        cx: &mut Context<SetupWindow>,
    ) {
        match self {
            Self::Open => view.open_presentation_picker(cx),
            Self::Refresh(revision) | Self::Close(revision) => {
                let current = view
                    .presentation_meeting()
                    .and_then(|meeting| meeting.presentation.picker.as_ref())
                    .is_some_and(|picker| picker.revision == revision);
                if !current {
                    return;
                }
                if matches!(self, Self::Close(_)) {
                    view.close_presentation_picker(cx);
                } else {
                    view.open_presentation_picker(cx);
                }
            }
            Self::Select(revision, index) => view.select_presentation_source(revision, index, cx),
            Self::Start(revision, index) => view.start_presentation(revision, index, cx),
            Self::Approve(output, identity) => {
                view.approve_presentation_answer(output, identity, cx)
            }
            Self::Clear(output, _) | Self::Stop(output) => {
                if view
                    .presentation_meeting()
                    .and_then(|live| live.presentation.output)
                    .is_some_and(|handle| handle.window_id() == output)
                {
                    if let Self::Clear(_, identity) = self {
                        view.clear_presentation_answer(identity, cx);
                    } else {
                        view.stop_presentation(cx);
                    }
                }
            }
        }
    }
}

pub(in crate::windows_app) fn render_controls(
    live: &LiveMeeting,
    privacy_enabled: bool,
    style: Style,
    accessibility: Option<&Frame>,
    cx: &Context<SetupWindow>,
) -> Div {
    let presentation = &live.presentation;
    let output = presentation.status(cx);
    let mut card = style.card().child(
        div()
            .font_weight(FontWeight::SEMIBOLD)
            .child("Freely Presentation"),
    );
    if let Some(output) = &output {
        card = card
            .child(style.choice_label(
                accessibility,
                format!(
                    "{} {}",
                    if output.ready {
                        style.t("Presenting", "Показываем")
                    } else {
                        style.t("Opening", "Подключаем")
                    },
                    output.title
                ),
            ))
            .child(style.choice_label(
                accessibility,
                if privacy_enabled {
                    style.t(
                        "Privacy also applies to Freely Presentation. Check what participants see.",
                        "Защита действует и для Freely Presentation. Проверьте, что видят участники.",
                    )
                } else {
                    style.t(
                        "Select the Freely Presentation window in your meeting app.",
                        "Выберите окно Freely Presentation в приложении для встречи.",
                    )
                },
            ));
    }
    if let Some(error) = presentation.error {
        card = card.child(style.choice_label(
            accessibility,
            match error {
                PresentationError::CannotList => style.t(
                    "Windows could not list windows for presentation.",
                    "Не удалось получить список окон для показа.",
                ),
                PresentationError::CannotStart => style.t(
                    "Could not start presenting this window. Choose a source again.",
                    "Не удалось начать показ окна. Выберите источник ещё раз.",
                ),
                PresentationError::SourceLost => style.t(
                    "The source became unavailable. Freely closed the presentation.",
                    "Источник стал недоступен. Freely завершил показ.",
                ),
            },
        ));
    }
    let card = render_picker(card, presentation, style, accessibility, cx);
    card.when_some(output, |card, output| {
        card.child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .when_some(output.approved, |actions, identity| {
                    actions.child(style.choice_control(
                        cx,
                        accessibility,
                        "presentation-clear-answer",
                        style.t(
                            "Remove answer from the presentation",
                            "Убрать ответ из показа",
                        ),
                        false,
                        Choice::Presentation(Action::Clear(output.id, identity)),
                    ))
                })
                .child(style.choice_control(
                    cx,
                    accessibility,
                    "presentation-stop",
                    style.t("Stop presenting", "Завершить показ"),
                    false,
                    Choice::Presentation(Action::Stop(output.id)),
                )),
        )
    })
}

fn render_picker(
    card: Div,
    presentation: &Presentation,
    style: Style,
    accessibility: Option<&Frame>,
    cx: &Context<SetupWindow>,
) -> Div {
    if let Some(picker) = &presentation.picker {
        let revision = picker.revision;
        card.when(
            picker.sources.is_empty() && presentation.error.is_none(),
            |card| {
                card.child(style.choice_label(
                    accessibility,
                    style.t(
                        "Open a window you want to present, then refresh the list.",
                        "Откройте окно для показа и обновите список.",
                    ),
                ))
            },
        )
        .child(
            div()
                .id("presentation-sources")
                .max_h(px(200.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_1()
                .children(picker.sources.iter().enumerate().map(|(index, source)| {
                    style.choice_control(
                        cx,
                        accessibility,
                        ("presentation-source", index),
                        source.title().to_owned(),
                        picker.selected == Some(index),
                        Choice::Presentation(Action::Select(revision, index)),
                    )
                })),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .when_some(picker.selected, |actions, index| {
                    actions.child(style.choice_control(
                        cx,
                        accessibility,
                        "presentation-start",
                        style.t("Present selected window", "Показать выбранное окно"),
                        true,
                        Choice::Presentation(Action::Start(revision, index)),
                    ))
                })
                .child(style.choice_control(
                    cx,
                    accessibility,
                    "presentation-refresh",
                    style.t("Refresh windows", "Обновить окна"),
                    false,
                    Choice::Presentation(Action::Refresh(revision)),
                ))
                .child(style.choice_control(
                    cx,
                    accessibility,
                    "presentation-picker-close",
                    style.t("Close picker", "Закрыть выбор"),
                    false,
                    Choice::Presentation(Action::Close(revision)),
                )),
        )
    } else {
        card.child(style.choice_control(
            cx,
            accessibility,
            "presentation-picker",
            style.t("Choose a window", "Выбрать окно"),
            false,
            Choice::Presentation(Action::Open),
        ))
    }
}
