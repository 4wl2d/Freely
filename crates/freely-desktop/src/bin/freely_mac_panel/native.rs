//! AppKit controls layered over GPUI. The panel itself stays nonactivating
//! until the user explicitly focuses an input.
mod api_key_field;
mod input;
pub(super) mod meeting_accessibility;
pub(super) mod meeting_context_editor;
pub(super) mod provider_fields;

use self::api_key_field::ApiKeyField;
use crate::appearance::{question_actions, EDITOR_HEIGHT, HEADER_HEIGHT, PANEL_GAP, PANEL_INSET};
use crate::placement::{DragHeader, PanelDrag};
use crate::view::meeting_context::MeetingNoteField;
use crate::view::text;
use crate::Message;
use anyhow::{bail, ensure, Context as _};
use freely_desktop::macos_question_input::QuestionInput;
use freely_mac_host::protocol::{MeetingLanguage, MeetingStartContext};
use freely_platform_mac::panel::{
    configure_floating_panel, frontmost_app_pid, restore_frontmost_app, show_passive,
};
use gpui::Window;
use input::LocalMonitor;
use meeting_accessibility::MeetingAccessibility;
use meeting_context_editor::{InstructionsSlot, MeetingContextEditor};
use objc2::rc::{Retained, Weak};
use objc2_app_kit::{
    NSAccessibility, NSColor, NSFont, NSTextField, NSTextInputClient, NSTextView, NSView, NSWindow,
    NSWindowAnimationBehavior,
};
use objc2_foundation::{ns_string, MainThreadMarker, NSPoint, NSRect, NSSize, NSString};
use provider_fields::{text_of, Field, ModelSearch, ProviderFields, TextWatch};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::Cell;
use std::rc::Rc;
use tokio::sync::mpsc::UnboundedSender;

const MARGIN: f64 = PANEL_INSET as f64;
const GAP: f64 = PANEL_GAP as f64;
const HEADER: f64 = HEADER_HEIGHT as f64;
const EDITOR_TOP: f64 = MARGIN + HEADER + GAP;
const MIN_WIDTH: f64 = 520.0;
const MIN_EXPANDED_HEIGHT: f64 = 360.0;
const COMPACT_HEIGHT: f64 = 128.0;
pub(super) const COMPACT_DRAG_HEIGHT: f32 = 16.0;
pub(super) const RESIZE_EDGE: f32 = 6.0;

/// The Settings window's field for instructions and profiles. `limit` is what
/// the field can keep, in UTF-8 bytes. A name has only one line.
pub(crate) trait InstructionsHost {
    fn show_meeting_instructions(
        &self,
        instructions: &str,
        label: &str,
        limit: usize,
        one_line: bool,
    );
    fn hide_meeting_instructions(&self);
    fn meeting_instructions(&self) -> Option<String>;
    fn set_meeting_instructions_editable(&self, editable: bool);
    fn focus_meeting_instructions(&self);
    /// Focuses the text with all of it selected.
    fn select_meeting_instructions(&self);
}

/// The panel's two fields for what a meeting should know.
pub(crate) trait NotesHost {
    fn show_notes(&self, notes: &MeetingStartContext, language: MeetingLanguage);
    fn hide_notes(&self);
    /// The notes as typed, with any text still being composed.
    fn notes(&self) -> MeetingStartContext;
    fn composing_notes(&self) -> bool;
    fn focus_note(&self, field: MeetingNoteField);
}

struct PanelInputState {
    previous_frontmost: Cell<Option<i32>>,
    editor_visible: Cell<bool>,
    transcription_only: Cell<bool>,
    compact: Cell<bool>,
    actions: Cell<bool>,
    position_locked: Cell<bool>,
    drag_header: DragHeader,
    drag: Cell<Option<PanelDrag>>,
    resizable: bool,
}

