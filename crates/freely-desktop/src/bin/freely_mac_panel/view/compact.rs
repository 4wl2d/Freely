//! The compact meeting strip keeps audio status and recovery controls visible.
use super::audio::{audio_activity, meeting_status, meeting_timer};
use super::{panel_surface, PanelView};
use crate::appearance::colors;
use crate::native::meeting_accessibility::{
    Frame as AccessibilityFrame, MeetingPanelControl, Target,
};
use crate::native::COMPACT_DRAG_HEIGHT;
use crate::view::text;
use freely_mac_host::protocol::MeetingAudioAction;
use gpui::{div, prelude::*, px, rgb, Context, Div};

impl PanelView {
    pub(super) fn render_compact_meeting(&self, cx: &Context<Self>) -> Div {
        let language = self.settings_language();
        let tr = |english, russian| text(language, english, russian);
        let accessibility = self.accessibility.clone().map(AccessibilityFrame::new);
        let status = meeting_status(&self.session, language);
        let timer = meeting_timer(self.session.elapsed_seconds);
        let microphone = format!(
            "{} · {}",
            tr("Microphone", "Микрофон"),
            audio_activity(self.session.microphone_activity, language)
        );
        let system = format!(
            "{} · {}",
            tr("Meeting audio", "Звук встречи"),
            audio_activity(self.session.system_audio_activity, language)
        );
        let sources = format!("{microphone}. {system}");
        let strip = div()
            .id("compact-meeting-content")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(div().text_lg().child("Freely"))
                    .child(
                        div()
                            .relative()
                            .when_some(accessibility.as_ref(), |row, frame| {
                                row.child(frame.marker(
                                    Target::Status,
                                    tr("Meeting status", "Статус встречи").into(),
                                    Some(status.clone()),
                                ))
                            })
                            .child(status),
                    )
                    .child(
                        div()
                            .relative()
                            .when_some(accessibility.as_ref(), |row, frame| {
                                row.child(frame.marker(
                                    Target::MeetingTimer,
                                    tr("Elapsed time", "Время встречи").into(),
                                    Some(timer.clone()),
                                ))
                            })
                            .child(timer),
                    )
                    .when(self.can_quick_actions(), |row| {
                        row.child(self.meeting_panel_control(
                            "compact-hint",
                            {
                                let (en, ru) = freely_desktop::quick_actions::HINT.label;
                                tr(en, ru)
                            },
                            MeetingPanelControl::Hint,
                            accessibility.as_ref(),
                            cx,
                        ))
                    })
                    .child(self.meeting_panel_control(
                        "compact-expand",
                        tr("Expand", "Развернуть"),
                        MeetingPanelControl::Expand,
                        accessibility.as_ref(),
                        cx,
                    ))
                    .child(self.meeting_panel_control(
                        "compact-end",
                        tr("End meeting", "Завершить"),
                        MeetingPanelControl::End,
                        accessibility.as_ref(),
                        cx,
                    ))
                    .child(self.meeting_panel_control(
                        "compact-hide",
                        tr("Hide", "Скрыть"),
                        MeetingPanelControl::Hide,
                        accessibility.as_ref(),
                        cx,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_3()
                            .text_sm()
                            .text_color(rgb(colors().muted))
                            .relative()
                            .when_some(accessibility.as_ref(), |row, frame| {
                                row.child(frame.marker(
                                    Target::MeetingSources,
                                    tr("Audio sources", "Источники звука").into(),
                                    Some(sources),
                                ))
                            })
                            .child(microphone)
                            .child(system)
                            .when(self.screen_picker.has_automatic(), |row| {
                                row.child(tr("Screen context active", "Контекст экрана включён"))
                            }),
                    )
                    .when_some(
                        self.meeting_audio_control(MeetingAudioAction::RevokeCloudSpeech),
                        |row, control| {
                            row.child(self.meeting_panel_control(
                                "compact-stop-cloud-audio",
                                tr("Stop sending audio", "Остановить передачу аудио"),
                                MeetingPanelControl::Audio(control),
                                accessibility.as_ref(),
                                cx,
                            ))
                        },
                    ),
            );
        panel_surface()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .h(px(COMPACT_DRAG_HEIGHT))
                    .items_center()
                    .justify_center()
                    .when(!self.position_locked, |strip| {
                        strip.child(
                            div()
                                .w(px(30.0))
                                .h(px(3.0))
                                .rounded_full()
                                .bg(rgb(colors().muted)),
                        )
                    }),
            )
            .child(strip)
    }
}
