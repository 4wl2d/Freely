use super::{Message, EDITOR_HEIGHT};
#[path = "meeting_accessibility.rs"]
pub(super) mod meeting_accessibility;
#[path = "meeting_context_editor.rs"]
pub(super) mod meeting_context_editor;

use crate::api_key_field::ApiKeyField;
use crate::appearance::{HEADER_HEIGHT, PANEL_GAP, PANEL_INSET};
use crate::local_answers::{ENDPOINT_FIELD_HEIGHT, ENDPOINT_LABEL_WIDTH, PROFILE_ROW_HEIGHT};
use crate::preparation::text;
use anyhow::{bail, ensure, Context as _};
use block2::RcBlock;
use freely_desktop::macos_question_input::QuestionInput;
use freely_mac_host::protocol::{MeetingLanguage, ShellAction};
use freely_platform_mac::panel::{
    configure_floating_panel, frontmost_app_pid, restore_frontmost_app, show_passive, PhysicalKey,
};
use gpui::Window;
use meeting_accessibility::MeetingAccessibility;
use meeting_context_editor::{
    MeetingContextEditor, INSTRUCTIONS_HEIGHT, INSTRUCTIONS_LABEL_HEIGHT,
};
use objc2::rc::{Retained, Weak};
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSAccessibility, NSAutoresizingMaskOptions, NSColor, NSEvent, NSEventMask,
    NSEventModifierFlags, NSEventType, NSFont, NSTextField, NSTextInputClient, NSTextView, NSView,
    NSWindow, NSWindowAnimationBehavior, NSWindowOrderingMode,
};
use objc2_foundation::{ns_string, MainThreadMarker, NSPoint, NSRect, NSSize, NSString};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::Cell;
use std::ptr::NonNull;
use std::rc::Rc;
use tokio::sync::mpsc::UnboundedSender;

const MARGIN: f64 = PANEL_INSET as f64;
const GAP: f64 = PANEL_GAP as f64;
const HEADER: f64 = HEADER_HEIGHT as f64;
const EDITOR_TOP: f64 = MARGIN + HEADER + GAP;
const ENDPOINT_TOP: f64 = EDITOR_TOP + PROFILE_ROW_HEIGHT as f64 + GAP;
const SPEECH_KEY_TOP: f64 = ENDPOINT_TOP + ENDPOINT_FIELD_HEIGHT as f64 + GAP;
const SPEECH_ROUTE_DETAIL_TOP: f64 = SPEECH_KEY_TOP + ENDPOINT_FIELD_HEIGHT as f64 + GAP;
const SPEECH_PROJECT_TOP: f64 = SPEECH_ROUTE_DETAIL_TOP + ENDPOINT_FIELD_HEIGHT as f64 + GAP;
const CONTEXT_INSTRUCTIONS_TOP: f64 = ENDPOINT_TOP + INSTRUCTIONS_LABEL_HEIGHT as f64 + GAP;
const TAB_KEY: u16 = 48;
const MIN_WIDTH: f64 = 520.0;
const MIN_EXPANDED_HEIGHT: f64 = 360.0;
const COMPACT_HEIGHT: f64 = 128.0;
pub(super) const COMPACT_DRAG_HEIGHT: f32 = 16.0;

pub(crate) trait InstructionsHost {
    fn show_meeting_instructions(&self, instructions: &str, label: &str);
    fn hide_meeting_instructions(&self);
    fn meeting_instructions(&self) -> Option<String>;
    fn set_meeting_instructions_editable(&self, editable: bool);
    fn focus_meeting_instructions(&self);
}

struct PanelInputState {
    editor_visible: Cell<bool>,
    compact: Cell<bool>,
}

