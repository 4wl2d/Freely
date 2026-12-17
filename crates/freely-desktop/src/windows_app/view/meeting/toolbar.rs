//! The same privacy, session and answer commands stay in reach in both
//! layouts. Compact mode expands before opening the full Actions menu.
use super::{elapsed_label, Style};
use crate::windows_app::accessibility::{Frame, Target};
use crate::windows_app::view::appearance::hint_label;
use crate::windows_app::{CloudAudio, LiveMeeting, SetupWindow};
use freely_core::SessionPhase;
use gpui::{div, prelude::*, rgb, Context, Div, FontWeight};

pub(in crate::windows_app::view) fn toolbar(
    live: &LiveMeeting,
    view: &SetupWindow,
    frame: Option<&Frame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let compact = live.is_compact();
    let privacy = view.privacy_status();
    let header = div()
        .flex()
        .flex_wrap()
        .gap_1()
        .items_center()
        .child(status(live, frame, style))
        .child(style.privacy_toggle(privacy, frame, cx))
        .when(compact && privacy.enabled && !privacy.failed, |row| {
            row.children(style.privacy_notice(privacy, true, frame, cx))
        })
        .when(view.primary_privacy_control_visible(), |row| {
            row.child(style.setup_control(
                cx,
                frame,
                Target::PrepareDisplayPrivacy,
                "display-privacy-confirm",
                style.t("Hide…", "Скрыть…"),
                false,
            ))
        })
        .when(view.can_open_meeting_actions(), |row| {
            let (target, label, accessible_label) = if live.preferences_open {
                (
                    Target::CloseMeetingPreferences,
                    style.t("Done", "Готово"),
                    style.t("Close meeting preferences", "Закрыть параметры встречи"),
                )
            } else {
                (
                    Target::OpenMeetingPreferences,
                    style.t("Preferences", "Параметры"),
                    style.t("Meeting preferences", "Параметры встречи"),
                )
            };
            row.child(
                style
                    .meeting_panel_button(
                        cx,
                        None,
                        target,
                        "meeting-preferences",
                        label,
                        live.preferences_open,
                    )
                    .when_some(frame, |button, frame| {
                        button
                            .relative()
                            .child(frame.marker(target, accessible_label.into(), None))
                    }),
            )
        });
    let controls = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_1()
        .when_some(
            live.status.session_id.zip(live.pause_control_phase()),
            |row, (session, phase)| {
                let (target, label) = if phase == SessionPhase::Paused {
                    (Target::ResumeMeeting, style.t("Resume", "Продолжить"))
                } else {
                    (Target::PauseMeeting, style.t("Pause", "Пауза"))
                };
                let revision = live.status.interruption_revision;
                row.child(
                    style
                        .window_control(cx, "pause", label, false, move |view, window, _| {
                            view.invoke_meeting_audio(session, phase, revision, window);
                        })
                        .when_some(frame, |button, frame| {
                            button
                                .relative()
                                .child(frame.marker(target, label.into(), None))
                        }),
                )
            },
        )
        .when(compact && live.can_revoke_cloud_speech(), |row| {
            row.child(style.meeting_panel_button(
                cx,
                frame,
                Target::RevokeCloudSpeech,
                "compact-revoke-cloud-speech",
                style.t("Stop cloud audio", "Отключить облако"),
                false,
            ))
        })
        .when(live.can_request_answer(), |row| {
            let full_label = hint_label(live, style);
            let label = if compact {
                let (en, ru) = freely_desktop::quick_actions::HINT.label;
                style.t(en, ru).to_owned()
            } else {
                full_label.clone()
            };
            row.child(
                style
                    .window_control(cx, "meeting-hint", label, true, SetupWindow::show_hint)
                    .font_weight(FontWeight::SEMIBOLD)
                    .when_some(frame, |button, frame| {
                        button
                            .relative()
                            .child(frame.marker(Target::Hint, full_label, None))
                    }),
            )
            .when(!compact && live.question.is_some(), |row| {
                row.child(style.meeting_panel_button(
                    cx,
                    frame,
                    Target::FocusQuestion,
                    "focus-question",
                    style.t("Ask", "Спросить"),
                    false,
                ))
            })
        })
        .when(!live.saving, |row| {
            let (target, id, label) = if compact {
                (
                    Target::ExpandMeeting,
                    "expand-meeting",
                    style.t("Expand", "Развернуть"),
                )
            } else {
                (
                    Target::CollapseMeeting,
                    "collapse-meeting",
                    style.t("Collapse", "Свернуть"),
                )
            };
            row.child(style.meeting_panel_button(cx, frame, target, id, label, false))
        })
        .when(view.can_show_meeting_actions(), |row| {
            row.child(style.actions_button(cx, frame, compact))
        })
        .child(div().flex_1())
        .child(
            div()
                .pl_2()
                .border_l_1()
                .border_color(rgb(style.outline))
                .child(style.destructive(style.meeting_panel_button(
                    cx,
                    frame,
                    Target::OfferEndMeeting,
                    "end",
                    style.t("End…", "Завершить…"),
                    false,
                ))),
        );
    div()
        .flex()
        .flex_col()
        .text_sm()
        .gap_1()
        .child(header)
        .child(controls)
        .when(!compact || privacy.failed, |bar| {
            bar.children(style.privacy_notice(privacy, false, frame, cx))
        })
}

fn status(live: &LiveMeeting, frame: Option<&Frame>, style: Style) -> Div {
    let phase = style.meeting_phase(&live.status);
    let label = match live.cloud_audio {
        CloudAudio::Local => phase.to_owned(),
        CloudAudio::Revoking => style
            .t("Stopping cloud audio…", "Останавливаем отправку звука…")
            .to_owned(),
        CloudAudio::Revoked => format!(
            "{} · {phase}",
            style.t("Cloud audio stopped", "Отправка звука остановлена"),
        ),
        CloudAudio::Sharing => format!(
            "{} · {phase}",
            style.t("Cloud transcription", "Облачная расшифровка"),
        ),
    };
    let elapsed = elapsed_label(&live.status);
    div()
        .flex()
        .items_center()
        .gap_2()
        .flex_1()
        .min_w_24()
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .when_some(frame, |status, frame| {
                    status.relative().child(frame.marker(
                        Target::Status,
                        style.t("Meeting status", "Статус встречи").into(),
                        Some(label.clone()),
                    ))
                })
                .child(label),
        )
        .child(
            div()
                .flex_none()
                .child(elapsed.clone())
                .when_some(frame, |timer, frame| {
                    timer.relative().child(frame.marker(
                        Target::CompactElapsedTime,
                        style.t("Elapsed time", "Время встречи").into(),
                        Some(elapsed),
                    ))
                }),
        )
}
