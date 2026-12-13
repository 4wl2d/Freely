use super::contrast::Palette;
use super::meeting_context::MAX_CONTEXT_FIELD_BYTES;
use freely_llm::AWS_TRANSCRIBE_CREDENTIAL_MAX_BYTES;
use freely_storage::MeetingContextPreset;
use std::ops::Range;
use std::rc::Rc;
use zeroize::{Zeroize, Zeroizing};

mod tsf;

use gpui::{
    div, fill, point, prelude::*, px, relative, rgb, rgba, App, Bounds, ClipboardItem, ContentMask,
    Context, CursorStyle, ElementId, ElementInputHandler, Entity, EntityInputHandler, EventEmitter,
    FocusHandle, GlobalElementId, Hsla, InspectorElementId, KeyDownEvent, LayoutId, MouseButton,
    Pixels, Point, Rgba, ScrollWheelEvent, Style, Subscription, TextAlign, TextRun, UTF16Selection,
    UnderlineStyle, Window, WindowAppearance, WrappedLine,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum FieldKind {
    Endpoint,
    SpeechEndpoint,
    Question,
    Instructions,
    Profile,
    MeetingNotes,
    PinnedFacts,
    Secret,
    AwsIamCredentials,
    Answer,
}

// Windows Credential Manager accepts at most CRED_MAX_CREDENTIAL_BLOB_SIZE bytes.
const MAX_SECRET_BYTES: usize = 5 * 512;
pub(super) const MAX_QUESTION_BYTES: usize = 8 * 1024;

impl FieldKind {
    fn fits(self, text: &str, retained: usize) -> bool {
        let limit: usize = match self {
            Self::Endpoint => 1024,
            Self::SpeechEndpoint => 2048,
            Self::Question => MAX_QUESTION_BYTES,
            Self::Instructions => MeetingContextPreset::MAX_INSTRUCTIONS_BYTES,
            Self::Profile => freely_storage::MAXIMUM_IMPORT_BYTES,
            Self::MeetingNotes | Self::PinnedFacts => MAX_CONTEXT_FIELD_BYTES,
            Self::Secret => MAX_SECRET_BYTES,
            Self::AwsIamCredentials => AWS_TRANSCRIBE_CREDENTIAL_MAX_BYTES,
            Self::Answer => return false,
        };
        if text.len() > limit.saturating_sub(retained) {
            return false;
        }
        match self {
            Self::Secret => text.bytes().all(|byte| byte.is_ascii_graphic()),
            Self::AwsIamCredentials => text
                .bytes()
                .all(|byte| byte.is_ascii_graphic() || byte == b' '),
            _ => !text.chars().any(|character| {
                character.is_control() && !(self.multiline() && character == '\n')
            }),
        }
    }

    fn multiline(self) -> bool {
        matches!(
            self,
            Self::Question
                | Self::Instructions
                | Self::Profile
                | Self::MeetingNotes
                | Self::PinnedFacts
                | Self::Answer
        )
    }

    fn scrollable(self) -> bool {
        self.multiline() && self != Self::Question
    }

    fn is_secret(self) -> bool {
        matches!(self, Self::Secret | Self::AwsIamCredentials)
    }

    fn displayed_text(self, text: &str) -> String {
        if self.is_secret() {
            // One ASCII character per byte also preserves native UTF-16 offsets.
            "*".repeat(text.len())
        } else {
            text.to_owned()
        }
    }

    fn question_to_send(self, value: &str, composing: bool) -> Option<&str> {
        (self == Self::Question && !composing && !value.trim().is_empty()).then_some(value)
    }
}

pub(super) fn valid_meeting_context(notes: &str, pinned_facts: &str) -> bool {
    FieldKind::MeetingNotes.fits(notes, 0) && FieldKind::PinnedFacts.fits(pinned_facts, 0)
}

pub(super) struct SubmitQuestion;

struct MarkedText {
    range: Range<usize>,
    replaced: String,
    selection_before: [usize; 2],
}

impl MarkedText {
    fn finish(self, kind: FieldKind, value: &mut String, text: &str) -> [usize; 2] {
        if !text.is_empty() && kind.fits(text, value.len() - self.range.len()) {
            let end = self.range.start + text.len();
            value.replace_range(self.range, text);
            [end, end]
        } else {
            // An empty or rejected IMM result discards the provisional composition.
            value.replace_range(self.range, &self.replaced);
            self.selection_before
        }
    }
}

pub(super) struct TextField {
    kind: FieldKind,
    value: String,
    focus: FocusHandle,
    anchor: usize,
    caret: usize,
    marked: Option<MarkedText>,
    layout: Option<Rc<FieldLayout>>,
    scroll: Pixels,
    dragging: bool,
    reveal_caret: bool,
    tsf: Option<tsf::Document>,
    tsf_underline: Option<Range<usize>>,
    tsf_focus: Option<[Subscription; 3]>,
    tsf_unavailable: bool,
}

impl EventEmitter<SubmitQuestion> for TextField {}

impl Drop for TextField {
    fn drop(&mut self) {
        if self.kind.is_secret() {
            self.value.zeroize();
        }
    }
}

impl TextField {
    pub(super) fn endpoint(value: String, cx: &mut Context<Self>) -> Self {
        Self::new(FieldKind::Endpoint, value, cx)
    }

    pub(super) fn speech_endpoint(value: String, cx: &mut Context<Self>) -> Self {
        Self::new(FieldKind::SpeechEndpoint, value, cx)
    }

    pub(super) fn question(cx: &mut Context<Self>) -> Self {
        Self::new(FieldKind::Question, String::new(), cx)
    }

    pub(super) fn instructions(value: String, cx: &mut Context<Self>) -> Self {
        // Show existing settings verbatim. The edit limit governs new input,
        // so even a longer value from another client can be reviewed or reset.
        let mut field = Self::new(FieldKind::Instructions, String::new(), cx);
        field.value = value;
        field
    }

    pub(super) fn profile(value: &str, cx: &mut Context<Self>) -> Self {
        let mut field = Self::new(FieldKind::Profile, String::new(), cx);
        field.value = value.to_owned();
        field
    }

    pub(super) fn meeting_notes(cx: &mut Context<Self>) -> Self {
        Self::new(FieldKind::MeetingNotes, String::new(), cx)
    }

    pub(super) fn pinned_facts(cx: &mut Context<Self>) -> Self {
        Self::new(FieldKind::PinnedFacts, String::new(), cx)
    }

    pub(super) fn committed_value(&self) -> Option<&str> {
        (!self.kind.is_secret() && !self.composing()).then_some(self.value.as_str())
    }

    pub(super) fn secret(cx: &mut Context<Self>) -> Self {
        Self::new(FieldKind::Secret, String::new(), cx)
    }

    pub(super) fn aws_iam_credentials(cx: &mut Context<Self>) -> Self {
        Self::new(FieldKind::AwsIamCredentials, String::new(), cx)
    }

    pub(super) fn answer(value: &str, cx: &mut Context<Self>) -> Self {
        let mut field = Self::new(FieldKind::Answer, String::new(), cx);
        field.value = value.to_owned();
        field
    }

    pub(super) fn update_answer(
        &mut self,
        value: &str,
        same_identity: bool,
        cx: &mut Context<Self>,
    ) {
        if self.kind != FieldKind::Answer {
            return;
        }
        if let Some(suffix) = answer_suffix(&self.value, value, same_identity) {
            if !suffix.is_empty() {
                self.value.push_str(suffix);
                cx.notify();
            }
            return;
        }
        self.value = value.to_owned();
        self.reset_view(cx);
    }

    fn new(kind: FieldKind, value: String, cx: &mut Context<Self>) -> Self {
        let value = if kind.fits(&value, 0) {
            value
        } else {
            String::new()
        };
        Self {
            kind,
            caret: value.len(),
            anchor: value.len(),
            value,
            focus: cx.focus_handle().tab_stop(true),
            marked: None,
            layout: None,
            scroll: px(0.),
            dragging: false,
            reveal_caret: false,
            tsf: None,
            tsf_underline: None,
            tsf_focus: None,
            tsf_unavailable: false,
        }
    }

    pub(super) fn value(&self) -> &str {
        if self.kind.is_secret() {
            ""
        } else {
            &self.value
        }
    }

    pub(super) fn has_secret(&self) -> bool {
        self.kind.is_secret() && !self.value.is_empty()
    }

    /// Transfer the pending key once, leaving the existing focused editor empty.
    pub(super) fn take_secret(&mut self, cx: &mut Context<Self>) -> Option<String> {
        if !self.has_secret() {
            return None;
        }
        let secret = std::mem::take(&mut self.value);
        self.reset_view(cx);
        Some(secret)
    }

    pub(super) fn question_to_send(&self) -> Option<&str> {
        self.kind.question_to_send(&self.value, self.composing())
    }

    pub(super) fn composing(&self) -> bool {
        self.marked.is_some() || self.tsf.as_ref().is_some_and(tsf::Document::blocks_submit)
    }

    pub(super) fn set(&mut self, value: String, cx: &mut Context<Self>) {
        if (!self.kind.is_secret() || value.is_empty()) && self.kind.fits(&value, 0) {
            if self.kind.is_secret() {
                self.value.zeroize();
            }
            self.value = value;
            self.reset_view(cx);
        }
    }

    fn reset_view(&mut self, cx: &mut Context<Self>) {
        self.caret = if self.kind.scrollable() {
            0
        } else {
            self.value.len()
        };
        self.anchor = self.caret;
        self.marked = None;
        self.tsf_underline = None;
        self.layout = None;
        self.scroll = px(0.);
        self.dragging = false;
        self.reveal_caret = false;
        self.changed(cx);
    }

    fn native_snapshot(&self) -> tsf::Snapshot {
        tsf::Snapshot {
            text: self.value.clone(),
            anchor: self.anchor,
            caret: self.caret,
            underlined: self.tsf_underline.clone(),
        }
    }

    fn changed(&self, cx: &mut Context<Self>) {
        if let Some(document) = &self.tsf {
            document.sync_from_view(self.native_snapshot(), None);
        }
        cx.notify();
    }

    fn accept_tsf_snapshot(&mut self, snapshot: tsf::Snapshot, cx: &mut Context<Self>) {
        self.value = snapshot.text;
        self.anchor = snapshot.anchor;
        self.caret = snapshot.caret;
        self.tsf_underline = snapshot.underlined;
        self.layout = None;
        cx.notify();
    }

    fn open_tsf(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tsf.as_ref().is_some_and(tsf::Document::live)
            || self.marked.is_some()
            || self.tsf_unavailable
        {
            return;
        }
        self.close_tsf(cx);
        if self.focus.is_focused(window) && window.is_window_active() {
            match tsf::Document::open(self.native_snapshot(), window, cx) {
                Ok(document) => self.tsf = document,
                Err(error) => {
                    self.tsf_unavailable = true;
                    tracing::warn!(
                        hresult = error.code().0,
                        "question text services unavailable"
                    );
                }
            }
        }
    }

    fn close_tsf(&mut self, cx: &mut Context<Self>) {
        if let Some(snapshot) = self.tsf.take().and_then(tsf::Document::close) {
            self.accept_tsf_snapshot(snapshot, cx);
        }
    }

    pub(super) fn deactivate_tsf(&mut self, cx: &mut Context<Self>) {
        self.close_tsf(cx);
        self.tsf_unavailable = false;
    }

    fn selection(&self) -> Range<usize> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }

    fn edit(&mut self, range: Range<usize>, text: &str) -> bool {
        if !self.kind.fits(text, self.value.len() - range.len()) {
            return false;
        }
        self.apply_edit(range, text);
        true
    }

    fn apply_edit(&mut self, range: Range<usize>, text: &str) {
        if self.kind.is_secret() {
            let mut updated = String::with_capacity(self.value.len() - range.len() + text.len());
            updated.push_str(&self.value[..range.start]);
            updated.push_str(text);
            updated.push_str(&self.value[range.end..]);
            self.value.zeroize();
            self.value = updated;
        } else {
            self.value.replace_range(range.clone(), text);
        }
        self.caret = range.start + text.len();
        self.anchor = self.caret;
        self.marked = None;
        self.layout = None;
        self.reveal_caret |= self.kind.scrollable();
    }

    fn finish_composition(&mut self, text: &str) -> bool {
        let Some(marked) = self.marked.take() else {
            return false;
        };
        [self.anchor, self.caret] = marked.finish(self.kind, &mut self.value, text);
        self.layout = None;
        self.reveal_caret |= self.kind.scrollable();
        true
    }

    fn edit_range(&self, range: Option<Range<usize>>) -> Range<usize> {
        range
            .map(|range| utf8_range(&self.value, range))
            .or_else(|| self.marked.as_ref().map(|marked| marked.range.clone()))
            .unwrap_or_else(|| self.selection())
    }

    fn index_at(&self, position: Point<Pixels>) -> usize {
        self.layout.as_ref().map_or(self.caret, |layout| {
            let position = if !self.kind.multiline() {
                point(position.x, layout.bounds.top())
            } else {
                position
            };
            self.value.floor_char_boundary(layout.index_at(position))
        })
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        let modifiers = key.modifiers;
        // Let the platform input handler own keys while it is composing text.
        if self.composing() {
            // Bubble handlers must not leave the editor while the IME owns these keys.
            if matches!(key.key.as_str(), "escape" | "tab" | "[" | "х") {
                cx.stop_propagation();
            }
            return;
        }
        if modifiers.alt {
            return;
        }
        if self.kind.is_secret()
            && (((modifiers.control || modifiers.platform)
                && matches!(key.key.as_str(), "c" | "x" | "insert"))
                || (modifiers.shift && key.key == "delete"))
        {
            cx.stop_propagation();
            return;
        }
        let selected = self.selection();
        let previous = || {
            self.value[..self.caret]
                .char_indices()
                .next_back()
                .map_or(0, |(index, _)| index)
        };
        let next = || {
            self.caret
                + self.value[self.caret..]
                    .chars()
                    .next()
                    .map_or(0, char::len_utf8)
        };
        let answer = self.kind == FieldKind::Answer;
        if modifiers.control || modifiers.platform {
            let shortcut = if answer && key.key == "insert" {
                "c"
            } else {
                key.key.as_str()
            };
            match shortcut {
                "a" => {
                    self.anchor = 0;
                    self.caret = self.value.len();
                }
                "x" | "v" if answer => {}
                "c" | "x" if !selected.is_empty() => {
                    cx.write_to_clipboard(ClipboardItem::new_string(
                        self.value[selected.clone()].to_owned(),
                    ));
                    if key.key == "x" {
                        self.edit(selected, "");
                    }
                }
                "c" | "x" => {}
                "v" => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                        // Windows clipboard text represents line breaks with CRLF.
                        let text = if self.kind.multiline() {
                            text.replace("\r\n", "\n")
                        } else {
                            text
                        };
                        if self.kind.is_secret() {
                            self.edit(selected, &Zeroizing::new(text));
                        } else {
                            self.edit(selected, &text);
                        }
                    }
                }
                _ => return,
            }
        } else {
            match key.key.as_str() {
                "enter" if self.kind == FieldKind::Question => {
                    if modifiers.shift {
                        self.edit(selected, "\n");
                    } else if !event.is_held && self.question_to_send().is_some() {
                        cx.emit(SubmitQuestion);
                    }
                }
                "enter" if self.kind.scrollable() && !answer => {
                    self.edit(selected, "\n");
                }
                "up" | "down" if self.kind.multiline() => {
                    if let Some(layout) = &self.layout {
                        let position = layout.position(self.caret);
                        let dy = if key.key == "up" { -1. } else { 1. };
                        self.caret =
                            self.index_at(position + point(px(0.), layout.line_height * dy));
                        if !modifiers.shift {
                            self.anchor = self.caret;
                        }
                    }
                }
                "left" | "right" | "home" | "end" => {
                    self.caret = match key.key.as_str() {
                        "left" if !modifiers.shift && !selected.is_empty() => selected.start,
                        "right" if !modifiers.shift && !selected.is_empty() => selected.end,
                        "left" => previous(),
                        "right" => next(),
                        "home" => 0,
                        _ => self.value.len(),
                    };
                    if !modifiers.shift {
                        self.anchor = self.caret;
                    }
                }
                "backspace" | "delete" => {
                    let range = if !selected.is_empty() {
                        selected
                    } else if key.key == "backspace" {
                        previous()..self.caret
                    } else {
                        self.caret..next()
                    };
                    self.edit(range, "");
                }
                _ => return,
            }
            if self.kind.scrollable()
                && matches!(
                    key.key.as_str(),
                    "up" | "down" | "left" | "right" | "home" | "end"
                )
            {
                self.reveal_caret = true;
            }
        }
        cx.stop_propagation();
        self.changed(cx);
    }
}