pub struct NativePanel {
    pub window: Retained<NSWindow>,
    pub question: QuestionInput,
    pub(super) accessibility: Option<Retained<MeetingAccessibility>>,
    local_answer_endpoint: Option<Retained<NSTextField>>,
    api_key: Option<ApiKeyField>,
    speech_model: Option<Retained<NSTextField>>,
    speech_key: Option<ApiKeyField>,
    speech_route_detail: Option<Retained<NSTextField>>,
    speech_project: Option<Retained<NSTextField>>,
    meeting_context_editor: Option<MeetingContextEditor>,
    expanded_size: Cell<NSSize>,
    input_state: Rc<PanelInputState>,
    previous_frontmost: Rc<Cell<Option<i32>>>,
    local_monitor: Retained<AnyObject>,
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
        window.setTitle(ns_string!("Freely"));
        window.setMinSize(NSSize::new(MIN_WIDTH, MIN_EXPANDED_HEIGHT));
        let expanded_size = Cell::new(window.frame().size);
        let submit = send.clone();
        let question = QuestionInput::install(
            &content,
            view,
            mtm,
            NSSize::new(MARGIN, EDITOR_TOP),
            EDITOR_HEIGHT,
            move |question| {
                let _ = submit.send(Message::Action(ShellAction::Ask { question }));
            },
        );
        let text_color = NSColor::labelColor();
        question.editor.setTextColor(Some(&text_color));
        question.editor.setInsertionPointColor(Some(&text_color));
        let accessibility =
            desktop.then(|| MeetingAccessibility::install(&content, view, mtm, send.clone()));
        let local_answer_endpoint =
            desktop.then(|| install_text_field(&content, view, mtm, ENDPOINT_TOP));
        let api_key = desktop.then(|| {
            ApiKeyField::install(
                &content,
                view,
                mtm,
                NSPoint::new(MARGIN + ENDPOINT_LABEL_WIDTH as f64, ENDPOINT_TOP),
                MARGIN,
                ENDPOINT_FIELD_HEIGHT as f64,
            )
        });
        let speech_model = desktop.then(|| {
            let field = install_text_field(&content, view, mtm, ENDPOINT_TOP);
            field.setUsesSingleLineMode(true);
            field
        });
        let speech_key = desktop.then(|| {
            ApiKeyField::install(
                &content,
                view,
                mtm,
                NSPoint::new(MARGIN + ENDPOINT_LABEL_WIDTH as f64, SPEECH_KEY_TOP),
                MARGIN,
                ENDPOINT_FIELD_HEIGHT as f64,
            )
        });
        let speech_route_detail = desktop.then(|| {
            let field = install_text_field(&content, view, mtm, SPEECH_ROUTE_DETAIL_TOP);
            field.setUsesSingleLineMode(true);
            field
        });
        let speech_project = desktop.then(|| {
            let field = install_text_field(&content, view, mtm, SPEECH_PROJECT_TOP);
            field.setUsesSingleLineMode(true);
            field
        });
        let meeting_context_editor = desktop.then(|| {
            MeetingContextEditor::install(
                &content,
                view,
                mtm,
                NSSize::new(MARGIN, CONTEXT_INSTRUCTIONS_TOP),
            )
        });