pub struct NativePanel {
    // Unregister before the AppKit controls and GPUI view are released.
    _local_monitor: LocalMonitor,
    pub window: Retained<NSWindow>,
    gpui_view: Weak<NSView>,
    pub question: QuestionInput,
    question_session: Rc<Cell<Option<uuid::Uuid>>>,
    pub(super) accessibility: Option<Retained<MeetingAccessibility>>,
    local_answer_endpoint: Option<Retained<NSTextField>>,
    api_key: Option<ApiKeyField>,
    speech_model: Option<Retained<NSTextField>>,
    /// The field for a model's name stands over a long list of models.
    searching: Cell<bool>,
    /// The fields tell what is typed, since what is missing is said beside
    /// the page's next step.
    _typed: Vec<TextWatch>,
    speech_key: Option<ApiKeyField>,
    speech_route_detail: Option<Retained<NSTextField>>,
    speech_project: Option<Retained<NSTextField>>,
    pub(super) provider_fields: ProviderFields,
    notes: Option<[MeetingContextEditor; 2]>,
    expanded_size: Cell<NSSize>,
    /// The text scale and the language the question editor is laid out for.
    layout: Cell<(f64, MeetingLanguage)>,
    /// The question had the keyboard when a page took its place.
    question_waits: Cell<bool>,
    input_state: Rc<PanelInputState>,
}

impl NativePanel {
    pub fn new(
        window: &Window,
        mtm: MainThreadMarker,
        desktop: bool,
        send: UnboundedSender<Message>,
    ) -> anyhow::Result<Self> {
        let handle = HasWindowHandle::window_handle(window)
            .map_err(|error| anyhow::anyhow!("cannot obtain the GPUI window: {error}"))?;
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
            bail!("GPUI did not supply an AppKit window handle");
        };
        // GPUI owns the NSView for as long as the window handle is borrowed.
        let view = unsafe { &*handle.ns_view.cast::<NSView>().as_ptr() };
        let window = view.window().context("GPUI view has no AppKit window")?;
        let content = window
            .contentView()
            .context("GPUI panel has no content view")?;
        configure_floating_panel(&window, true, mtm);
        freely_platform_mac::capture_privacy::protect(&window);
        if desktop {
            // AppKit's server-side drag and Option tiling compete with our
            // magnetic guides. Freely tracks only its own title and grip.
            window.setMovable(false);
        }
        window.setTitle(ns_string!("Freely"));
        window.setMinSize(NSSize::new(MIN_WIDTH, MIN_EXPANDED_HEIGHT));
        let expanded_size = Cell::new(window.frame().size);
        let submit = send.clone();
        let question_session = Rc::new(Cell::new(None));
        let owner = question_session.clone();
        let question = QuestionInput::install(
            &content,
            view,
            mtm,
            NSSize::new(MARGIN, EDITOR_TOP),
            EDITOR_HEIGHT,
            move |question| {
                let _ = submit.send(Message::SubmitDraft(owner.get(), Some(question)));
            },
        );
        let watch = send.clone();
        question.editor.watch(move |state| {
            let _ = watch.send(Message::QuestionEditor(state));
        });
        let text_color = NSColor::labelColor();
        question.editor.setTextColor(Some(&text_color));
        question.editor.setInsertionPointColor(Some(&text_color));
        let accessibility =
            desktop.then(|| MeetingAccessibility::install(&content, view, mtm, send.clone()));
        let text_field = || desktop.then(|| install_text_field(mtm));
        let key_field = || desktop.then(|| ApiKeyField::install(mtm));
        let (local_answer_endpoint, api_key) = (text_field(), key_field());
        let (speech_model, speech_key) = (text_field(), key_field());
        let (speech_route_detail, speech_project) = (text_field(), text_field());
        // In the order of `Field`.
        let fields = [
            (speech_model.as_deref(), Field::Model),
            (speech_key.as_ref().map(ApiKeyField::control), Field::Key),
            (speech_route_detail.as_deref(), Field::Route),
            (speech_project.as_deref(), Field::Project),
            (local_answer_endpoint.as_deref(), Field::LocalEndpoint),
            (api_key.as_ref().map(ApiKeyField::control), Field::ApiKey),
        ];
        let typed = fields
            .into_iter()
            .filter_map(|(field, row)| Some(TextWatch::start(row, field?, send.clone())))
            .collect();
        let provider_fields =
            ProviderFields::install(&content, view, fields.map(|(field, _)| field), mtm);
        let notes = desktop.then(|| {
            let install = |field: MeetingNoteField| {
                let send = send.clone();
                let editor = MeetingContextEditor::install(&content, view, mtm, move || {
                    let _ = send.send(Message::ContextText);
                });
                editor
                    .text
                    .setAccessibilityIdentifier(Some(&NSString::from_str(field.identifier())));
                editor
            };
            // Each one goes in right over the page, under those before it,
            // and VoiceOver reads them from the bottom up.
            let [notes, facts] = MeetingNoteField::ALL;
            let facts = install(facts);
            [install(notes), facts]
        });