fn utf8_offset(text: &str, offset: usize) -> usize {
    let mut consumed = 0;
    for (byte_index, character) in text.char_indices() {
        consumed += character.len_utf16();
        if consumed > offset {
            return byte_index;
        }
    }
    text.len()
}

fn utf8_range(text: &str, range: Range<usize>) -> Range<usize> {
    let start = utf8_offset(text, range.start);
    start..start.max(utf8_offset(text, range.end))
}

fn utf16_range(text: &str, range: Range<usize>) -> Range<usize> {
    text[..range.start].encode_utf16().count()..text[..range.end].encode_utf16().count()
}

impl EntityInputHandler for TextField {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = utf8_range(&self.value, range);
        *adjusted = Some(utf16_range(&self.value, range.clone()));
        Some(self.kind.displayed_text(&self.value[range]))
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: utf16_range(&self.value, self.selection()),
            reversed: self.caret < self.anchor,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked
            .as_ref()
            .map(|marked| utf16_range(&self.value, marked.range.clone()))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tsf.as_ref().is_some_and(tsf::Document::blocks_submit) {
            return;
        }
        if range.is_none() {
            if self.finish_composition(text) {
                cx.notify();
                return;
            }
            // With no active preview, IMM's empty cancellation is a no-op.
            if text.is_empty() {
                return;
            }
        }
        if self.edit(self.edit_range(range), text) {
            self.changed(cx);
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.kind.is_secret() {
            return;
        }
        if text.is_empty() {
            if self.finish_composition(text) {
                cx.notify();
            }
            return;
        }
        let range = self.edit_range(range);
        if !self.kind.fits(text, self.value.len() - range.len()) {
            return;
        }
        let start = range.start;
        let marked = self
            .marked
            .take()
            .filter(|marked| marked.range == range)
            .unwrap_or_else(|| MarkedText {
                range: range.clone(),
                replaced: self.value[range.clone()].to_owned(),
                selection_before: [self.anchor, self.caret],
            });
        self.apply_edit(range, text);
        self.marked = Some(MarkedText {
            range: start..self.caret,
            ..marked
        });
        if let Some(selection) = selection {
            let selection = utf8_range(text, selection);
            self.anchor = start + selection.start;
            self.caret = start + selection.end;
        }
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.layout.as_ref()?;
        let range = utf8_range(&self.value, range);
        Some(layout.text_bounds(range))
    }

