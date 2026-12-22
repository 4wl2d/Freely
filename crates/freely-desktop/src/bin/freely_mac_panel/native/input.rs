//! AppKit routes a local event through this monitor before the active
//! responder or GPUI. Return true only when the panel consumed the event.
use super::{
    meeting_context_editor::{ContextText, MeetingContextEditor},
    provider_fields::{Field, ProviderFields},
    remember_frontmost, DragHeader, PanelDrag, PanelInputState, COMPACT_DRAG_HEIGHT, MARGIN,
    RESIZE_EDGE,
};
use crate::view::meeting_context::{Action, MeetingNoteField};
use crate::Message;
use block2::RcBlock;
use freely_desktop::action_menu::Input;
use freely_mac_host::protocol::ShellAction;
use freely_platform_mac::panel::PhysicalKey;
use objc2::rc::{Retained, Weak};
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSEvent, NSEventMask, NSEventModifierFlags, NSEventType, NSTextField, NSTextInputClient,
    NSTextView, NSView, NSWindow,
};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect};
use std::cell::Cell;
use std::ptr::NonNull;
use std::rc::Rc;
use tokio::sync::mpsc::UnboundedSender;

const TAB_KEY: u16 = 48;

/// The registration token and its removal live together. AppKit retains the
/// callback, so everything that points from it to the view hierarchy is weak.
pub(super) struct LocalMonitor(Retained<AnyObject>);

impl Drop for LocalMonitor {
    fn drop(&mut self) {
        // SAFETY: the token is supplied by addLocalMonitorForEventsMatchingMask.
        unsafe { NSEvent::removeMonitor(&self.0) };
    }
}

struct EventRouter {
    window: Weak<NSWindow>,
    gpui_view: Weak<NSView>,
    fields: Vec<(Weak<NSTextField>, Field)>,
    places: ProviderFields,
    /// The meeting's notes, then its facts.
    notes: Vec<Weak<ContextText>>,
    state: Rc<PanelInputState>,
    send: UnboundedSender<Message>,
    menu_key_up: Cell<Option<u16>>,
}

impl LocalMonitor {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn install(
        window: &NSWindow,
        gpui_view: &NSView,
        fields: [(Option<&NSTextField>, Field); Field::COUNT],
        places: ProviderFields,
        notes: Option<&[MeetingContextEditor; 2]>,
        mtm: MainThreadMarker,
        state: Rc<PanelInputState>,
        send: UnboundedSender<Message>,
    ) -> Option<Self> {
        let router = EventRouter {
            window: Weak::new(window),
            gpui_view: Weak::new(gpui_view),
            fields: fields
                .into_iter()
                .filter_map(|(field, role)| Some((Weak::new(field?), role)))
                .collect(),
            places,
            notes: notes
                .into_iter()
                .flatten()
                .map(|editor| Weak::from_retained(&editor.text))
                .collect(),
            state,
            send,
            menu_key_up: Cell::new(None),
        };
        let callback = RcBlock::new(move |event: NonNull<NSEvent>| {
            // SAFETY: AppKit delivers a live NSEvent on the main thread.
            let native = unsafe { event.as_ref() };
            if router.consume(native, mtm) {
                std::ptr::null_mut()
            } else {
                event.as_ptr()
            }
        });
        // SAFETY: the callback returns the original live pointer or null.
        unsafe {
            NSEvent::addLocalMonitorForEventsMatchingMask_handler(
                NSEventMask::KeyDown
                    | NSEventMask::KeyUp
                    | NSEventMask::LeftMouseDown
                    | NSEventMask::LeftMouseDragged
                    | NSEventMask::LeftMouseUp,
                &callback,
            )
        }
        .map(Self)
    }
}