        let input_state = Rc::new(PanelInputState {
            previous_frontmost: Cell::new(None),
            editor_visible: Cell::new(true),
            transcription_only: Cell::new(false),
            compact: Cell::new(false),
            actions: Cell::new(false),
            position_locked: Cell::new(false),
            drag_header: DragHeader::default(),
            drag: Cell::new(None),
            resizable: window
                .styleMask()
                .contains(objc2_app_kit::NSWindowStyleMask::Resizable),
        });
        remember_frontmost(&input_state.previous_frontmost);
        let local_monitor = LocalMonitor::install(
            &window,
            view,
            fields,
            provider_fields.clone(),
            notes.as_ref(),
            mtm,
            input_state.clone(),
            send,
        )
        .context("could not install panel input monitor")?;
        Ok(Self {
            window,
            gpui_view: Weak::new(view),
            question,
            question_session,
            accessibility,
            local_answer_endpoint,
            api_key,
            speech_model,
            searching: Cell::new(false),
            _typed: typed,
            speech_key,
            speech_route_detail,
            speech_project,
            provider_fields,
            notes,
            expanded_size,
            layout: Cell::new((1.0, MeetingLanguage::English)),
            question_waits: Cell::new(false),
            input_state,
            _local_monitor: local_monitor,
        })
    }

    pub fn show(&self) -> anyhow::Result<()> {
        show_passive(&self.window);
        ensure!(self.window.isVisible(), "the GPUI panel did not appear");
        Ok(())
    }

    /// Puts the question editor beside its button. AppKit keeps the distance
    /// to the panel's edges when the panel changes its size.
    fn place_question(&self) {
        let (scale, language) = self.layout.get();
        let (Some(content), Some(scroll)) = (
            self.window.contentView(),
            self.question.editor.enclosingScrollView(),
        ) else {
            return;
        };
        let mut editor = content.bounds();
        editor.size.width -= f64::from(question_actions(language, scale as f32)) * scale;
        let top = MARGIN + HEADER * scale + GAP;
        place_control(&scroll, editor, MARGIN, top, EDITOR_HEIGHT);
    }

    pub(super) fn set_text_scale(&self, scale: f64) {
        self.layout.set((scale, self.layout.get().1));
        self.place_question();
        let editor_font = NSFont::systemFontOfSize(14.0 * scale);
        set_editor_font(&self.question.editor, &editor_font);
        self.question.editor.fit_line();

        for note in self.notes.iter().flatten() {
            set_editor_font(&note.text, &editor_font);
        }

        // The rows around these fields say where they are.
        for field in [
            self.speech_model.as_deref(),
            self.speech_key.as_ref().map(ApiKeyField::control),
            self.speech_route_detail.as_deref(),
            self.speech_project.as_deref(),
            self.local_answer_endpoint.as_deref(),
            self.api_key.as_ref().map(ApiKeyField::control),
        ]
        .into_iter()
        .flatten()
        {
            field.setFont(Some(&editor_font));
        }
    }

    pub(super) fn set_question_session(
        &self,
        session: Option<uuid::Uuid>,
        transcription_only: bool,
        language: MeetingLanguage,
    ) {
        if self.question_session.get() != session {
            self.question
                .editor
                .setAccessibilityLabel(Some(&NSString::from_str(text(
                    language,
                    "Question draft",
                    "Черновик вопроса",
                ))));
        }
        self.question_session.set(session);
        let (scale, laid_out) = self.layout.get();
        if laid_out != language {
            self.layout.set((scale, language));
            self.place_question();
        }
        if self
            .input_state
            .transcription_only
            .replace(transcription_only)
            != transcription_only
            && transcription_only
        {
            self.set_editor_visible(false);
        }
    }

    /// What the empty question editor says, and its short form for a narrow
    /// one.
    pub(super) fn set_question_prompt(&self, [whole, short]: &[String; 2]) {
        let editor = &self.question.editor;
        let shown = editor.accessibilityPlaceholderValue();
        if shown.is_none_or(|shown| shown.to_string() != *whole) {
            editor.set_prompt(whole, short);
        }
    }

    pub(super) fn focus_reading(&self) {
        if (self.input_state.editor_visible.get() || self.input_state.transcription_only.get())
            && !self.question.editor.hasMarkedText()
        {
            if let Some(view) = self.gpui_view.load() {
                remember_frontmost(&self.input_state.previous_frontmost);
                self.window.makeKeyWindow();
                self.window.makeFirstResponder(Some(&view));
            }
        }
    }

    /// A native text of the panel is being written in.
    pub(super) fn field_has_keyboard(&self) -> bool {
        self.window
            .firstResponder()
            .is_some_and(|responder| responder.downcast::<NSTextView>().is_ok())
    }

    /// AppKit leaves the keyboard with the window when the native field that
    /// had it goes with its page. The drawn page takes it back.
    pub(super) fn return_keyboard_to_page(&self) {
        if self.input_state.actions.get() || !self.window.isKeyWindow() {
            return;
        }
        let held = self.window.firstResponder().is_some_and(|responder| {
            responder
                .downcast::<NSView>()
                .is_ok_and(|view| !view.isHiddenOrHasHiddenAncestor())
        });
        if let Some(view) = self.gpui_view.load().filter(|_| !held) {
            self.window.makeFirstResponder(Some(&view));
        }
    }

    pub fn focus_question(&self) {
        if self.input_state.transcription_only.get() {
            return;
        }
        remember_frontmost(&self.input_state.previous_frontmost);
        self.window.makeKeyWindow();
        self.window.makeFirstResponder(Some(&self.question.editor));
    }

    pub(super) fn focus_after_settings_handoff(&self, previous: Option<i32>) {
        if let Some(previous) = previous {
            self.input_state.previous_frontmost.set(Some(previous));
        }
        remember_frontmost(&self.input_state.previous_frontmost);
        self.window.makeKeyWindow();
    }

    pub(super) fn actions_open(&self) -> bool {
        self.input_state.actions.get()
    }

    pub(super) fn drag_header(&self) -> DragHeader {
        self.input_state.drag_header.clone()
    }

    pub(super) fn cancel_drag(&self) {
        self.input_state.drag.take();
    }

    pub(super) fn watch_drag(
        &self,
        cx: &gpui::AsyncApp,
        mtm: MainThreadMarker,
        send: UnboundedSender<Message>,
    ) {
        let Some(mut active) = self.input_state.drag.take() else {
            return;
        };
        // A passive panel can receive the drag while the frontmost app gets
        // modifier changes. Check only button/Option state during this gesture.
        // Mouse events remain authoritative for position and immediate cleanup.
        let state = Rc::downgrade(&self.input_state);
        let window = Weak::new(&*self.window);
        active.modifier_watch = Some(cx.spawn(async move |cx| {
            let mut released = false;
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(24))
                    .await;
                let (Some(state), Some(window)) = (state.upgrade(), window.load()) else {
                    break;
                };
                let Some(mut drag) = state.drag.take() else {
                    break;
                };
                let up = objc2_app_kit::NSEvent::pressedMouseButtons() & 1 == 0;
                if up && released {
                    // Allow one turn for a queued mouse-up before recovering
                    // from a release consumed by another application.
                    let _ = send.send(Message::PanelDragEnded);
                    break;
                }
                if !up {
                    drag.update_modifier(&window, mtm);
                }
                released = up;
                state.drag.set(Some(drag));
            }
        }));
        self.input_state.drag.set(Some(active));
    }

    pub(super) fn set_position_locked(&self, locked: bool) {
        if self.input_state.position_locked.replace(locked) != locked {
            self.cancel_drag();
            if self.input_state.resizable {
                let mut style = self.window.styleMask();
                style.set(objc2_app_kit::NSWindowStyleMask::Resizable, !locked);
                self.window.setStyleMask(style);
            }
        }
    }

    pub(super) fn begin_actions(&self) -> bool {
        let restore = self.question_has_keyboard();
        self.window.makeKeyWindow();
        self.input_state.actions.set(true);
        self.window.makeFirstResponder(None);
        self.set_editor_visible(false);
        restore
    }

    pub(super) fn end_actions(&self, editor_visible: bool, restore: bool) {
        self.input_state.actions.set(false);
        self.set_editor_visible(editor_visible);
        if self.window.isVisible() && self.window.isKeyWindow() {
            if restore && editor_visible {
                self.window.makeFirstResponder(Some(&self.question.editor));
            } else if let Some(view) = self.gpui_view.load() {
                self.window.makeFirstResponder(Some(&view));
            }
        }
    }

    pub fn set_editor_visible(&self, visible: bool) {
        let visible = visible && !self.input_state.transcription_only.get();
        self.input_state.editor_visible.set(visible);
        if let Some(scroll) = self.question.editor.enclosingScrollView() {
            self.keep_keyboard(|| scroll.setHidden(!visible));
        }
    }

    /// Hides the question while a page stands in the place of the meeting.
    pub(super) fn cover_question(&self) {
        self.question_waits.set(self.question_has_keyboard());
        self.set_editor_visible(false);
    }

    /// Shows the question again, with the keyboard if it was typed in when
    /// the page came.
    pub(super) fn uncover_question(&self) {
        self.set_editor_visible(true);
        if self.question_waits.take() && self.input_state.editor_visible.get() {
            self.window.makeFirstResponder(Some(&self.question.editor));
        }
    }

    fn question_has_keyboard(&self) -> bool {
        let question: &objc2_app_kit::NSResponder = &self.question.editor;
        self.window
            .firstResponder()
            .as_deref()
            .is_some_and(|responder| std::ptr::eq(responder, question))
    }

    /// Whether a native text input that can be seen has the keyboard. Every
    /// one of them is a text view, also the editor inside a text field.
    fn input_has_keyboard(&self) -> bool {
        self.window
            .firstResponder()
            .and_then(|responder| responder.downcast::<NSTextView>().ok())
            .is_some_and(|input| input.window().is_some() && !input.isHiddenOrHasHiddenAncestor())
    }

    /// Runs `change`. If that takes the input away that had the keyboard,
    /// the page gets it, so Tab, Return and the shortcuts go on working.
    fn keep_keyboard(&self, change: impl FnOnce()) {
        let typing = self.input_has_keyboard();
        change();
        if typing && !self.input_has_keyboard() {
            if let Some(view) = self.gpui_view.load() {
                self.window.makeFirstResponder(Some(&view));
            }
        }
    }

    pub(super) fn expanded_size(&self, compact: bool) -> [f64; 2] {
        let size = if compact {
            self.expanded_size.get()
        } else {
            self.window.frame().size
        };
        [size.width, size.height]
    }

    pub(super) fn resize_meeting(&self, compact: bool, text_size_percent: u8) {
        self.cancel_drag();
        self.input_state.compact.set(false);
        let mut frame = self.window.frame();
        let top = frame.origin.y + frame.size.height;
        let min_height = if compact {
            self.set_editor_visible(false);
            self.expanded_size.set(frame.size);
            let scale = f64::from(text_size_percent) / 100.0;
            let height = if frame.size.width < f64::from(crate::appearance::NARROW_WIDTH) * scale {
                // Three scaled control rows plus the audio readout. Leave
                // enough room for the grip and insets at every text size.
                72.0 + 113.0 * scale
            } else {
                COMPACT_HEIGHT * scale
            };
            frame.size.height = height;
            height
        } else {
            frame.size = self.expanded_size.get();
            MIN_EXPANDED_HEIGHT
        };
        frame.origin.y = top - frame.size.height;
        self.window.setMinSize(NSSize::new(MIN_WIDTH, min_height));
        self.window.setFrame_display(frame, true);
        self.input_state.compact.set(compact);
    }

    pub fn show_local_answer_endpoint(&self, visible: bool) {
        if let Some(field) = self.local_answer_endpoint.as_ref() {
            self.appear(Field::LocalEndpoint, field, visible);
            self.keep_keyboard(|| field.setHidden(!visible));
        }
    }

    /// A field that comes into sight belongs to a page that starts at its
    /// top. One that goes out of sight takes its place with it.
    fn appear(&self, row: Field, field: &NSTextField, visible: bool) {
        if !visible {
            self.provider_fields.hide(row);
        } else if field.isHidden() {
            self.provider_fields.to_top();
        }
    }

    pub fn local_answer_endpoint(&self) -> String {
        text_field_value(self.local_answer_endpoint.as_deref())
    }

    pub fn focus_local_answer_endpoint(&self) {
        self.focus_field(self.local_answer_endpoint.as_deref(), Field::LocalEndpoint);
    }

    pub fn set_local_answer_endpoint(&self, endpoint: &str, language: MeetingLanguage) {
        if let Some(field) = self.local_answer_endpoint.as_ref() {
            let label = NSString::from_str(text(
                language,
                "Local server address",
                "Адрес локального сервера",
            ));
            field.setAccessibilityLabel(Some(&label));
            field.setPlaceholderString(Some(&label));
            field.setStringValue(&NSString::from_str(endpoint));
        }
    }

    pub fn set_local_answer_editable(&self, editable: bool) {
        if let Some(field) = self.local_answer_endpoint.as_ref() {
            field.setEditable(editable);
        }
    }

    pub fn show_api_key(&self, visible: bool) {
        if let Some(field) = &self.api_key {
            self.appear(Field::ApiKey, field.control(), visible);
            self.keep_keyboard(|| field.set_visible(visible));
        }
    }

    pub fn label_api_key(&self, label: &str, placeholder: &str) {
        if let Some(field) = &self.api_key {
            field.set_labels(label, placeholder);
        }
    }

    pub fn focus_api_key(&self) {
        self.focus_field(
            self.api_key.as_ref().map(ApiKeyField::control),
            Field::ApiKey,
        );
    }

    pub fn read_and_clear_api_key(&self) -> String {
        self.api_key
            .as_ref()
            .map(ApiKeyField::read_and_clear)
            .unwrap_or_default()
    }

    pub fn set_speech_model(&self, model: &str, language: MeetingLanguage, aws: bool) {
        if let Some(field) = &self.speech_model {
            let label = if aws {
                text(language, "AWS language model", "Языковая модель AWS")
            } else {
                text(language, "Exact model ID", "Точный ID модели")
            };
            set_text_field(field, model, label, label);
        }
    }

    pub fn speech_model(&self) -> String {
        text_field_value(self.speech_model.as_deref())
    }

    /// Shows the field over a list of models, or takes it away once the list
    /// is gone. The editors that always have the field are left alone.
    pub fn show_model_search(&self, search: Option<ModelSearch>) {
        let Some(field) = &self.speech_model else {
            return;
        };
        match search {
            Some(search) => {
                if !self.searching.replace(true) {
                    set_text_field(field, &search.typed, search.label, search.label);
                }
                if field.isHidden() || field.isEditable() != search.editable {
                    self.keep_keyboard(|| show_text_field(field, true, search.editable));
                }
            }
            None if self.searching.replace(false) => {
                self.provider_fields.hide(Field::Model);
                self.keep_keyboard(|| field.setHidden(true));
                field.abortEditing();
                field.setStringValue(ns_string!(""));
            }
            None => {}
        }
    }

    pub fn focus_speech_model(&self) {
        self.focus_field(self.speech_model.as_deref(), Field::Model);
    }

    pub fn focus_speech_key(&self) {
        self.focus_field(
            self.speech_key.as_ref().map(ApiKeyField::control),
            Field::Key,
        );
    }

    pub fn set_speech_key_label(&self, label: &str, placeholder: &str) {
        if let Some(field) = &self.speech_key {
            field.set_labels(label, placeholder);
        }
    }

    pub fn read_and_clear_speech_key(&self) -> String {
        self.speech_key
            .as_ref()
            .map(ApiKeyField::read_and_clear)
            .unwrap_or_default()
    }

    pub fn has_speech_key_input(&self) -> bool {
        self.speech_key.as_ref().is_some_and(ApiKeyField::has_input)
    }

    pub fn clear_speech_key(&self) {
        if let Some(field) = &self.speech_key {
            self.keep_keyboard(|| field.set_visible(false));
        }
    }

    pub fn show_speech_fields(&self, show_model: bool, show_key: bool, editable: bool) {
        if !show_model && !show_key {
            self.provider_fields.reset();
        }
        self.keep_keyboard(|| {
            if let Some(field) = &self.speech_model {
                show_text_field(field, show_model, editable);
            }
            if let Some(field) = &self.speech_key {
                field.set_visible(show_key && editable);
            }
        });
    }

    pub fn set_speech_route_detail(&self, value: &str, label: &str, placeholder: &str) {
        if let Some(field) = &self.speech_route_detail {
            set_text_field(field, value, label, placeholder);
        }
    }

    pub fn speech_route_detail(&self) -> String {
        text_field_value(self.speech_route_detail.as_deref())
    }

    pub fn focus_speech_route_detail(&self) {
        self.focus_field(self.speech_route_detail.as_deref(), Field::Route);
    }

    pub fn show_speech_route_detail(&self, visible: bool, editable: bool) {
        if let Some(field) = &self.speech_route_detail {
            self.keep_keyboard(|| show_text_field(field, visible, editable));
        }
    }

    pub fn set_speech_project(&self, value: &str, label: &str, placeholder: &str) {
        if let Some(field) = &self.speech_project {
            set_text_field(field, value, label, placeholder);
        }
    }

    pub fn speech_project(&self) -> String {
        text_field_value(self.speech_project.as_deref())
    }

    pub fn focus_speech_project(&self) {
        self.focus_field(self.speech_project.as_deref(), Field::Project);
    }

    pub fn show_speech_project(&self, visible: bool, editable: bool) {
        if let Some(field) = &self.speech_project {
            self.keep_keyboard(|| show_text_field(field, visible, editable));
        }
    }

    /// Empties the shared text fields once their editor is closed. Until then
    /// a hidden field keeps its text: its page comes back after a question, a
    /// test or a step to choose something.
    pub fn forget_speech_text(&self) {
        for field in [
            &self.speech_model,
            &self.speech_route_detail,
            &self.speech_project,
        ]
        .into_iter()
        .flatten()
        {
            field.abortEditing();
            field.setStringValue(ns_string!(""));
        }
    }

    fn focus_field(&self, field: Option<&NSTextField>, row: Field) {
        if field.is_some_and(|field| !field.isHidden() && field.isEditable()) {
            self.window.makeKeyWindow();
            self.provider_fields.focus(row);
        }
    }

    pub fn hide(&self) -> anyhow::Result<()> {
        self.input_state.compact.set(false);
        if let Some(accessibility) = &self.accessibility {
            accessibility.clear();
        }
        self.show_api_key(false);
        self.show_speech_fields(false, false, false);
        self.show_speech_route_detail(false, false);
        self.show_speech_project(false, false);
        self.forget_speech_text();
        self.hide_notes();
        self.conceal()
    }

    /// Order out without erasing the compact layout or the current edit.
    pub fn conceal(&self) -> anyhow::Result<()> {
        self.cancel_drag();
        // A key that was typed is never kept where nobody sees it.
        for key in [&self.api_key, &self.speech_key].into_iter().flatten() {
            key.clear();
        }
        let own_pid = std::process::id() as i32;
        let before = frontmost_app_pid();
        let previous = self.input_state.previous_frontmost.get();
        let held_focus =
            before == Some(own_pid) || (self.window.isKeyWindow() && before == previous);
        self.window
            .setAnimationBehavior(NSWindowAnimationBehavior::None);
        self.window.orderOut(None);
        ensure!(
            !self.window.isVisible(),
            "the GPUI panel remained visible after Hide"
        );

        // A non-activating panel normally yields keyboard focus when ordered out.
        // Restore explicitly only if Freely still owns activation after that step.
        if let Some(previous) = previous {
            if held_focus && frontmost_app_pid() == Some(own_pid) {
                restore_frontmost_app(previous);
            }
        }
        Ok(())
    }
}