    fn character_index_for_point(
        &mut self,
        position: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        self.layout.as_ref()?.bounds.localize(&position)?;
        Some(self.value[..self.index_at(position)].encode_utf16().count())
    }
}

fn answer_suffix<'a>(current: &str, next: &'a str, same_identity: bool) -> Option<&'a str> {
    same_identity.then(|| next.strip_prefix(current)).flatten()
}

impl Render for TextField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.kind == FieldKind::Question {
            if self.tsf_focus.is_none() {
                self.tsf_focus = Some([
                    cx.on_focus(&self.focus, window, Self::open_tsf),
                    cx.on_focus_out(&self.focus, window, |field, _, _, cx| {
                        field.deactivate_tsf(cx)
                    }),
                    cx.observe_window_activation(window, |field, window, cx| {
                        if window.is_window_active() {
                            field.open_tsf(window, cx);
                        } else {
                            field.deactivate_tsf(cx);
                        }
                    }),
                ]);
            }
            self.open_tsf(window, cx);
            if let Some(snapshot) = self.tsf.as_ref().and_then(tsf::Document::pending_snapshot) {
                self.accept_tsf_snapshot(snapshot, cx);
            }
        }
        let contrast = Palette::current(cx);
        let border = match (contrast, window.appearance()) {
            (Some(colors), _) => colors.text,
            (None, WindowAppearance::Dark | WindowAppearance::VibrantDark) => 0x666d79,
            _ => 0x667386,
        };
        div()
            .id(match self.kind {
                FieldKind::Endpoint => "local-answer-address",
                FieldKind::SpeechEndpoint => "cloud-speech-endpoint",
                FieldKind::Question => "meeting-question",
                FieldKind::Instructions => "meeting-context-instructions",
                FieldKind::Profile => "custom-profile-field",
                FieldKind::MeetingNotes => "meeting-context-notes",
                FieldKind::PinnedFacts => "meeting-context-pinned-facts",
                FieldKind::Secret => "cloud-answer-key",
                FieldKind::AwsIamCredentials => "aws-speech-iam-credentials",
                FieldKind::Answer => "meeting-answer-text",
            })
            .track_focus(&self.focus)
            .cursor(CursorStyle::IBeam)
            .border_1()
            .border_color(rgb(border))
            .when_some(contrast, |field, colors| field.bg(rgb(colors.background)))
            .focus(move |style| match contrast {
                Some(_) => style.border_2(),
                None => style.border_color(rgb(0x4585dc)),
            })
            .rounded_md()
            .px_2()
            .py_1()
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|field, event: &gpui::MouseDownEvent, window, cx| {
                    field.focus.focus(window);
                    if field.tsf.as_ref().is_some_and(tsf::Document::blocks_submit) {
                        field.close_tsf(cx);
                        return;
                    }
                    field.caret = field.index_at(event.position);
                    if !event.modifiers.shift {
                        field.anchor = field.caret;
                    }
                    field.dragging = true;
                    field.reveal_caret = field.kind.scrollable();
                    field.changed(cx);
                }),
            )
            .on_mouse_move(cx.listener(|field, event: &gpui::MouseMoveEvent, _, cx| {
                if field.dragging && event.pressed_button == Some(MouseButton::Left) {
                    field.caret = field.index_at(event.position);
                    field.reveal_caret = field.kind.scrollable();
                    field.changed(cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|field, _, _, _| field.dragging = false),
            )
            .when(self.kind.scrollable(), |field| {
                field.on_scroll_wheel(cx.listener(|field, event: &ScrollWheelEvent, _, cx| {
                    let Some(layout) = &field.layout else {
                        return;
                    };
                    let dy = event.delta.pixel_delta(layout.line_height).y;
                    let offset = (field.scroll - dy).clamp(px(0.), layout.max_scroll());
                    if field.scroll != offset {
                        field.scroll = offset;
                        field.reveal_caret = false;
                        cx.stop_propagation();
                        cx.notify();
                    }
                }))
            })
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|field, _, _, _| field.dragging = false),
            )
            .child(FieldText(cx.entity()))
    }
}