impl EventRouter {
    fn consume(&self, native: &NSEvent, mtm: MainThreadMarker) -> bool {
        let Some(window) = self.window.load().filter(|window| {
            native
                .window(mtm)
                .is_some_and(|target| Retained::as_ptr(&target) == Retained::as_ptr(window))
        }) else {
            // A native sheet or a second window can receive the final up.
            if matches!(
                native.r#type(),
                NSEventType::LeftMouseUp | NSEventType::LeftMouseDown
            ) && self.state.drag.take().is_some()
            {
                let _ = self.send.send(Message::PanelDragEnded);
            }
            return false;
        };
        if native.r#type() == NSEventType::KeyUp {
            if self.menu_key_up.get() == Some(native.keyCode()) {
                self.menu_key_up.set(None);
                return true;
            }
            return false;
        }
        if native.r#type() == NSEventType::LeftMouseDown {
            return self.mouse_down(&window, native);
        }
        if matches!(
            native.r#type(),
            NSEventType::LeftMouseDragged | NSEventType::LeftMouseUp
        ) {
            let Some(mut drag) = self.state.drag.take() else {
                return false;
            };
            if window.isVisible() && !self.state.position_locked.get() && !self.state.actions.get()
            {
                drag.update(&window, native, mtm);
                if native.r#type() == NSEventType::LeftMouseDragged {
                    self.state.drag.set(Some(drag));
                    return true;
                }
            }
            let _ = self.send.send(Message::PanelDragEnded);
            return true;
        }
        self.key_down(&window, native)
    }

    fn mouse_down(&self, window: &NSWindow, native: &NSEvent) -> bool {
        // A system interaction may have consumed the previous mouse-up.
        if self.state.drag.take().is_some() {
            let _ = self.send.send(Message::PanelDragEnded);
        }
        let compact = self.state.compact.get();
        if !self.state.actions.get()
            && !self.state.position_locked.get()
            && window.isVisible()
            && window.contentView().is_some_and(|content| {
                panel_drag_hit(
                    content.bounds(),
                    content.convertPoint_fromView(native.locationInWindow(), None),
                    content.isFlipped(),
                    compact,
                    &self.state.drag_header,
                )
            })
        {
            let origin = window.frame().origin;
            self.state
                .drag
                .set(Some(PanelDrag::new(origin, native.locationInWindow())));
            let _ = self.send.send(Message::PanelDragStarted {
                origin: [origin.x, origin.y],
                compact,
            });
            return true;
        }
        remember_frontmost(&self.state.previous_frontmost);
        if !self.state.editor_visible.get() {
            self.focus_clicked_field(window, native.locationInWindow());
        }
        false
    }

    fn focus_clicked_field(&self, window: &NSWindow, point: NSPoint) {
        let field = self
            .fields
            .iter()
            .filter_map(|(field, _)| field.load())
            .find(|field| {
                !field.isHiddenOrHasHiddenAncestor()
                    && field.isEditable()
                    && contains(
                        field.visibleRect(),
                        field.convertPoint_fromView(point, None),
                    )
            });
        window.makeKeyWindow();
        if let Some(field) = field {
            window.makeFirstResponder(Some(&field));
        } else if let Some(note) = self.notes.iter().filter_map(Weak::load).find(|note| {
            !note.isHiddenOrHasHiddenAncestor()
                && note
                    .enclosingScrollView()
                    .map(|scroll| scroll.contentView())
                    .is_some_and(|clip| {
                        contains(clip.visibleRect(), clip.convertPoint_fromView(point, None))
                    })
        }) {
            window.makeFirstResponder(Some(&note));
        } else if let Some(view) = self.gpui_view.load() {
            window.makeFirstResponder(Some(&view));
        }
        // The edge that shows the focus is drawn around the native text.
        let _ = self.send.send(Message::FieldFocusChanged);
    }

    fn key_down(&self, window: &NSWindow, native: &NSEvent) -> bool {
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
        if composing && self.state.actions.get() {
            return false;
        }
        if !composing && modifiers == NSEventModifierFlags::Command && key == Some(PhysicalKey::K) {
            if !native.isARepeat() {
                let _ = self.send.send(Message::Actions(Input::Toggle));
            }
            return true;
        }
        if self.state.actions.get() {
            self.actions_key(native, modifiers, key);
            return true;
        }
        if !composing
            && modifiers == (NSEventModifierFlags::Command | NSEventModifierFlags::Shift)
            && key == Some(PhysicalKey::C)
        {
            if !native.isARepeat() {
                let _ = self.send.send(Message::CopyDisplayedAnswer);
            }
            return true;
        }
        if !composing
            && modifiers == NSEventModifierFlags::Command
            && key == Some(PhysicalKey::Comma)
        {
            if !native.isARepeat() {
                let _ = self.send.send(Message::SettingsShortcut);
            }
            return true;
        }
        if editor.is_none()
            && (self.state.editor_visible.get() || self.state.transcription_only.get())
            && modifiers == NSEventModifierFlags::Command
        {
            let selection = match key {
                Some(PhysicalKey::C) => Some(Message::CopySelection(None)),
                Some(PhysicalKey::A) => Some(Message::SelectAllReading),
                _ => None,
            };
            if let Some(message) = selection {
                if !native.isARepeat() {
                    let _ = self.send.send(message);
                }
                return true;
            }
        }
        if let (Some(backwards), Some(editor)) = (
            field_tab_direction(native.keyCode(), modifiers, composing),
            editor.as_ref(),
        ) {
            if self.tab(window, editor, backwards, native.isARepeat()) {
                return true;
            }
        }
        // Return in a single line field goes on, as in a sign-in form.
        if modifiers.is_empty() && !composing && matches!(native.keyCode(), 36 | 76) {
            let in_field = editor.as_ref().is_some_and(|editor| {
                self.fields
                    .iter()
                    .filter_map(|(field, _)| field.load())
                    .any(|field| owns_editor(&field, editor))
            });
            if in_field {
                if !native.isARepeat() {
                    let _ = self.send.send(Message::PageStep);
                }
                return true;
            }
        }
        if !composing {
            if let Some(editor) = editor.as_ref() {
                if modifiers == NSEventModifierFlags::Command
                    && matches!(key, Some(PhysicalKey::C | PhysicalKey::X))
                    && self
                        .fields
                        .iter()
                        .filter(|(_, role)| role.secure())
                        .filter_map(|(field, _)| field.load())
                        .any(|field| owns_editor(&field, editor))
                {
                    return true;
                }
                if edit_shortcut(editor, modifiers, key) {
                    return true;
                }
            }
        }
        // Command-W always hides. Escape is a layered Back: the view closes
        // its innermost layer first and hides the panel only at its base.
        let escape_for_panel = modifiers.is_empty() && !composing;
        let message = match key {
            Some(PhysicalKey::W) if modifiers == NSEventModifierFlags::Command => {
                Message::Action(ShellAction::Hide)
            }
            Some(PhysicalKey::Escape) if escape_for_panel => Message::Escape,
            _ => return false,
        };
        if !native.isARepeat() {
            let _ = self.send.send(message);
        }
        true
    }

    fn actions_key(
        &self,
        native: &NSEvent,
        modifiers: NSEventModifierFlags,
        key: Option<PhysicalKey>,
    ) {
        if !native.isARepeat()
            && modifiers == NSEventModifierFlags::Command
            && key == Some(PhysicalKey::W)
        {
            let _ = self.send.send(Message::Action(ShellAction::Hide));
        } else if !native.isARepeat()
            && modifiers == NSEventModifierFlags::Command
            && key == Some(PhysicalKey::LeftBracket)
        {
            let _ = self.send.send(Message::Actions(Input::Dismiss));
        } else if modifiers.is_empty() || modifiers == NSEventModifierFlags::Shift {
            if matches!(native.keyCode(), 36 | 49 | 76) {
                self.menu_key_up.set(Some(native.keyCode()));
            }
            let input = match native.keyCode() {
                53 => Some(Input::Dismiss),
                126 => Some(Input::Previous),
                125 => Some(Input::Next),
                TAB_KEY if modifiers.is_empty() => Some(Input::Next),
                TAB_KEY => Some(Input::Previous),
                51 => Some(Input::Backspace),
                36 | 76 => (!native.isARepeat() && modifiers.is_empty()).then_some(Input::Enter),
                _ => native
                    .characters()
                    .map(|s| s.to_string())
                    .filter(|s| s.chars().all(|c| !('\u{f700}'..='\u{f8ff}').contains(&c)))
                    .map(Input::Type),
            };
            if let Some(input) = input {
                let _ = self.send.send(Message::Actions(input));
            }
        }
    }

    fn tab(&self, window: &NSWindow, editor: &NSTextView, backwards: bool, repeat: bool) -> bool {
        let note = MeetingNoteField::ALL
            .into_iter()
            .zip(&self.notes)
            .find(|(_, note)| {
                let editor: *const NSTextView = editor;
                note.load()
                    .is_some_and(|note| Retained::as_ptr(&note).cast() == editor)
            })
            .map(|(field, _)| field);
        // A field editor is shared by AppKit. Resolve the exact visible
        // owner before tabbing between rows, then hand off to GPUI.
        let mut visible = self
            .fields
            .iter()
            .filter_map(|(field, role)| Some((field.load()?, *role)))
            .filter(|(field, _)| !field.isHidden() && field.isEditable())
            .collect::<Vec<_>>();
        visible.sort_by(|(_, one), (_, other)| {
            self.places.top(*one).total_cmp(&self.places.top(*other))
        });
        let field = visible
            .iter()
            .position(|(field, _)| owns_editor(field, editor));
        if note.is_none() && field.is_none() && !self.state.editor_visible.get() {
            return false;
        }
        if repeat {
            return true;
        }
        let next = field.and_then(|index| {
            if backwards {
                index.checked_sub(1)
            } else {
                index.checked_add(1)
            }
        });
        if let Some((_, row)) = next.and_then(|index| visible.get(index)) {
            let _ = self.send.send(Message::FocusProviderField(*row));
        } else if let Some(next) = note.and_then(|note| note.beside(backwards)) {
            let _ = self
                .send
                .send(Message::MeetingContext(Action::FocusNote(next)));
        } else if self
            .gpui_view
            .load()
            .is_some_and(|view| window.makeFirstResponder(Some(&view)))
        {
            let _ = self.send.send(if note.is_some() {
                Message::MeetingContext(Action::EditorTab { backwards })
            } else {
                Message::FocusPanelControl { backwards }
            });
        }
        true
    }
}