impl NotesHost for NativePanel {
    fn show_notes(&self, notes: &MeetingStartContext, language: MeetingLanguage) {
        for (field, editor) in self.note_editors() {
            editor.show(
                field.content(notes),
                field.label(language),
                MeetingStartContext::MAX_FIELD_BYTES,
                false,
            );
        }
        self.focus_note(MeetingNoteField::Notes);
    }

    fn hide_notes(&self) {
        self.keep_keyboard(|| {
            for (_, editor) in self.note_editors() {
                editor.hide();
            }
        });
    }

    fn notes(&self) -> MeetingStartContext {
        let mut notes = MeetingStartContext::default();
        for (field, editor) in self.note_editors() {
            field.replace(&mut notes, editor.text.string().to_string());
        }
        notes
    }

    fn composing_notes(&self) -> bool {
        self.note_editors().any(|(_, editor)| editor.composing())
    }

    fn focus_note(&self, field: MeetingNoteField) {
        if let Some((_, editor)) = self.note_editors().find(|(at, _)| *at == field) {
            editor.focus();
        }
    }
}

impl NativePanel {
    fn note_editors(&self) -> impl Iterator<Item = (MeetingNoteField, &MeetingContextEditor)> {
        MeetingNoteField::ALL
            .into_iter()
            .zip(self.notes.iter().flatten())
    }