struct PaintedLine {
    top: Pixels,
    start: usize,
    text: WrappedLine,
}

struct FieldLayout {
    bounds: Bounds<Pixels>,
    origin: Point<Pixels>,
    lines: Vec<PaintedLine>,
    line_height: Pixels,
    content_height: Pixels,
}

impl FieldLayout {
    fn text_bounds(&self, range: Range<usize>) -> Bounds<Pixels> {
        let start = self.position(range.start);
        let end = self.position(range.end);
        let (left, right) = if start.y == end.y {
            (start.x.min(end.x), start.x.max(end.x) + px(1.))
        } else {
            (self.bounds.left(), self.bounds.right())
        };
        Bounds::from_corners(point(left, start.y), point(right, end.y + self.line_height))
    }

    fn max_scroll(&self) -> Pixels {
        (self.content_height - self.bounds.size.height).max(px(0.))
    }

    fn position(&self, index: usize) -> Point<Pixels> {
        self.lines
            .iter()
            .find_map(|line| {
                let index = index.checked_sub(line.start)?;
                let local = line.text.position_for_index(index, self.line_height)?;
                Some(self.origin + point(local.x, line.top + local.y))
            })
            .unwrap_or(self.origin)
    }

    fn index_at(&self, position: Point<Pixels>) -> usize {
        let relative = position - self.origin;
        if relative.y < px(0.) {
            return 0;
        }
        let line = self
            .lines
            .iter()
            .find(|line| relative.y < line.top + line.text.size(self.line_height).height);
        if let Some(line) = line {
            let position = point(relative.x, relative.y - line.top);
            let index = line
                .text
                .closest_index_for_position(position, self.line_height)
                .unwrap_or_else(|index| index);
            return line.start + index;
        }
        self.lines
            .last()
            .map_or(0, |line| line.start + line.text.len())
    }

