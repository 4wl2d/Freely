use super::{reading::transcript_text, PanelView};
use crate::{appearance::colors, Message};
use freely_desktop::scene_trace::{self, TextScene};
use freely_mac_host::protocol::{Route, SessionSnapshot};
use gpui::Context;
use gpui::{
    div, prelude::*, rgb, ClipboardItem, Div, HighlightStyle, MouseButton, MouseDownEvent,
    MouseMoveEvent, StyledText,
};
use std::borrow::Cow;
use std::ops::Range;
use uuid::Uuid;

// Only offsets live on the panel. A selection must never retain private text
// across a replaced answer, an evicted transcript row or the end of a meeting.
pub(super) struct Selection {
    id: Uuid,
    anchor: usize,
    head: usize,
    dragging: bool,
}

impl Selection {
    fn range(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    fn fragment(&self, base: usize, text: &str) -> Option<Range<usize>> {
        let range = self.range();
        let local =
            range.start.saturating_sub(base)..range.end.saturating_sub(base).min(text.len());
        text.get(local.clone())
            .filter(|s| !s.is_empty())
            .map(|_| local)
    }
}

impl PanelView {
    fn reading_text<'a>(&self, session: &'a SessionSnapshot) -> Cow<'a, str> {
        match self.route {
            Route::Answer => Cow::Borrowed(&session.answer),
            Route::Transcript => Cow::Owned(transcript_text(
                &session.transcript,
                self.settings_language(),
            )),
        }
    }

    fn reading_visible(&self) -> bool {
        self.session_running
            && !self.compact_meeting
            && self.settings.is_none()
            && self.actions.is_none()
            && !self.screen_picker.is_open()
            && !self.presentation_picker.is_open()
            && self.end_confirmation.is_none()
    }

    pub(super) fn reconcile_selection(&mut self, running: bool, next: &SessionSnapshot) {
        let Some(selection) = self.selection.as_ref() else {
            return;
        };
        let changed = match self.route {
            Route::Answer => self.session.answer != next.answer,
            Route::Transcript => self.session.transcript != next.transcript,
        };
        let same_answer = !matches!(self.route, Route::Answer)
            || self.session.answer_controls.displayed == next.answer_controls.displayed;
        if !running
            || self.session.diagnostics_session_id != next.diagnostics_session_id
            || !same_answer
            || (changed
                && self
                    .reading_text(&self.session)
                    .get(..selection.range().end)
                    != self.reading_text(next).get(..selection.range().end))
        {
            self.selection = None;
        }
    }

    pub(super) fn copy_selection_id(&self) -> Option<Uuid> {
        let selection = self.selection.as_ref()?;
        (self.reading_visible() && !selection.dragging && !selection.range().is_empty())
            .then_some(selection.id)
    }

    pub(crate) fn select_all_reading(&mut self) {
        if self.reading_visible() {
            let length = self.reading_text(&self.session).len();
            self.selection = (length > 0).then(|| Selection {
                id: Uuid::new_v4(),
                anchor: 0,
                head: length,
                dragging: false,
            });
        }
    }

    pub(crate) fn copy_selection(&self, expected: Option<Uuid>, cx: &mut Context<Self>) {
        let Some(id) = self.copy_selection_id() else {
            return;
        };
        if expected.is_some_and(|expected| expected != id) {
            return;
        }
        if let Some(text) = self.selection.as_ref().and_then(|selection| {
            self.reading_text(&self.session)
                .get(selection.range())
                .map(str::to_owned)
        }) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    pub(super) fn selectable_text(
        &self,
        text: String,
        base: usize,
        scene: Option<TextScene>,
        cx: &Context<Self>,
    ) -> Div {
        if !self.reading_visible() {
            return div().child(scene_trace::observe(text, scene));
        }
        let highlight = self
            .selection
            .as_ref()
            .and_then(|selection| selection.fragment(base, &text));
        let mut styled = StyledText::new(text);
        if let Some(range) = highlight {
            let palette = colors();
            styled = styled.with_highlights([(
                range,
                HighlightStyle {
                    color: Some(rgb(palette.panel).into()),
                    background_color: Some(rgb(palette.focus).into()),
                    ..Default::default()
                },
            )]);
        }
        let down = styled.layout().clone();
        let drag = down.clone();
        div()
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                    let at = base
                        + down
                            .index_for_position(event.position)
                            .unwrap_or_else(|i| i);
                    view.selection = Some(Selection {
                        id: Uuid::new_v4(),
                        anchor: at,
                        head: at,
                        dragging: true,
                    });
                    let _ = view.send.send(Message::FocusReading);
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(move |view, event: &MouseMoveEvent, _, cx| {
                if let Some(selection) = view
                    .selection
                    .as_mut()
                    .filter(|s| s.dragging && event.dragging())
                {
                    let head = base
                        + drag
                            .index_for_position(event.position)
                            .unwrap_or_else(|i| i);
                    if selection.head != head {
                        selection.head = head;
                        cx.notify();
                    }
                }
            }))
            .child(scene_trace::observe(styled, scene))
    }

    pub(super) fn finish_selection(&mut self, cx: &mut Context<Self>) {
        if let Some(selection) = self.selection.as_mut().filter(|s| s.dragging) {
            selection.dragging = false;
            if selection.range().is_empty() {
                self.selection = None;
            }
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reversed_drag_across_multibyte_fragments_uses_utf8_boundaries() {
        let selection = Selection {
            id: Uuid::new_v4(),
            anchor: 11,
            head: 2,
            dragging: false,
        };
        assert_eq!(selection.fragment(0, "абв"), Some(2..6));
        assert_eq!(selection.fragment(7, "где"), Some(0..4));
        assert_eq!(selection.fragment(19, "next"), None);
        assert_eq!(selection.fragment(8, "где"), None);
    }

    #[test]
    fn transcript_selection_stops_following_and_is_retired_on_jump_or_route_change() {
        let mut session = SessionSnapshot {
            diagnostics_session_id: Some(Uuid::new_v4().to_string()),
            transcript: vec![freely_mac_host::protocol::TranscriptLine {
                source: "Microphone".into(),
                text: "a".into(),
                timing: None,
                scene: None,
            }],
            ..Default::default()
        };
        let mut panel = super::super::tests::active_panel(session.clone());
        panel.select_route(Route::Transcript);
        panel.select_all_reading();
        let id = panel.copy_selection_id().unwrap();
        session.transcript[0].text.push('b');
        panel.update_session(true, session);
        assert_eq!(panel.copy_selection_id(), Some(id));
        assert!(panel.jump_to_latest());
        assert!(panel.selection.is_none());
        panel.select_all_reading();
        panel.select_route(Route::Answer);
        assert!(panel.selection.is_none());
        assert!(!panel.jump_to_latest());
    }

    #[test]
    fn streaming_appends_keep_selection_but_replacement_or_end_clears_it() {
        let mut session = SessionSnapshot {
            diagnostics_session_id: Some(Uuid::new_v4().to_string()),
            answer: "Ready".into(),
            ..Default::default()
        };
        let mut panel = super::super::tests::active_panel(session.clone());
        panel.select_all_reading();
        let id = panel.copy_selection_id().unwrap();
        session.answer.push_str(" to begin");
        panel.update_session(true, session.clone());
        assert_eq!(panel.copy_selection_id(), Some(id));
        assert_eq!(panel.selection.as_ref().unwrap().range(), 0..5);
        session.answer = "Replacement".into();
        panel.update_session(true, session.clone());
        assert!(panel.selection.is_none());
        panel.select_all_reading();
        panel.update_session(false, session);
        assert!(panel.selection.is_none());
    }
}