    /// The places of the notes and the facts, for the page that draws them.
    pub(super) fn note_slots(&self) -> Option<[InstructionsSlot; 2]> {
        self.notes
            .as_ref()
            .map(|notes| notes.each_ref().map(MeetingContextEditor::slot))
    }
}

fn set_text_field(field: &NSTextField, value: &str, label: &str, placeholder: &str) {
    field.abortEditing();
    field.setAccessibilityLabel(Some(&NSString::from_str(label)));
    field.setPlaceholderString(Some(&NSString::from_str(placeholder)));
    field.setStringValue(&NSString::from_str(value));
}

fn text_field_value(field: Option<&NSTextField>) -> String {
    field.map_or_else(String::new, |field| text_of(field).to_string())
}

fn show_text_field(field: &NSTextField, visible: bool, editable: bool) {
    if (!visible || !editable) && field.currentEditor().is_some() {
        // Ending an edit drops what was typed in it, so that is put back.
        let typed = text_field_value(Some(field));
        field.abortEditing();
        field.setStringValue(&NSString::from_str(&typed));
    }
    field.setEditable(editable);
    let ink = if editable {
        NSColor::labelColor()
    } else {
        NSColor::secondaryLabelColor()
    };
    field.setTextColor(Some(&ink));
    field.setHidden(!visible);
}