    fn paint_selection(&self, selection: Range<usize>, color: Rgba, window: &mut Window) {
        let start = self.position(selection.start);
        let end = self.position(selection.end);
        let mut paint = |left, right, top, bottom| {
            if left < right && top < bottom {
                window.paint_quad(fill(
                    Bounds::from_corners(point(left, top), point(right, bottom)),
                    color,
                ));
            }
        };
        if start.y == end.y {
            paint(
                start.x.min(end.x),
                start.x.max(end.x),
                start.y,
                end.y + self.line_height,
            );
        } else {
            paint(
                start.x,
                self.bounds.right(),
                start.y,
                start.y + self.line_height,
            );
            paint(
                self.bounds.left(),
                self.bounds.right(),
                start.y + self.line_height,
                end.y,
            );
            paint(self.bounds.left(), end.x, end.y, end.y + self.line_height);
        }
    }
}

fn field_runs(
    base: TextRun,
    marked: Option<&Range<usize>>,
    selected: Option<(Range<usize>, Hsla)>,
) -> Vec<TextRun> {
    if marked.is_none() && selected.is_none() {
        return vec![base];
    }
    let mut boundaries = vec![0, base.len];
    if let Some(marked) = marked {
        boundaries.extend([marked.start, marked.end]);
    }
    if let Some((range, _)) = &selected {
        boundaries.extend([range.start, range.end]);
    }
    boundaries.sort_unstable();
    boundaries.dedup();
    boundaries
        .windows(2)
        .map(|span| {
            let mut run = base.clone();
            run.len = span[1] - span[0];
            if let Some((_, color)) = selected
                .as_ref()
                .filter(|(range, _)| range.contains(&span[0]))
            {
                run.color = *color;
            }
            if marked.is_some_and(|range| range.contains(&span[0])) {
                run.underline = Some(UnderlineStyle {
                    thickness: px(1.),
                    color: Some(run.color),
                    wavy: false,
                });
            }
            run
        })
        .collect()
}

