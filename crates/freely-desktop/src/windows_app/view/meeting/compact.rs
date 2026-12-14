//! Compact meeting bar. Retain the phase, source activity and ability to End
//! while keeping the transcript and composer in the expanded layout.
use super::{elapsed_label, Style};
use crate::windows_app::accessibility::{
    Frame as AccessibilityFrame, Target as AccessibilityTarget,
};
use crate::windows_app::hotkey::HintShortcutIssue;
use crate::windows_app::view::appearance::hint_label;
use crate::windows_app::{CloudAudio, LiveMeeting, SetupWindow};
use freely_core::AudioSource;
use gpui::{div, prelude::*, Context, Div, FontWeight};

pub(in crate::windows_app::view) fn render_compact_meeting(
    live: &LiveMeeting,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(header(live, accessibility, style))
        .when(live.screen_control.automatic(), |bar| {
            bar.child(style.muted(style.t("Screen context · Automatic", "Контекст экрана · Авто")))
        })
        .child(source_levels(live, accessibility, style))
        .child(controls(live, accessibility, style, cx))
}

fn header(live: &LiveMeeting, accessibility: Option<&AccessibilityFrame>, style: Style) -> Div {
    let status = &live.status;
    let phase = match live.cloud_audio {
        CloudAudio::Local => style.meeting_phase(status).to_owned(),
        CloudAudio::Revoking => style
            .t("Stopping cloud audio…", "Останавливаем отправку звука…")
            .to_owned(),
        CloudAudio::Revoked => format!(
            "{} · {}",
            style.t("Cloud audio stopped", "Отправка звука остановлена"),
            style.meeting_phase(status)
        ),
        CloudAudio::Sharing => format!(
            "{} · {}",
            style.t("Cloud transcription", "Облачная расшифровка"),
            style.meeting_phase(status)
        ),
    };
    let elapsed = elapsed_label(status);
    div()
        .flex()
        .items_center()
        .justify_between()
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .relative()
                .when_some(accessibility, |status, frame| {
                    status.child(frame.marker(
                        AccessibilityTarget::Status,
                        style.t("Meeting status", "Статус встречи").into(),
                        Some(phase.clone()),
                    ))
                })
                .child(phase),
        )
        .child(
            div()
                .flex_none()
                .child(elapsed.clone())
                .when_some(accessibility, |timer, frame| {
                    timer.relative().child(frame.marker(
                        AccessibilityTarget::CompactElapsedTime,
                        style.t("Elapsed time", "Время встречи").into(),
                        Some(elapsed),
                    ))
                }),
        )
}

fn source_levels(
    live: &LiveMeeting,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
) -> Div {
    let status = &live.status;
    let (mic_status, _) = style.source_activity(status, AudioSource::LocalUser);
    let (computer_status, _) = style.source_activity(status, AudioSource::SystemAudio);
    let microphone = format!(
        "{} · {mic_status}",
        style.source_name(AudioSource::LocalUser)
    );
    let computer_label = live
        .system_audio_name
        .as_deref()
        .unwrap_or_else(|| style.t("PC audio", "Звук ПК"));
    div()
        .flex()
        .flex_wrap()
        .gap_3()
        .child(style.muted(microphone.clone()).flex_none().when_some(
            accessibility,
            |source, frame| {
                source.relative().child(frame.marker(
                    AccessibilityTarget::CompactMicrophone,
                    microphone,
                    None,
                ))
            },
        ))
        .child(
            div()
                .flex()
                .min_w_0()
                .gap_1()
                .child(style.muted(computer_label.to_owned()).min_w_0().truncate())
                .child(style.muted(format!("· {computer_status}")).flex_none())
                .when_some(accessibility, |source, frame| {
                    source.relative().child(frame.marker(
                        AccessibilityTarget::CompactComputerAudio,
                        style.source_name(AudioSource::SystemAudio).into(),
                        Some(format!("{computer_label} · {computer_status}")),
                    ))
                }),
        )
}

fn controls(
    live: &LiveMeeting,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    div()
        .flex()
        .flex_wrap()
        .gap_2()
        .text_sm()
        .when(live.can_request_answer(), |actions| {
            let label = hint_label(live, style);
            actions.child(
                style
                    .window_control(
                        cx,
                        "compact-hint",
                        label.clone(),
                        true,
                        SetupWindow::show_hint,
                    )
                    .relative()
                    .when_some(accessibility, |button, frame| {
                        button.child(frame.marker(AccessibilityTarget::Hint, label, None))
                    }),
            )
        })
        .when_some(live.hotkey_issue, |actions, issue| {
            actions.child(style.setup_control(
                cx,
                accessibility,
                AccessibilityTarget::OpenShortcuts,
                "compact-hint-conflict",
                if issue == HintShortcutIssue::InUse {
                    style.t("Shortcut in use", "Клавиши заняты")
                } else {
                    style.t("Shortcut unavailable", "Клавиши недоступны")
                },
                false,
            ))
        })
        .child(style.meeting_panel_button(
            cx,
            accessibility,
            AccessibilityTarget::ExpandMeeting,
            "expand-meeting",
            style.t("Expand", "Развернуть"),
            false,
        ))
        .when(live.can_revoke_cloud_speech(), |actions| {
            actions.child(style.meeting_panel_button(
                cx,
                accessibility,
                AccessibilityTarget::RevokeCloudSpeech,
                "compact-revoke-cloud-speech",
                style.t("Stop cloud audio", "Отключить облако"),
                false,
            ))
        })
        .child(style.meeting_panel_button(
            cx,
            accessibility,
            AccessibilityTarget::OfferEndMeeting,
            "compact-end",
            style.t("End", "Завершить"),
            false,
        ))
}