fn remember_frontmost(previous: &Cell<Option<i32>>) {
    if let Some(pid) = frontmost_app_pid().filter(|pid| *pid != std::process::id() as i32) {
        previous.set(Some(pid));
    }
}

fn place_control(view: &NSView, bounds: NSRect, left: f64, top: f64, height: f64) {
    view.setFrame(NSRect::new(
        NSPoint::new(
            bounds.origin.x + left,
            bounds.origin.y + bounds.size.height - top - height,
        ),
        NSSize::new((bounds.size.width - left - MARGIN).max(0.0), height),
    ));
}

fn set_editor_font(editor: &NSTextView, font: &NSFont) {
    let selection = editor.selectedRange();
    let viewport = editor.enclosingScrollView().map(|scroll| {
        let origin = scroll.contentView().bounds().origin;
        (scroll, origin)
    });
    editor.setFont(Some(font));
    if editor.selectedRange() != selection {
        editor.setSelectedRange(selection);
    }
    if let Some((scroll, origin)) = viewport {
        scroll.layoutSubtreeIfNeeded();
        let clip = scroll.contentView();
        let bounds = NSRect::new(origin, clip.bounds().size);
        clip.scrollToPoint(clip.constrainBoundsRect(bounds).origin);
        scroll.reflectScrolledClipView(&clip);
    }
}

fn install_text_field(mtm: MainThreadMarker) -> Retained<NSTextField> {
    let field = NSTextField::textFieldWithString(ns_string!(""), mtm);
    field.setHidden(true);
    field
}