fn owns_editor(field: &NSTextField, editor: &NSTextView) -> bool {
    field.currentEditor().is_some_and(|current| {
        Retained::as_ptr(&current).cast::<()>() == std::ptr::from_ref(editor).cast::<()>()
    })
}

fn contains(bounds: NSRect, point: NSPoint) -> bool {
    point.x >= bounds.origin.x
        && point.x < bounds.origin.x + bounds.size.width
        && point.y >= bounds.origin.y
        && point.y < bounds.origin.y + bounds.size.height
}

fn panel_drag_hit(
    bounds: NSRect,
    point: NSPoint,
    flipped: bool,
    compact: bool,
    header: &DragHeader,
) -> bool {
    let x = point.x - bounds.origin.x;
    let y = point.y - bounds.origin.y;
    let top = if flipped { y } else { bounds.size.height - y };
    if !compact && header.contains(x, top) {
        return true;
    }
    let strip = if compact {
        MARGIN..MARGIN + f64::from(COMPACT_DRAG_HEIGHT)
    } else {
        // Preserve the native resize edge and never intercept a header button.
        f64::from(RESIZE_EDGE)..MARGIN
    };
    (MARGIN..bounds.size.width - MARGIN).contains(&x) && strip.contains(&top)
}

fn field_tab_direction(
    key_code: u16,
    modifiers: NSEventModifierFlags,
    composing: bool,
) -> Option<bool> {
    if composing || key_code != TAB_KEY {
        None
    } else if modifiers.is_empty() {
        Some(false)
    } else if modifiers == NSEventModifierFlags::Shift {
        Some(true)
    } else {
        None
    }
}

