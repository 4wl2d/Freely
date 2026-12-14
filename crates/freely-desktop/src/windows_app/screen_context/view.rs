//! Paint the same actions that the accessibility tree can invoke.

use super::{Action, Notice, RegionFields, ReviewAction, ReviewedFrame, ScreenPanel};
use crate::windows_app::accessibility::{Choice, Frame};
use crate::windows_app::view::Style;
use crate::windows_app::{LiveMeeting, SetupWindow};
use freely_core::VisualSnapshotId;
use gpui::{div, img, prelude::*, px, Context, Div, ObjectFit};

impl Notice {
    fn label(self, style: Style) -> &'static str {
        match self {
            Self::Picker => style.t(
                "Could not open the Windows source picker.",
                "Не удалось открыть выбор источника Windows.",
            ),
            Self::Preview => style.t(
                "Could not preview the source. Choose it again.",
                "Не удалось показать кадр. Выберите источник снова.",
            ),
            Self::SourceLost => style.t(
                "The selected source is unavailable.",
                "Выбранный источник недоступен.",
            ),
            Self::Stale => style.t(
                "The preview or consent changed. Choose a new source.",
                "Кадр или согласие изменились. Выберите источник снова.",
            ),
            Self::Region => style.t(
                "Enter a region within the source, at least 8 × 8 pixels.",
                "Введите область внутри источника размером не менее 8 × 8 пикселей.",
            ),
            Self::Question => style.t(
                "Write a question before sending the image.",
                "Введите вопрос перед отправкой кадра.",
            ),
            Self::RetryChanged => style.t(
                "The answer changed. Close screen context and try again.",
                "Ответ изменился. Закройте контекст экрана и повторите попытку.",
            ),
        }
    }
}

pub(in crate::windows_app) fn render(
    live: &LiveMeeting,
    style: Style,
    accessibility: Option<&Frame>,
    cx: &Context<SetupWindow>,
) -> Div {
    let state = &live.screen_control;
    let Some(recipient) = live.meeting.screen.recipient() else {
        return div();
    };
    let action = match state.panel {
        ScreenPanel::Automatic => return automatic(live, style, accessibility, cx),
        ScreenPanel::Closed => {
            return div().child(style.choice_control(
                cx,
                accessibility,
                "screen-context-open",
                style.t("Screen context", "Контекст экрана"),
                false,
                Choice::Screen(Action::Open),
            ));
        }
        ScreenPanel::Review(action) => action,
    };

    let mut card = style.card().child(style.choice_label(
        accessibility,
        format!(
            "{} · {} · {}",
            style.t("Image recipient", "Получатель кадра"),
            recipient.provider_label,
            recipient.model_id
        ),
    ));
    if matches!(action, ReviewAction::Retry(_)) {
        card = card.child(style.choice_label(
            accessibility,
            style.t(
                "Review and approve a new frame to retry this answer.",
                "Просмотрите и подтвердите новый кадр, чтобы повторить ответ.",
            ),
        ));
    }
    if let Some(source) = &state.source_label {
        card = card.child(style.choice_label(
            accessibility,
            format!(
                "{} · {}",
                style.t("Selected source", "Выбранный источник"),
                source,
            ),
        ));
    }
    let pending = if state.picking {
        Some(style.t(
            "Waiting for Windows source picker…",
            "Ожидаем выбора источника Windows…",
        ))
    } else if state.preparing {
        Some(style.t("Preparing preview…", "Готовим предпросмотр…"))
    } else if state.pending_approval.is_some() {
        Some(if action == ReviewAction::Automatic {
            style.t(
                "Turning on automatic screen context…",
                "Включаем автоматический контекст экрана…",
            )
        } else {
            style.t(
                "Waiting for the meeting to accept this frame…",
                "Ожидаем подтверждения кадра от сессии…",
            )
        })
    } else {
        None
    };
    for label in [pending, state.notice.map(|notice| notice.label(style))]
        .into_iter()
        .flatten()
    {
        card = card.child(style.choice_label(accessibility, label));
    }
    if let Some(preview) = &state.preview {
        card = review(card, preview, action, live, style, accessibility, cx);
    }
    card.child(
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .when(
                !state.picking && state.pending_approval.is_none(),
                |controls| {
                    controls.child(style.choice_control(
                        cx,
                        accessibility,
                        "screen-source-choose",
                        style.t("Choose window or display", "Выбрать окно или дисплей"),
                        false,
                        Choice::Screen(Action::Choose),
                    ))
                },
            )
            .child(style.choice_control(
                cx,
                accessibility,
                "screen-context-close",
                style.t("Close and revoke", "Закрыть и отозвать"),
                false,
                Choice::Screen(Action::Close),
            )),
    )
}