struct FieldText(Entity<TextField>);

impl IntoElement for FieldText {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for FieldText {
    type RequestLayoutState = ();
    type PrepaintState = Option<FieldLayout>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        let rows = match self.0.read(cx).kind {
            FieldKind::Question => 4usize,
            FieldKind::MeetingNotes | FieldKind::PinnedFacts => 3,
            FieldKind::Instructions | FieldKind::Profile | FieldKind::Answer => 6,
            _ => 1,
        };
        style.size.height = (window.line_height() * rows).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Option<FieldLayout> {
        let field = self.0.read(cx);
        let caret = field.caret;
        let style = window.text_style();
        let run = TextRun {
            len: field.value.len(),
            font: style.font(),
            color: style.color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let selected = Palette::current(cx).and_then(|colors| {
            let selection = field.selection();
            (field.focus.is_focused(window) && !selection.is_empty())
                .then(|| (selection, rgb(colors.highlight_text).into()))
        });
        let runs = field_runs(
            run,
            field
                .tsf_underline
                .as_ref()
                .or_else(|| field.marked.as_ref().map(|marked| &marked.range)),
            selected,
        );
        let line_height = window.line_height();
        let wrap = field
            .kind
            .multiline()
            .then_some(bounds.size.width.max(px(1.)));
        let shaped = window
            .text_system()
            .shape_text(
                field.kind.displayed_text(&field.value).into(),
                style.font_size.to_pixels(window.rem_size()),
                &runs,
                wrap,
                None,
            )
            .ok()?;
        let mut start = 0;
        let mut top = px(0.);
        let lines = shaped
            .into_iter()
            .map(|text| {
                let line = PaintedLine { top, start, text };
                start += line.text.len() + 1;
                top += line.text.size(line_height).height;
                line
            })
            .collect();
        let mut layout = FieldLayout {
            bounds,
            origin: bounds.origin,
            line_height,
            lines,
            content_height: top,
        };
        let cursor = layout.position(caret) - bounds.origin;
        if field.kind.multiline() {
            let scroll = if field.kind == FieldKind::Question || field.reveal_caret {
                field
                    .scroll
                    .max(cursor.y + line_height - bounds.size.height)
                    .min(cursor.y)
            } else {
                field.scroll
            };
            layout.origin.y -= scroll.clamp(px(0.), layout.max_scroll());
        } else {
            layout.origin.x -= (cursor.x - bounds.size.width + px(4.)).max(px(0.));
        }
        Some(layout)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(layout) = prepaint.take().map(Rc::new) else {
            return;
        };
        let field = self.0.read(cx);
        let focus = field.focus.clone();
        let selection = field.selection();
        let caret = field.caret;
        let color = window.text_style().color;
        let selection_color =
            Palette::current(cx).map_or_else(|| rgba(0x4585dc60), |colors| rgb(colors.highlight));
        window.handle_input(&focus, ElementInputHandler::new(bounds, self.0.clone()), cx);
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            if focus.is_focused(window) && !selection.is_empty() {
                layout.paint_selection(selection.clone(), selection_color, window);
            }
            for line in &layout.lines {
                let origin = layout.origin + point(px(0.), line.top);
                if origin.y < bounds.bottom()
                    && origin.y + line.text.size(layout.line_height).height > bounds.top()
                {
                    let _ = line.text.paint(
                        origin,
                        layout.line_height,
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                }
            }
            if focus.is_focused(window) && selection.is_empty() {
                let start = layout.position(caret);
                window.paint_quad(fill(
                    Bounds::from_corners(start, start + point(px(1.), layout.line_height)),
                    color,
                ));
            }
        });
        let visible = window.content_mask().bounds.intersect(&bounds);
        let scale = window.scale_factor();
        self.0.update(cx, |field, _| {
            field.scroll = bounds.top() - layout.origin.y;
            field.reveal_caret = false;
            if let Some(document) = &field.tsf {
                document.sync_from_view(
                    field.native_snapshot(),
                    Some(tsf::Geometry {
                        layout: layout.clone(),
                        visible,
                        scale,
                    }),
                );
            }
            field.layout = Some(layout);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contrast_selection_preserves_the_ime_underline_across_utf8_boundaries() {
        let text = "a🧪日z";
        let base_color = rgb(0xffffff).into();
        let selected_color = rgb(0x000000).into();
        let runs = field_runs(
            TextRun {
                len: text.len(),
                font: gpui::font("Segoe UI"),
                color: base_color,
                background_color: None,
                underline: None,
                strikethrough: None,
            },
            Some(&(1..8)),
            Some((5..8, selected_color)),
        );
        assert_eq!(
            runs.iter().map(|run| run.len).collect::<Vec<_>>(),
            [1, 4, 3, 1]
        );
        assert_eq!(runs[1].underline.unwrap().color, Some(base_color));
        assert_eq!(runs[2].color, selected_color);
        assert_eq!(runs[2].underline.unwrap().color, Some(selected_color));
    }

    #[test]
    fn only_the_question_accepts_newlines_and_both_fields_are_bounded() {
        assert!(FieldKind::Endpoint.fits("http://[::1]:1234/v1/", 0));
        assert!(!FieldKind::Endpoint.fits("http://localhost:\n1234", 0));
        assert!(!FieldKind::Endpoint.fits("12", 1023));
        assert!(FieldKind::SpeechEndpoint.fits("12", 2046));
        assert!(!FieldKind::SpeechEndpoint.fits("12", 2047));
        assert!(FieldKind::Question.fits("First line\nSecond line", 0));
        assert!(FieldKind::Instructions.fits("Первая строка\nВторая строка", 0));
        assert!(
            !FieldKind::Instructions.fits("я", MeetingContextPreset::MAX_INSTRUCTIONS_BYTES - 1,)
        );
        assert!(!FieldKind::Question.fits("No\0controls", 0));
        assert!(!FieldKind::Question.fits("12", 8191));
        for field in [FieldKind::MeetingNotes, FieldKind::PinnedFacts] {
            assert!(field.fits("Первая строка\nВторая строка", 0));
            assert!(!field.fits("я", MAX_CONTEXT_FIELD_BYTES - 1));
        }
    }

    #[test]
    fn native_ranges_are_clamped_to_character_boundaries() {
        let text = "a🧪д\n日";
        assert_eq!(utf8_range(text, 1..3), 1..5);
        assert_eq!(utf8_range(text, 2..99), 1..11);
        assert_eq!(utf16_range(text, 1..5), 1..3);
        assert_eq!(utf8_range(text, 5..6), 8..11);
    }

    #[test]
    fn submitting_requires_committed_nonblank_question_text() {
        let draft = "Первая строка.\n続き";
        assert_eq!(FieldKind::Question.question_to_send(draft, true), None);
        assert_eq!(FieldKind::Question.question_to_send(" \n ", false), None);
        assert_eq!(
            FieldKind::Question.question_to_send(draft, false),
            Some(draft)
        );
        assert_eq!(FieldKind::Endpoint.question_to_send(draft, false), None);
    }

    #[test]
    fn rejected_or_empty_ime_result_restores_the_previous_draft_and_selection() {
        let prefix = "a".repeat(8 * 1024 - 4);
        let start = prefix.len();
        let end = start + "か".len();
        for result in ["漢字", ""] {
            let mut draft = format!("{prefix}か");
            let marked = MarkedText {
                range: start..end,
                replaced: "旧".into(),
                selection_before: [end, start],
            };
            assert_eq!(
                marked.finish(FieldKind::Question, &mut draft, result),
                [end, start]
            );
            assert_eq!(draft, format!("{prefix}旧"));
        }

        let mut draft = format!("{prefix}か");
        let marked = MarkedText {
            range: start..end,
            replaced: "旧".into(),
            selection_before: [end, start],
        };
        assert_eq!(
            marked.finish(FieldKind::Question, &mut draft, "漢"),
            [end, end]
        );
        assert_eq!(draft, format!("{prefix}漢"));
    }

    #[test]
    fn secret_masks_preserve_indexing_for_every_accepted_byte() {
        let value = "1a-!C";
        assert!(FieldKind::Secret.fits(value, 0));
        let mask = FieldKind::Secret.displayed_text(value);
        assert_eq!(mask, "*****");
        assert_eq!(mask.encode_utf16().count(), value.encode_utf16().count());
        assert_eq!(FieldKind::Secret.displayed_text(&value[1..4]), "***");
        assert!(!FieldKind::Secret.fits("a\nb", 0));
        assert!(!FieldKind::Secret.fits("ab c", 0));
        assert!(!FieldKind::Secret.fits("文", 0));
        assert!(FieldKind::Secret.fits("a", MAX_SECRET_BYTES - 1));
        assert!(!FieldKind::Secret.fits("ab", MAX_SECRET_BYTES - 1));
    }

    #[test]
    fn aws_iam_field_accepts_large_json_with_spaces_and_preserves_a_mask() {
        let field = FieldKind::AwsIamCredentials;
        let input = r#"{ "sessionToken": "example" }"#;
        assert!(field.is_secret());
        assert!(field.fits(input, 0));
        assert_eq!(field.displayed_text(input), "*".repeat(input.len()));
        assert!(field.fits(input, AWS_TRANSCRIBE_CREDENTIAL_MAX_BYTES - input.len()));
        assert!(!field.fits(input, AWS_TRANSCRIBE_CREDENTIAL_MAX_BYTES - input.len() + 1));
        assert!(!field.fits("a\r\nb", 0));
    }

    #[test]
    fn answer_updates_keep_selection_only_for_the_same_append_only_stream() {
        assert_eq!(
            answer_suffix("Ответ", "Ответ готов.", true),
            Some(" готов.")
        );
        assert_eq!(answer_suffix("Ответ", "Ответ", false), None);
        assert_eq!(answer_suffix("Ответ", "От", true), None);
        assert_eq!(answer_suffix("Ответ", "Новый ответ", true), None);
        assert!(!FieldKind::Answer.fits("replacement", 0));
    }
}