        let previous_frontmost = Rc::new(Cell::new(None));
        let input_state = Rc::new(PanelInputState {
            editor_visible: Cell::new(true),
            compact: Cell::new(false),
        });
        remember_frontmost(&previous_frontmost);
        let local_monitor = install_local_monitor(
            &window,
            view,
            [
                (local_answer_endpoint.as_deref(), false),
                (api_key.as_ref().map(ApiKeyField::control), true),
                (speech_model.as_deref(), false),
                (speech_key.as_ref().map(ApiKeyField::control), true),
                (speech_route_detail.as_deref(), false),
                (speech_project.as_deref(), false),
            ],
            meeting_context_editor.as_ref(),
            mtm,
            previous_frontmost.clone(),
            input_state.clone(),
            send,
        )
        .context("could not install panel input monitor")?;
        Ok(Self {
            window,
            question,
            accessibility,
            local_answer_endpoint,
            api_key,
            speech_model,
            speech_key,
            speech_route_detail,
            speech_project,
            meeting_context_editor,
            expanded_size,
            input_state,
            previous_frontmost,
            local_monitor,
        })
    }

    pub fn show(&self) -> anyhow::Result<()> {
        show_passive(&self.window);
        ensure!(self.window.isVisible(), "the GPUI panel did not appear");
        Ok(())
    }

    pub(super) fn set_text_scale(&self, scale: f64) {
        let Some(content) = self.window.contentView() else {
            return;
        };
        let bounds = content.bounds();
        let editor_top = MARGIN + HEADER * scale + GAP;
        let editor_font = NSFont::systemFontOfSize(14.0 * scale);
        if let Some(scroll) = self.question.editor.enclosingScrollView() {
            place_control(&scroll, bounds, MARGIN, editor_top, EDITOR_HEIGHT);
        }
        set_editor_font(&self.question.editor, &editor_font);

        let endpoint_top = editor_top + f64::from(PROFILE_ROW_HEIGHT) * scale + GAP;
        if let Some(context) = &self.meeting_context_editor {
            let top = endpoint_top + f64::from(INSTRUCTIONS_LABEL_HEIGHT) * scale + GAP;
            place_control(
                &context.scroll,
                bounds,
                MARGIN,
                top,
                f64::from(INSTRUCTIONS_HEIGHT),
            );
            set_editor_font(&context.text, &editor_font);
        }

        let field_font = NSFont::systemFontOfSize(NSFont::systemFontSize() * scale);
        let field_height = f64::from(ENDPOINT_FIELD_HEIGHT) * scale;
        let field_step = field_height + GAP;
        let left = MARGIN + f64::from(ENDPOINT_LABEL_WIDTH) * scale;
        let fields = [
            (self.local_answer_endpoint.as_deref(), 0.0),
            (self.api_key.as_ref().map(ApiKeyField::control), 0.0),
            (self.speech_model.as_deref(), 0.0),
            (self.speech_key.as_ref().map(ApiKeyField::control), 1.0),
            (self.speech_route_detail.as_deref(), 2.0),
            (self.speech_project.as_deref(), 3.0),
        ];
        for (field, row) in fields {
            if let Some(field) = field {
                place_control(
                    field,
                    bounds,
                    left,
                    endpoint_top + row * field_step,
                    field_height,
                );
                field.setFont(Some(&field_font));
            }
        }
    }

    pub fn focus_question(&self) {
        remember_frontmost(&self.previous_frontmost);
        self.window.makeKeyWindow();
        self.window.makeFirstResponder(Some(&self.question.editor));
    }

    pub(super) fn focus_after_settings_handoff(&self, previous: Option<i32>) {
        if let Some(previous) = previous {
            self.previous_frontmost.set(Some(previous));
        }
        remember_frontmost(&self.previous_frontmost);
        self.window.makeKeyWindow();
    }

    pub fn set_editor_visible(&self, visible: bool) {
        self.input_state.editor_visible.set(visible);
        if let Some(scroll) = self.question.editor.enclosingScrollView() {
            scroll.setHidden(!visible);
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
        self.input_state.compact.set(false);
        let mut frame = self.window.frame();
        let top = frame.origin.y + frame.size.height;
        let min_height = if compact {
            let question: &objc2_app_kit::NSResponder = &self.question.editor;
            if self.window.isKeyWindow()
                && self
                    .window
                    .firstResponder()
                    .as_deref()
                    .is_some_and(|responder| std::ptr::eq(responder, question))
            {
                self.window.makeFirstResponder(None);
            }
            self.set_editor_visible(false);
            self.expanded_size.set(frame.size);
            let height = COMPACT_HEIGHT * f64::from(text_size_percent) / 100.0;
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
            field.setHidden(!visible);
        }
    }

    pub fn local_answer_endpoint(&self) -> String {
        self.local_answer_endpoint
            .as_ref()
            .map(|field| {
                field.currentEditor().map_or_else(
                    || field.stringValue().to_string(),
                    |editor| editor.string().to_string(),
                )
            })
            .unwrap_or_default()
    }

    pub fn focus_local_answer_endpoint(&self) {
        if let Some(field) = self.local_answer_endpoint.as_ref() {
            self.window.makeKeyWindow();
            self.window.makeFirstResponder(Some(field));
        }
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
            field.set_visible(visible);
        }
    }

    pub fn label_api_key(&self, label: &str, placeholder: &str) {
        if let Some(field) = &self.api_key {
            field.set_labels(label, placeholder);
        }
    }

    pub fn focus_api_key(&self) {
        if let Some(field) = &self.api_key {
            field.focus();
        }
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

    pub fn focus_speech_model(&self) {
        self.focus_speech_field(self.speech_model.as_deref());
    }

    pub fn focus_speech_key(&self) {
        if let Some(field) = self
            .speech_key
            .as_ref()
            .filter(|field| !field.control().isHidden() && field.control().isEditable())
        {
            field.focus();
        }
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
        self.speech_key.as_ref().is_some_and(|key| {
            let field = key.control();
            !field.isHidden()
                && field.currentEditor().map_or_else(
                    || field.stringValue().length() > 0,
                    |editor| editor.string().length() > 0,
                )
        })
    }

    pub fn clear_speech_key(&self) {
        if let Some(field) = &self.speech_key {
            field.set_visible(false);
        }
    }

    pub fn show_speech_fields(&self, show_model: bool, show_key: bool, editable: bool) {
        if let Some(field) = &self.speech_model {
            show_text_field(field, show_model, editable);
        }
        if let Some(field) = &self.speech_key {
            field.set_visible(show_key && editable);
        }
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
        self.focus_speech_field(self.speech_route_detail.as_deref());
    }

    pub fn show_speech_route_detail(&self, visible: bool, editable: bool) {
        if let Some(field) = &self.speech_route_detail {
            show_text_field(field, visible, editable);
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
        self.focus_speech_field(self.speech_project.as_deref());
    }

    pub fn show_speech_project(&self, visible: bool, editable: bool) {
        if let Some(field) = &self.speech_project {
            show_text_field(field, visible, editable);
        }
    }

    fn focus_speech_field(&self, field: Option<&NSTextField>) {
        if let Some(field) = field.filter(|field| !field.isHidden() && field.isEditable()) {
            self.window.makeKeyWindow();
            self.window.makeFirstResponder(Some(field));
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
        self.hide_meeting_instructions();
        let own_pid = std::process::id() as i32;
        let before = frontmost_app_pid();
        let previous = self.previous_frontmost.get();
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

impl InstructionsHost for NativePanel {
    fn show_meeting_instructions(&self, instructions: &str, label: &str) {
        if let Some(editor) = &self.meeting_context_editor {
            editor
                .text
                .setTextColor(self.question.editor.textColor().as_deref());
            editor
                .text
                .setInsertionPointColor(Some(&self.question.editor.insertionPointColor()));
            editor.show(instructions, label);
        }
    }

    fn hide_meeting_instructions(&self) {
        if let Some(editor) = &self.meeting_context_editor {
            editor.hide();
        }
    }

    fn meeting_instructions(&self) -> Option<String> {
        let editor = self.meeting_context_editor.as_ref()?;
        (!editor.scroll.isHidden() && !editor.text.hasMarkedText())
            .then(|| editor.text.string().to_string())
    }

    fn set_meeting_instructions_editable(&self, editable: bool) {
        if let Some(editor) = &self.meeting_context_editor {
            editor.text.setEditable(editable);
        }
    }

    fn focus_meeting_instructions(&self) {
        if let Some(editor) = &self.meeting_context_editor {
            editor.focus(&self.window);
        }
    }
}

impl Drop for NativePanel {
    fn drop(&mut self) {
        // The token is from addLocalMonitorForEventsMatchingMask:handler:.
        unsafe { NSEvent::removeMonitor(&self.local_monitor) };
    }
}

fn set_text_field(field: &NSTextField, value: &str, label: &str, placeholder: &str) {
    field.abortEditing();
    field.setAccessibilityLabel(Some(&NSString::from_str(label)));
    field.setPlaceholderString(Some(&NSString::from_str(placeholder)));
    field.setStringValue(&NSString::from_str(value));
}

fn text_field_value(field: Option<&NSTextField>) -> String {
    field.map_or_else(String::new, |field| {
        field.currentEditor().map_or_else(
            || field.stringValue().to_string(),
            |editor| editor.string().to_string(),
        )
    })
}

fn show_text_field(field: &NSTextField, visible: bool, editable: bool) {
    if !visible || !editable {
        field.abortEditing();
    }
    if !visible {
        field.setStringValue(ns_string!(""));
    }
    field.setEditable(editable);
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

fn install_text_field(
    content: &NSView,
    gpui_view: &NSView,
    mtm: MainThreadMarker,
    top: f64,
) -> Retained<NSTextField> {
    let endpoint = NSTextField::textFieldWithString(ns_string!(""), mtm);
    let bounds = content.bounds();
    let height = ENDPOINT_FIELD_HEIGHT as f64;
    let x = MARGIN + ENDPOINT_LABEL_WIDTH as f64;
    endpoint.setFrame(NSRect::new(
        NSPoint::new(x, bounds.size.height - top - height),
        NSSize::new((bounds.size.width - x - MARGIN).max(0.0), height),
    ));
    endpoint.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewMinYMargin,
    );
    endpoint.setHidden(true);
    content.addSubview_positioned_relativeTo(
        &endpoint,
        NSWindowOrderingMode::Above,
        Some(gpui_view),
    );
    endpoint
}

fn compact_drag_hit(bounds: NSRect, point: NSPoint, flipped: bool) -> bool {
    let x = point.x - bounds.origin.x;
    let y = point.y - bounds.origin.y;
    let top = if flipped { y } else { bounds.size.height - y };
    (MARGIN..bounds.size.width - MARGIN).contains(&x)
        && (MARGIN..MARGIN + f64::from(COMPACT_DRAG_HEIGHT)).contains(&top)
}

fn install_local_monitor(
    window: &NSWindow,
    gpui_view: &NSView,
    fields: [(Option<&NSTextField>, bool); 6],
    meeting_context_editor: Option<&MeetingContextEditor>,
    mtm: MainThreadMarker,
    previous_frontmost: Rc<Cell<Option<i32>>>,
    input_state: Rc<PanelInputState>,
    send: UnboundedSender<Message>,
) -> Option<Retained<AnyObject>> {
    let window = Weak::new(window);
    let gpui_view = Weak::new(gpui_view);
    let fields = fields.map(|(field, secure)| (field.map(Weak::new), secure));
    let meeting_context_editor =
        meeting_context_editor.map(|editor| (Weak::new(&*editor.scroll), Weak::new(&*editor.text)));
    let callback = RcBlock::new(move |event: NonNull<NSEvent>| {
        // AppKit delivers a live NSEvent on the main thread.
        let native = unsafe { event.as_ref() };
        let Some(window) = window.load().filter(|window| {
            native
                .window(mtm)
                .is_some_and(|target| Retained::as_ptr(&target) == Retained::as_ptr(window))
        }) else {
            return event.as_ptr();
        };
        if native.r#type() == NSEventType::LeftMouseDown {
            if input_state.compact.get()
                && window.isVisible()
                && window.contentView().is_some_and(|content| {
                    compact_drag_hit(
                        content.bounds(),
                        content.convertPoint_fromView(native.locationInWindow(), None),
                        content.isFlipped(),
                    )
                })
            {
                // WindowServer handles the drag after the original mouse-down.
                let origin = window.frame().origin;
                let _ = send.send(Message::CompactDragStarted([origin.x, origin.y]));
                window.performWindowDragWithEvent(native);
                return std::ptr::null_mut();
            }
            remember_frontmost(&previous_frontmost);
            if !input_state.editor_visible.get() {
                let field = fields
                    .iter()
                    .filter_map(|(field, _)| field.as_ref().and_then(Weak::load))
                    .find(|field| {
                        if field.isHidden() || !field.isEditable() {
                            return false;
                        }
                        let point = field.convertPoint_fromView(native.locationInWindow(), None);
                        let size = field.bounds().size;
                        point.x >= 0.0
                            && point.x < size.width
                            && point.y >= 0.0
                            && point.y < size.height
                    });
                window.makeKeyWindow();
                if let Some(field) = field {
                    window.makeFirstResponder(Some(&field));
                } else if let Some(editor) =
                    meeting_context_editor.as_ref().and_then(|(scroll, text)| {
                        let scroll = scroll.load().filter(|scroll| !scroll.isHidden())?;
                        let clip = scroll.contentView();
                        let point = clip.convertPoint_fromView(native.locationInWindow(), None);
                        let bounds = clip.bounds();
                        let within = point.x >= bounds.origin.x
                            && point.x < bounds.origin.x + bounds.size.width
                            && point.y >= bounds.origin.y
                            && point.y < bounds.origin.y + bounds.size.height;
                        within
                            .then(|| text.load())
                            .flatten()
                            .filter(|text| text.isEditable())
                    })
                {
                    window.makeFirstResponder(Some(&editor));
                } else if let Some(gpui_view) = gpui_view.load() {
                    window.makeFirstResponder(Some(&gpui_view));
                }
            }
            return event.as_ptr();
        }
        let modifiers = native.modifierFlags()
            & (NSEventModifierFlags::Command
                | NSEventModifierFlags::Control
                | NSEventModifierFlags::Option
                | NSEventModifierFlags::Shift);
        let key = PhysicalKey::from_macos_keycode(native.keyCode());
        let editor = window
            .firstResponder()
            .and_then(|responder| responder.downcast::<NSTextView>().ok());
        let composing = editor.as_ref().is_some_and(|editor| editor.hasMarkedText());
        if !composing
            && native.keyCode() == TAB_KEY
            && (modifiers.is_empty() || modifiers == NSEventModifierFlags::Shift)
            && editor.as_ref().is_some_and(|editor| {
                meeting_context_editor
                    .as_ref()
                    .and_then(|(_, text)| text.load())
                    .is_some_and(|text| Retained::as_ptr(&text) == Retained::as_ptr(editor))
            })
        {
            if let Some(gpui_view) = gpui_view.load() {
                window.makeFirstResponder(Some(&gpui_view));
                if !native.isARepeat() {
                    let _ = send.send(Message::MeetingContext(
                        crate::view::meeting_context::Action::EditorTab {
                            backwards: modifiers == NSEventModifierFlags::Shift,
                        },
                    ));
                }
                return std::ptr::null_mut();
            }
        }
        if modifiers == NSEventModifierFlags::Command && !composing {
            if let Some(editor) = editor.as_ref() {
                if matches!(key, Some(PhysicalKey::C | PhysicalKey::X))
                    && fields
                        .iter()
                        .filter(|(_, secure)| *secure)
                        .filter_map(|(field, _)| field.as_ref().and_then(Weak::load))
                        .filter_map(|field| field.currentEditor())
                        .any(|field_editor| {
                            Retained::as_ptr(&field_editor).cast::<()>()
                                == Retained::as_ptr(editor).cast::<()>()
                        })
                {
                    return std::ptr::null_mut();
                }
                if edit_shortcut(editor, key) {
                    return std::ptr::null_mut();
                }
            }
        }
        let escape_for_panel = modifiers.is_empty() && !composing;
        match key {
            Some(PhysicalKey::W) if modifiers == NSEventModifierFlags::Command => {}
            Some(PhysicalKey::Escape) if escape_for_panel => {}
            _ => return event.as_ptr(),
        }
        if !native.isARepeat() {
            let _ = send.send(Message::Action(ShellAction::Hide));
        }
        std::ptr::null_mut()
    });
    // Return the same live pointer to continue delivery, or null to consume it.
    unsafe {
        NSEvent::addLocalMonitorForEventsMatchingMask_handler(
            NSEventMask::KeyDown | NSEventMask::LeftMouseDown,
            &callback,
        )
    }
}

pub(crate) fn edit_shortcut(editor: &NSTextView, key: Option<PhysicalKey>) -> bool {
    // The floating panel never owns the app's Edit menu. Route the explicit
    // shortcut directly to its current AppKit text responder.
    unsafe {
        match key {
            Some(PhysicalKey::A) => editor.selectAll(None),
            Some(PhysicalKey::C) => editor.copy(None),
            Some(PhysicalKey::V) if editor.isEditable() => editor.paste(None),
            Some(PhysicalKey::X) if editor.isEditable() => editor.cut(None),
            _ => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_drag_region_stays_within_the_top_grip_for_both_view_coordinates() {
        let bounds = NSRect::new(NSPoint::new(4.0, 7.0), NSSize::new(520.0, 128.0));
        assert!(compact_drag_hit(bounds, NSPoint::new(200.0, 29.0), true));
        assert!(compact_drag_hit(bounds, NSPoint::new(200.0, 113.0), false));
        assert!(!compact_drag_hit(bounds, NSPoint::new(200.0, 53.0), true));
        assert!(!compact_drag_hit(bounds, NSPoint::new(200.0, 89.0), false));
        assert!(!compact_drag_hit(bounds, NSPoint::new(9.0, 29.0), true));
    }
}
