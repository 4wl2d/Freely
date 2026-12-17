//! The compact panel presents source levels under the shared meeting bar.
use super::Style;
use crate::windows_app::accessibility::{
    Frame as AccessibilityFrame, Target as AccessibilityTarget,
};
use crate::windows_app::hotkey::HintShortcutIssue;
use crate::windows_app::{LiveMeeting, SetupWindow};
use freely_core::AudioSource;
use gpui::{div, prelude::*, Context, Div};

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
        .when(live.screen_control.automatic(), |bar| {
            bar.child(style.choice_label(
                accessibility,
                style.t("Screen context · Automatic", "Контекст экрана · Авто"),
            ))
        })
        .when(live.presentation.status(cx).is_some(), |bar| {
            bar.child(
                style.choice_label(accessibility, style.t("Presentation active", "Идёт показ")),
            )
        })
        .child(source_levels(live, accessibility, style))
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