/// What the shortcuts of an Edit menu do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edit {
    SelectAll,
    Copy,
    Paste,
    Cut,
    Undo,
    Redo,
}

impl Edit {
    fn of(modifiers: NSEventModifierFlags, key: PhysicalKey) -> Option<Self> {
        let command = NSEventModifierFlags::Command;
        if modifiers == command | NSEventModifierFlags::Shift {
            return (key == PhysicalKey::Z).then_some(Self::Redo);
        }
        match key {
            _ if modifiers != command => None,
            PhysicalKey::A => Some(Self::SelectAll),
            PhysicalKey::C => Some(Self::Copy),
            PhysicalKey::V => Some(Self::Paste),
            PhysicalKey::X => Some(Self::Cut),
            PhysicalKey::Z => Some(Self::Undo),
            _ => None,
        }
    }
}

pub(crate) fn edit_shortcut(
    editor: &NSTextView,
    modifiers: NSEventModifierFlags,
    key: Option<PhysicalKey>,
) -> bool {
    let Some(edit) = key.and_then(|key| Edit::of(modifiers, key)) else {
        return false;
    };
    if !editor.isEditable() && !matches!(edit, Edit::SelectAll | Edit::Copy) {
        return false;
    }
    // The floating panel never owns the app's Edit menu. Route the explicit
    // shortcut directly to its current AppKit text responder.
    unsafe {
        match edit {
            Edit::SelectAll => editor.selectAll(None),
            Edit::Copy => editor.copy(None),
            Edit::Paste => editor.paste(None),
            Edit::Cut => editor.cut(None),
            // A field for keys has no undo manager: nothing remembers a key.
            Edit::Undo => {
                if let Some(undo) = editor.undoManager().filter(|undo| undo.canUndo()) {
                    undo.undo();
                    // A text view does not say so itself, and the page draws
                    // its buttons from the words.
                    editor.didChangeText();
                }
            }
            Edit::Redo => {
                if let Some(undo) = editor.undoManager().filter(|undo| undo.canRedo()) {
                    undo.redo();
                    editor.didChangeText();
                }
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_foundation::NSSize;

    #[test]
    fn only_api_keys_and_speech_keys_block_copy_and_cut() {
        assert!(Field::ApiKey.secure());
        assert!(Field::Key.secure());
        for field in [
            Field::LocalEndpoint,
            Field::Model,
            Field::Route,
            Field::Project,
        ] {
            assert!(!field.secure());
        }
    }

    #[test]
    fn an_edit_shortcut_is_one_key_with_command() {
        let command = NSEventModifierFlags::Command;
        let shift = command | NSEventModifierFlags::Shift;
        for (key, edit) in [
            (PhysicalKey::A, Edit::SelectAll),
            (PhysicalKey::C, Edit::Copy),
            (PhysicalKey::V, Edit::Paste),
            (PhysicalKey::X, Edit::Cut),
            (PhysicalKey::Z, Edit::Undo),
        ] {
            assert_eq!(Edit::of(command, key), Some(edit));
            assert_eq!(Edit::of(command | NSEventModifierFlags::Option, key), None);
            assert_eq!(Edit::of(NSEventModifierFlags::empty(), key), None);
            // Shift belongs to other shortcuts, save for the one that redoes.
            let redo = (key == PhysicalKey::Z).then_some(Edit::Redo);
            assert_eq!(Edit::of(shift, key), redo);
        }
        assert_eq!(Edit::of(command, PhysicalKey::W), None);
    }

    #[test]
    fn tab_handoff_leaves_ime_and_modified_keys_to_the_native_responder() {
        let plain = NSEventModifierFlags::empty();
        let shift = NSEventModifierFlags::Shift;
        assert_eq!(field_tab_direction(TAB_KEY, plain, false), Some(false));
        assert_eq!(field_tab_direction(TAB_KEY, shift, false), Some(true));
        for flags in [plain, shift] {
            assert_eq!(field_tab_direction(TAB_KEY, flags, true), None);
            assert_eq!(field_tab_direction(36, flags, false), None);
            assert_eq!(
                field_tab_direction(TAB_KEY, flags | NSEventModifierFlags::Command, false),
                None
            );
        }
    }

    #[test]
    fn compact_drag_region_stays_within_the_top_grip_for_both_view_coordinates() {
        let bounds = NSRect::new(NSPoint::new(4.0, 7.0), NSSize::new(520.0, 128.0));
        let header = DragHeader::default();
        let hit =
            |x, y, flipped| panel_drag_hit(bounds, NSPoint::new(x, y), flipped, true, &header);
        assert!(hit(200.0, 29.0, true));
        assert!(hit(200.0, 113.0, false));
        assert!(!hit(200.0, 53.0, true));
        assert!(!hit(200.0, 89.0, false));
        assert!(!hit(9.0, 29.0, true));
    }

    #[test]
    fn expanded_drag_strip_excludes_the_resize_edge_and_header_buttons() {
        let bounds = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(720.0, 520.0));
        let header = DragHeader::default();
        let hit =
            |y, flipped| panel_drag_hit(bounds, NSPoint::new(320.0, y), flipped, false, &header);
        assert!(hit(10.0, true));
        assert!(hit(510.0, false));
        assert!(!hit(2.0, true));
        assert!(!hit(20.0, true));
    }
}