fn automatic(
    live: &LiveMeeting,
    style: Style,
    accessibility: Option<&Frame>,
    cx: &Context<SetupWindow>,
) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .when_some(
            live.screen_control.source_label.as_ref(),
            |status, label| {
                status.child(style.choice_label(
                    accessibility,
                    format!(
                        "{} · {}",
                        style.t("Automatic screen context", "Автоматический контекст экрана"),
                        label
                    ),
                ))
            },
        )
        .child(style.choice_control(
            cx,
            accessibility,
            "screen-auto-turn-off",
            style.t(
                "Turn automatic screen context off",
                "Отключить автоматический контекст экрана",
            ),
            true,
            Choice::Screen(Action::Close),
        ))
}

fn review(
    mut card: Div,
    preview: &ReviewedFrame,
    action: ReviewAction,
    live: &LiveMeeting,
    style: Style,
    accessibility: Option<&Frame>,
    cx: &Context<SetupWindow>,
) -> Div {
    let reviewed = preview.frame.id;
    card = card.child(
        img(preview.image.clone())
            .object_fit(ObjectFit::Contain)
            .w_full()
            .h(px(196.0)),
    );
    if let Some([x, y, width, height]) = preview.frame.selection.display_crop {
        card = card.child(style.choice_label(
            accessibility,
            format!(
                "{} · {width} × {height} · {x}, {y}",
                style.t("Region", "Область")
            ),
        ));
    }
    if let Some(fields) = &live.screen_control.region {
        return region(card, fields, reviewed, style, accessibility, cx);
    }
    if action == ReviewAction::Automatic {
        return card
            .child(style.choice_label(accessibility, style.t(
                    "The model above may receive a fresh frame of this source for questions about the screen, including automatic answers if enabled.",
                    "Эта модель может получать новый кадр источника для вопросов об экране, в том числе для автоматических ответов, если они включены.",
            )))
            .child(style.choice_control(
                cx, accessibility, "screen-auto-enable",
                style.t("Enable automatic screen context", "Включить автоматический контекст экрана"),
                true, Choice::Screen(Action::Approve(reviewed, action)),
            ))
            .child(style.choice_control(
                cx, accessibility, "screen-auto-cancel",
                style.t("Back to preview", "Назад к предпросмотру"),
                false, Choice::Screen(Action::Back(reviewed)),
            ));
    }

    let label = if matches!(action, ReviewAction::Retry(_)) {
        style.t(
            "Send new frame and retry",
            "Отправить новый кадр и повторить",
        )
    } else {
        style.t("Send once with question", "Отправить один кадр с вопросом")
    };
    card.child(style.choice_control(
        cx,
        accessibility,
        "screen-region-edit",
        style.t("Choose region", "Выбрать область"),
        false,
        Choice::Screen(Action::Edit(reviewed)),
    ))
    .child(style.choice_control(
        cx,
        accessibility,
        "screen-send-once",
        label,
        true,
        Choice::Screen(Action::Approve(reviewed, action)),
    ))
    .when(
        action == ReviewAction::Question && live.meeting.supports_automatic_screen(),
        |card| {
            card.child(style.choice_control(
                cx,
                accessibility,
                "screen-auto-review",
                style.t("Automatic screen context", "Автоматический контекст экрана"),
                false,
                Choice::Screen(Action::Automatic(reviewed)),
            ))
        },
    )
}

fn region(
    card: Div,
    region: &RegionFields,
    reviewed: VisualSnapshotId,
    style: Style,
    accessibility: Option<&Frame>,
    cx: &Context<SetupWindow>,
) -> Div {
    let labels = [
        style.t("Left (px)", "Слева (пиксели)"),
        style.t("Top (px)", "Сверху (пиксели)"),
        style.t("Width (px)", "Ширина (пиксели)"),
        style.t("Height (px)", "Высота (пиксели)"),
    ];
    card.children(
        labels
            .into_iter()
            .zip(region.fields.iter())
            .map(|(label, field)| {
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(style.choice_label(accessibility, label))
                    .child(field.clone())
            }),
    )
    .child(style.choice_control(
        cx,
        accessibility,
        "screen-region-preview",
        style.t("Preview region", "Предпросмотр области"),
        true,
        Choice::Screen(Action::Region(reviewed)),
    ))
    .child(style.choice_control(
        cx,
        accessibility,
        "screen-region-cancel",
        style.t("Back to preview", "Назад к предпросмотру"),
        false,
        Choice::Screen(Action::Back(reviewed)),
    ))
}
