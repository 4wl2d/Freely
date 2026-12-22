//! Text of the meeting that can be selected and copied. A selection counts
//! bytes of the whole answer or transcript, and each piece of it that is
//! drawn knows where in the whole it begins.
use super::reading::Transcript;
use super::Page;
use crate::windows_app::meeting_layout::{Selection, Tab};
use crate::windows_app::{LiveMeeting, SetupWindow};
use freely_app::TranscriptSlice;
use freely_core::{AudioSource, SegmentId};
use freely_desktop::prose::{self, layers};
use gpui::{
    combine_highlights, div, prelude::*, rgb, Context, Div, HighlightStyle, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, Window,
};
use std::borrow::Cow;
use std::ops::Range;

impl LiveMeeting {
    /// The whole text of the open view. The speakers have names in it.
    pub(in crate::windows_app) fn reading_text(&self, russian: bool) -> Cow<'_, str> {
        match self.tab() {
            Tab::Answer => Cow::Borrowed(
                self.answer
                    .presentation
                    .displayed()
                    .map_or("", |answer| &answer.text),
            ),
            Tab::Transcript => Cow::Owned(self.transcript_text(&self.transcript, russian)),
        }
    }

    /// Everything that was heard, for selecting in it: the text, the byte to
    /// open it at and the names of the speakers. `seen` is among the words
    /// that were in view, and without it the newest ones are.
    pub(in crate::windows_app) fn words_to_select(
        &self,
        seen: Option<SegmentId>,
        russian: bool,
    ) -> (String, usize, Vec<(Range<usize>, AudioSource)>) {
        let transcript = Transcript::whole(&self.transcript, russian);
        let at = transcript.turn_end(seen);
        let names = transcript.names();
        (transcript.text, at, names)
    }

    /// What a selection in the transcript counts in, as it is on screen. Of a
    /// newer `slice` it is what the screen will show.
    pub(in crate::windows_app) fn transcript_text(
        &self,
        slice: &TranscriptSlice,
        russian: bool,
    ) -> String {
        Transcript::new(slice, self.reads_from(), russian).text
    }
}

impl Page<'_> {
    /// A piece of the answer or the transcript that starts at the byte `base`
    /// of the whole. `live` marks the bytes of the piece that the recogniser
    /// may still change, and `looks` says how its strong words look.
    pub(in crate::windows_app::view) fn selectable(
        self,
        text: String,
        base: usize,
        live: Option<Range<usize>>,
        looks: Vec<(Range<usize>, HighlightStyle)>,
    ) -> Div {
        let palette = self.style.theme.palette;
        let selected = self
            .live
            .view
            .selection
            .as_ref()
            .and_then(|selection| selection.fragment(base, &text));
        let contrast = self.style.theme.system_colors;
        let styles = layers(selected, live).into_iter().map(|layer| {
            // The selection role keeps every ink readable, so the text
            // colour stays. The colours of a contrast theme come in pairs.
            let ink = if layer.selected && contrast {
                Some(palette.on_accent)
            } else {
                layer.live.then_some(palette.accent)
            };
            let style = HighlightStyle {
                color: ink.map(|ink| rgb(ink).into()),
                background_color: layer.selected.then(|| rgb(palette.selection).into()),
                ..Default::default()
            };
            (layer.range, style)
        });
        let styled = prose::styled(text, combine_highlights(looks, styles));
        let down = styled.layout().clone();
        let drag = down.clone();
        div()
            .on_children_prepainted(self.live.view.lines.text(styled.layout()))
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                self.cx
                    .listener(move |view, event: &MouseDownEvent, window, cx| {
                        let at = base
                            + down
                                .index_for_position(event.position)
                                .unwrap_or_else(|index| index);
                        view.begin_selection(at, window, cx);
                    }),
            )
            .on_mouse_move(
                self.cx
                    .listener(move |view, event: &MouseMoveEvent, _, cx| {
                        if !event.dragging() {
                            return;
                        }
                        let at = base
                            + drag
                                .index_for_position(event.position)
                                .unwrap_or_else(|index| index);
                        if view
                            .selection_mut()
                            .is_some_and(|selection| selection.drag(at))
                        {
                            cx.notify();
                        }
                    }),
            )
            .child(styled)
    }

    /// The page of text takes the keyboard for Ctrl+A and Ctrl+C, and ends a
    /// selection wherever the pointer lets go.
    pub(super) fn read_with_keys(self, page: Div) -> Div {
        let done = |view: &mut SetupWindow, cx: &mut Context<SetupWindow>| {
            view.finish_selection(cx);
        };
        page.track_focus(&self.live.view.reading_focus(self.cx))
            .on_key_down(self.cx.listener(|view, event: &KeyDownEvent, _, cx| {
                let keys = event.keystroke.modifiers;
                if !keys.control || keys.alt || keys.shift || keys.platform {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "a" => view.select_all_reading(cx),
                    "c" => view.copy_selection(None, cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .on_mouse_up(
                MouseButton::Left,
                self.cx.listener(move |view, _, _, cx| done(view, cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                self.cx.listener(move |view, _, _, cx| done(view, cx)),
            )
    }
}

impl SetupWindow {
    fn selection_mut(&mut self) -> Option<&mut Selection> {
        self.desktop
            .as_mut()?
            .meeting
            .as_mut()?
            .view
            .selection
            .as_mut()
    }

    fn begin_selection(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.actions.is_some() || !self.settings_accepts_control(window) {
            return;
        }
        let Some(live) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
        else {
            return;
        };
        live.view.selection = Some(Selection::at(at));
        window.focus(&live.view.reading_focus(cx));
        cx.notify();
    }

    fn finish_selection(&mut self, cx: &mut Context<Self>) {
        let Some(selected) = self.selection_mut().and_then(Selection::finish) else {
            return;
        };
        if !selected {
            if let Some(live) = self
                .desktop
                .as_mut()
                .and_then(|desktop| desktop.meeting.as_mut())
            {
                live.view.selection = None;
            }
        }
        cx.notify();
    }
}
