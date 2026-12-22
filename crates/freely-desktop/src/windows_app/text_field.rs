//! GPUI editor state. Offsets here are UTF-8 byte indices. `input` adapts
//! keyboard and UTF-16 input, `layout` owns hit testing and paint, and only
//! the meeting question attaches a native Text Services Framework document.
mod history;
mod input;
mod layout;
mod tsf;

use super::contrast::Palette;
use super::meeting_context::MAX_CONTEXT_FIELD_BYTES;
use freely_core::AudioSource;
use freely_desktop::backdrop::Backdrop;
use freely_desktop::kit::BorderTint;
use freely_desktop::theme::{radius, space, Theme};
use freely_llm::AWS_TRANSCRIBE_CREDENTIAL_MAX_BYTES;
use freely_storage::MeetingContextPreset;
use gpui::{
    div, prelude::*, px, rgb, Context, CursorStyle, EventEmitter, FocusHandle, MouseButton, Pixels,
    ScrollWheelEvent, Subscription, Window, WindowAppearance,
};
use history::{difference, History};
use input::utf8_range;
use layout::{FieldLayout, FieldText};
use std::ops::Range;
use std::rc::Rc;
use zeroize::Zeroize;

#[derive(Clone, Copy, PartialEq, Eq)]
enum FieldKind {
    Endpoint,
    SpeechEndpoint,
    Question,
    Instructions,
    Profile,
    ProfileName,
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
    /// The most the field keeps, in UTF-8 bytes.
    fn limit(self) -> usize {
        match self {
            Self::Endpoint => 1024,
            Self::SpeechEndpoint => 2048,
            Self::Question => MAX_QUESTION_BYTES,
            Self::Instructions => MeetingContextPreset::MAX_INSTRUCTIONS_BYTES,
            Self::Profile => freely_storage::MAXIMUM_IMPORT_BYTES,
            Self::ProfileName => freely_desktop::profiles::Field::Name.limit(),
            Self::MeetingNotes | Self::PinnedFacts => MAX_CONTEXT_FIELD_BYTES,
            Self::Secret => MAX_SECRET_BYTES,
            Self::AwsIamCredentials => AWS_TRANSCRIBE_CREDENTIAL_MAX_BYTES,
            Self::Answer => 0,
        }
    }

    /// How many characters of `text` are too many beside `retained` bytes. A
    /// person hears of it where they write, never for a key.
    fn too_many(self, text: &str, retained: usize) -> Option<usize> {
        let over = (retained + text.len()).checked_sub(self.limit())?;
        let told = matches!(
            self,
            Self::Instructions
                | Self::Profile
                | Self::ProfileName
                | Self::MeetingNotes
                | Self::PinnedFacts
        );
        (told && over > 0).then(|| (over * text.chars().count()).div_ceil(text.len()))
    }

