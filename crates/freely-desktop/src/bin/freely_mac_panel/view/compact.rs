//! The compact meeting strip keeps audio status and recovery controls visible.
use super::audio::{audio_activity, audio_recovery, meeting_status, meeting_timer};
use super::{panel_surface, PanelView};
use crate::appearance::colors;
use crate::native::meeting_accessibility::{
    Frame as AccessibilityFrame, MeetingPanelControl, Target,
};
use crate::native::COMPACT_DRAG_HEIGHT;
use crate::view::text;
use freely_mac_host::protocol::MeetingAudioAction;
use gpui::{div, prelude::*, px, rgb, Context, Div, Pixels};

impl PanelView {
    pub(super) fn render_compact_meeting(&self, width: Pixels, cx: &Context<Self>) -> Div {
        let roomy = width >= px(620.0 * f32::from(self.text_size.saved) / 100.0);
        let language = self.settings_language();
        let tr = |english, russian| text(language, english, russian);
        let accessibility = self.accessibility.clone().map(AccessibilityFrame::new);
        let status = if audio_recovery(&self.session, language).is_some() {
            tr("Expand to retry audio", "Разверните для настройки звука").into()
        } else if self.waiting_for_call() {
            tr(
                "No call audio · Expand for help",
                "Нет звука встречи · Разверните",
            )
            .into()
        } else {
            meeting_status(&self.session, language)
        };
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
        let frame = accessibility.as_ref();
        let header = div()
            .flex()
            .items_center()
            .flex_wrap()
            .flex_none()
            .gap(px(6.0))
            .when(roomy, |row| {
                row.child(
                    div()
                        .text_lg()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child("Freely"),
                )
            })
            .child(
                div()
                    .relative()
                    .text_sm()
                    .when_some(frame, |row, frame| {
                        row.child(frame.marker(
                            Target::MeetingTimer,
                            tr("Elapsed time", "Время встречи").into(),
                            Some(timer.clone()),
                        ))
                    })
                    .child(timer),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .relative()
                    .text_sm()
                    .when_some(frame, |row, frame| {
                        row.child(frame.marker(
                            Target::Status,
                            tr("Meeting status", "Статус встречи").into(),
                            Some(status.clone()),
                        ))
                    })
                    .child(status),
            )
            .child(self.privacy_button(frame, cx))
            .when(roomy && self.can_collapse_meeting(), |row| {
                row.child(self.actions_button(frame, cx))
            })
            .child(self.meeting_panel_control(
                "compact-expand",
                tr("Expand", "Развернуть"),
                MeetingPanelControl::Expand,
                frame,
                cx,
            ))
            .child(self.meeting_panel_control(
                "compact-hide",
                tr("Hide", "Скрыть"),
                MeetingPanelControl::Hide,
                frame,
                cx,
            ));
        let actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .flex_none()
            .gap(px(6.0))
            .children(self.pause_control(language, frame, cx))
            .when(self.can_quick_actions(), |row| {
                let (en, ru) = freely_desktop::quick_actions::HINT.label;
                row.child(self.meeting_panel_control(
                    "compact-hint",
                    tr(en, ru),
                    MeetingPanelControl::Hint,
                    frame,
                    cx,
                ))
            })
            .when_some(
                self.meeting_audio_control(MeetingAudioAction::RevokeCloudSpeech),
                |row, control| {
                    row.child(self.meeting_panel_control(
                        "compact-stop-cloud-audio",
                        tr("Stop sending audio", "Остановить передачу аудио"),
                        MeetingPanelControl::Audio(control),
                        frame,
                        cx,
                    ))
                },
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .pl_2()
                    .relative()
                    .text_sm()
                    .text_color(rgb(colors().muted))
                    .when_some(frame, |row, frame| {
                        row.child(frame.marker(
                            Target::MeetingSources,
                            tr("Audio sources", "Источники звука").into(),
                            Some(sources),
                        ))
                    })
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_x_2()
                            .child(microphone)
                            .child(system),
                    )
                    .when(self.screen_picker.has_automatic(), |row| {
                        row.child(tr("Screen context active", "Контекст экрана включён"))
                    }),
            )
            .child(self.end_button(language, frame, cx).ml_2());
        panel_surface()
            .gap(px(6.0))
            .child(self.drag_grip(COMPACT_DRAG_HEIGHT))
            .child(
                div()
                    .id("compact-meeting-content")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .gap(px(5.0))
                    .child(header)
                    .child(actions),
            )
    }
}