    fn fits(self, text: &str, retained: usize) -> bool {
        if self == Self::Answer || text.len() > self.limit().saturating_sub(retained) {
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

    /// Only the words. The meeting's page draws the field around a question,
    /// and an excerpt lies straight on the page.
    fn bare(self) -> bool {
        matches!(self, Self::Question | Self::Answer)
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
    /// The caret stands at the start of a line and not at the end of the one
    /// above, which is the same place in a text that wraps.
    leads: Option<usize>,
    marked: Option<MarkedText>,
    history: History,
    /// The text and its selection before a Text Services composition.
    composed_over: Option<(String, [usize; 2])>,
    layout: Option<Rc<FieldLayout>>,
    scroll: Pixels,
    dragging: bool,
    reveal_caret: bool,
    /// The page moves until this field is in sight.
    reveal_field: bool,
    tsf: Option<tsf::Document>,
    tsf_underline: Option<Range<usize>>,
    tsf_focus: Option<[Subscription; 3]>,
    tsf_unavailable: bool,
    /// Takes the height its place gives it.
    fills: bool,
    /// The next frame gives this field the keyboard.
    wants_focus: bool,
    /// How much longer the last text was than the room for it. It was not
    /// taken, and the page around the field says so.
    refused: Option<usize>,
    /// An excerpt shows its last lines.
    at_end: bool,
    /// The speakers in an excerpt of the transcript.
    names: Vec<(Range<usize>, AudioSource)>,
}

impl EventEmitter<SubmitQuestion> for TextField {}

impl gpui::Focusable for TextField {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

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

    pub(super) fn profile_name(value: &str, cx: &mut Context<Self>) -> Self {
        let mut field = Self::new(FieldKind::ProfileName, String::new(), cx);
        field.value = value.to_owned();
        field.caret = field.value.len();
        field.anchor = field.caret;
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

    /// Words to select in, which opens with the byte `at` in sight. `names`
    /// are the speakers in it.
    pub(super) fn excerpt(
        value: String,
        at: usize,
        names: Vec<(Range<usize>, AudioSource)>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut field = Self::new(FieldKind::Answer, String::new(), cx);
        field.value = value;
        field.names = names;
        field.caret = at;
        field.anchor = at;
        field.reveal_caret = true;
        field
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
            leads: None,
            marked: None,
            history: History::default(),
            composed_over: None,
            layout: None,
            scroll: px(0.),
            dragging: false,
            reveal_caret: false,
            reveal_field: false,
            tsf: None,
            tsf_underline: None,
            tsf_focus: None,
            tsf_unavailable: false,
            fills: false,
            wants_focus: false,
            refused: None,
            at_end: false,
            names: Vec::new(),
        }
    }

    /// How many characters were too many in the last text that did not go
    /// in, until the next one that does.
    pub(super) fn refused(&self) -> Option<usize> {
        self.refused
    }

    /// The same with everything in it selected, so typing replaces it.
    pub(super) fn request_replacement(&mut self, cx: &mut Context<Self>) {
        self.anchor = 0;
        self.caret = self.value.len();
        self.request_focus(cx);
    }

    /// Gives this field the keyboard as soon as it is drawn: the page opened
    /// for it, or it is the one that can fix a problem.
    pub(super) fn request_focus(&mut self, cx: &mut Context<Self>) {
        self.wants_focus = true;
        self.reveal_field = true;
        cx.notify();
    }

    /// The field takes the height its place gives it, and never less than two
    /// lines.
    pub(super) fn filling(mut self) -> Self {
        self.fills = true;
        self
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

    /// Puts `text` in the place of everything here, as a step that can be
    /// taken back: the person asked for it, and what they wrote is gone.
    pub(super) fn write_over(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.edit(0..self.value.len(), text) {
            [self.anchor, self.caret] = [0, 0];
            self.changed(cx);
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
        self.history = History::default();
        self.composed_over = None;
        self.tsf_underline = None;
        self.layout = None;
        self.scroll = px(0.);
        self.refused = None;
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
        let old = std::mem::replace(&mut self.value, snapshot.text);
        let selection = [self.anchor, self.caret];
        self.anchor = snapshot.anchor;
        self.caret = snapshot.caret;
        self.tsf_underline = snapshot.underlined;
        self.layout = None;
        match self.composing() {
            true if self.composed_over.is_none() && old != self.value => {
                self.composed_over = Some((old, selection));
            }
            true => {}
            false if self.composed_over.is_some() => self.settle(),
            // The touch keyboard, for one, writes without composing.
            false => {
                let (at, removed, added) = difference(&old, &self.value);
                self.history.note(at, removed, added, selection);
            }
        }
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
}

impl Render for TextField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.wants_focus) {
            self.focus.focus(window);
        }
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
        let dark = matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        // The accent edge every field has while it is written in. A contrast
        // theme shows it with the system's own highlight.
        let focus = match contrast {
            Some(colors) => colors.theme_palette().focus,
            None => freely_desktop::theme::Palette::for_appearance(dark, false).accent_fill,
        };
        div()
            .id(match self.kind {
                FieldKind::Endpoint => "local-answer-address",
                FieldKind::SpeechEndpoint => "cloud-speech-endpoint",
                FieldKind::Question => "meeting-question",
                FieldKind::Instructions => "meeting-context-instructions",
                FieldKind::Profile => "custom-profile-field",
                FieldKind::ProfileName => "custom-profile-name",
                FieldKind::MeetingNotes => "meeting-context-notes",
                FieldKind::PinnedFacts => "meeting-context-pinned-facts",
                FieldKind::Secret => "cloud-answer-key",
                FieldKind::AwsIamCredentials => "aws-speech-iam-credentials",
                FieldKind::Answer => "meeting-answer-text",
            })
            .track_focus(&self.focus)
            .cursor(CursorStyle::IBeam)
            .when(!self.kind.bare(), |field| {
                // One line is a control like the buttons around it. A place
                // for more is a sheet.
                let corner = match self.kind.multiline() {
                    true => radius::SHEET,
                    false => radius::CONTROL,
                };
                let field = field.border_1().py_1();
                let field = match contrast {
                    Some(colors) => field
                        .rounded_md()
                        .px_2()
                        .bg(rgb(colors.background))
                        .border_tint(rgb(colors.text)),
                    None => {
                        let theme = Theme::new(dark, false, 1., false, false);
                        // The waiting sun's glow is a see-through layer
                        // already, and a second one over it would turn grey.
                        // So a field is opaque.
                        let paper = Theme {
                            backdrop: Backdrop::new(theme.palette.canvas, 0.),
                            ..theme
                        };
                        field
                            .rounded(px(corner))
                            .px(px(space::L))
                            .bg(paper.field_fill())
                            .border_tint(paper.field_edge())
                    }
                };
                field.focus(move |style| match contrast {
                    Some(_) => style.border_2().border_color(rgb(focus)),
                    None => style.border_color(rgb(focus)),
                })
            })
            .when(self.kind == FieldKind::Answer, |field| {
                field.flex_1().min_h_0().flex().flex_col()
            })
            // Words that scroll keep clear of the round corners.
            .when(self.fills, |field| {
                field.flex_1().min_h_0().flex().flex_col().py(px(space::S))
            })
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|field, event: &gpui::MouseDownEvent, window, cx| {
                    field.focus.focus(window);
                    if field.tsf.as_ref().is_some_and(tsf::Document::blocks_submit) {
                        field.close_tsf(cx);
                        return;
                    }
                    field.go_to_position(event.position, event.modifiers.shift);
                    field.dragging = true;
                    field.reveal_caret = field.kind.scrollable();
                    field.changed(cx);
                }),
            )
            .on_mouse_move(cx.listener(|field, event: &gpui::MouseMoveEvent, _, cx| {
                if field.dragging && event.pressed_button == Some(MouseButton::Left) {
                    field.go_to_position(event.position, true);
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
                        field.at_end = false;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_limits_count_bytes_and_only_multiline_inputs_accept_newlines() {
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
        assert!(FieldKind::ProfileName.fits("Созвоны", 0));
        assert!(!FieldKind::ProfileName.fits("Созвоны\n", 0));
        assert!(!FieldKind::ProfileName.fits("я", 119));
        for field in [FieldKind::MeetingNotes, FieldKind::PinnedFacts] {
            assert!(field.fits("Первая строка\nВторая строка", 0));
            assert!(!field.fits("я", MAX_CONTEXT_FIELD_BYTES - 1));
        }
    }

    #[test]
    fn a_text_that_does_not_fit_is_counted_where_people_write_but_never_a_key() {
        let notes = FieldKind::MeetingNotes;
        assert_eq!(notes.too_many("abc", 0), None);
        assert_eq!(notes.too_many("abc", MAX_CONTEXT_FIELD_BYTES - 3), None);
        assert_eq!(notes.too_many("abc", MAX_CONTEXT_FIELD_BYTES - 1), Some(2));
        // Two bytes are one Cyrillic letter.
        assert_eq!(notes.too_many("яяя", MAX_CONTEXT_FIELD_BYTES - 2), Some(2));
        let key = "k".repeat(MAX_SECRET_BYTES + 1);
        assert!(!FieldKind::Secret.fits(&key, 0));
        assert_eq!(FieldKind::Secret.too_many(&key, 0), None);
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
    fn an_excerpt_is_read_and_never_typed_into() {
        assert!(!FieldKind::Answer.fits("replacement", 0));
    }
}
