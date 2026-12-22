use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSAccessibility, NSAutoresizingMaskOptions, NSColor, NSEvent, NSEventModifierFlags, NSFont,
    NSFontAttributeName, NSForegroundColorAttributeName, NSScrollView, NSStringDrawing,
    NSTextInputClient, NSTextView, NSView, NSWindowOrderingMode,
};
use objc2_foundation::{
    ns_string, MainThreadMarker, NSDictionary, NSPoint, NSRange, NSRect, NSSize, NSString,
    NSUndoManager,
};
use std::cell::{Cell, RefCell};

// A draft and a session snapshot share the bounded Show frame. JSON may use
// up to six bytes per UTF-16 code unit.
const MAX_DRAFT_UTF16: usize = 32 * 1024;
const RETURN_KEY: u16 = 36;
const KEYPAD_ENTER_KEY: u16 = 76;
/// The room around the words, at least. The field around the editor is drawn
/// by its page, so the text keeps clear of the field's round corners.
const TEXT_INSET: NSSize = NSSize::new(11.0, 12.0);
/// AppKit's own padding at both ends of a line.
const LINE_PADDING: f64 = 5.0;
/// Where the lines of the editor begin, for a view that stands in for it.
pub const LINE_START: f32 = (TEXT_INSET.width + LINE_PADDING) as f32;

/// What the page around the editor draws from it: the button that sends the
/// words and the lit edge of the field.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EditorState {
    /// There are words to send.
    pub written: bool,
    /// The editor is the first responder of its window.
    pub focused: bool,
}

type Watch = Box<dyn Fn(EditorState)>;

pub struct EditorIvars {
    submit: Box<dyn Fn(String)>,
    watch: RefCell<Option<Watch>>,
    state: Cell<EditorState>,
    /// The editor's own, or Undo would reach into another field.
    undo: Retained<NSUndoManager>,
    /// The prompt for a field too narrow for the whole one.
    short_prompt: RefCell<Option<Retained<NSString>>>,
}

define_class!(
    #[unsafe(super(NSTextView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = EditorIvars]
    pub struct QuestionEditor;

    impl QuestionEditor {
        // Draw the prompt outside the text storage. It must never enter a
        // draft, selection, IME composition, or a request to the model.
        #[unsafe(method(drawRect:))]
        fn draw(&self, rect: NSRect) {
            let _: () = unsafe { msg_send![super(self), drawRect: rect] };
            if self.string().length() != 0 || self.hasMarkedText() {
                return;
            }
            if let (Some(prompt), Some(font)) = (self.accessibilityPlaceholderValue(), self.font()) {
                let ink = NSColor::secondaryLabelColor();
                let values: [&AnyObject; 2] = [&font, &ink];
                let inset = self.textContainerInset();
                let origin = NSPoint::new(inset.width + LINE_PADDING, inset.height);
                // The drawing attributes are the AppKit font and color
                // objects corresponding to these two attributed-string keys.
                unsafe {
                    let attributes = NSDictionary::from_slices(
                        &[NSFontAttributeName, NSForegroundColorAttributeName], &values,
                    );
                    let room = self.bounds().size.width - origin.x - LINE_PADDING;
                    let whole = prompt.sizeWithAttributes(Some(&attributes)).width <= room;
                    let short = self.ivars().short_prompt.borrow();
                    let prompt = short.as_ref().filter(|_| !whole).unwrap_or(&prompt);
                    prompt.drawAtPoint_withAttributes(origin, Some(&attributes));
                }
            }
        }

        #[unsafe(method_id(undoManager))]
        fn undo_manager(&self) -> Option<Retained<NSUndoManager>> {
            Some(self.ivars().undo.clone())
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(needsPanelToBecomeKey))]
        fn needs_panel_to_become_key(&self) -> bool {
            true
        }

        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            let accepted: bool = unsafe { msg_send![super(self), becomeFirstResponder] };
            if accepted {
                self.report(true);
            }
            accepted
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            let accepted: bool = unsafe { msg_send![super(self), resignFirstResponder] };
            if accepted {
                self.report(false);
            }
            accepted
        }

        #[unsafe(method(didChangeText))]
        fn did_change_text(&self) {
            let _: () = unsafe { msg_send![super(self), didChangeText] };
            self.fit_line();
            self.report(self.ivars().state.get().focused);
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            let _: () = unsafe { msg_send![super(self), setFrameSize: size] };
            self.fit_line();
        }

        #[unsafe(method(shouldChangeTextInRange:replacementString:))]
        fn should_change_text(&self, range: NSRange, replacement: Option<&NSString>) -> bool {
            if let Some(replacement) = replacement {
                let remaining = self.string().length().saturating_sub(range.length);
                if remaining.saturating_add(replacement.length()) > MAX_DRAFT_UTF16 {
                    objc2_app_kit::NSBeep();
                    return false.into();
                }
            }
            unsafe { msg_send![super(self), shouldChangeTextInRange: range, replacementString: replacement] }
        }

        #[unsafe(method(keyDown:))]
        fn handle_key_down(&self, event: &NSEvent) {
            let modifiers = event.modifierFlags()
                & (NSEventModifierFlags::Command
                    | NSEventModifierFlags::Control
                    | NSEventModifierFlags::Option
                    | NSEventModifierFlags::Shift);
            if matches!(event.keyCode(), RETURN_KEY | KEYPAD_ENTER_KEY)
                && modifiers.is_empty()
                && !self.hasMarkedText()
            {
                if !event.isARepeat() {
                    (self.ivars().submit)(self.string().to_string());
                }
            } else {
                // AppKit owns editing and IME composition.
                let _: () = unsafe { msg_send![super(self), keyDown: event] };
            }
        }
    }
);

impl QuestionEditor {
    pub fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        submit: impl Fn(String) + 'static,
    ) -> Retained<Self> {
        let editor = Self::alloc(mtm).set_ivars(EditorIvars {
            submit: Box::new(submit),
            watch: RefCell::default(),
            state: Cell::default(),
            undo: NSUndoManager::new(mtm),
            short_prompt: RefCell::default(),
        });
        unsafe { msg_send![super(editor), initWithFrame: frame] }
    }

    /// Calls `watch` whenever the editor gains or loses its words or the
    /// keyboard focus, and not for every keystroke.
    pub fn watch(&self, watch: impl Fn(EditorState) + 'static) {
        *self.ivars().watch.borrow_mut() = Some(Box::new(watch));
    }

    /// The words an empty editor shows and VoiceOver reads. `short` stands
    /// in where the whole prompt does not fit on one line.
    pub fn set_prompt(&self, prompt: &str, short: &str) {
        self.setAccessibilityPlaceholderValue(Some(&NSString::from_str(prompt)));
        *self.ivars().short_prompt.borrow_mut() = Some(NSString::from_str(short));
        self.setNeedsDisplay(true);
    }

    /// Puts a single line in the middle of the field, level with the button
    /// beside it. More lines begin at its top.
    pub fn fit_line(&self) {
        // Longer words take more than one line at every size.
        const MOST: usize = 400;
        let (Some(font), Some(scroll)) = (self.font(), self.enclosingScrollView()) else {
            return;
        };
        let values: [&AnyObject; 1] = [&font];
        // The drawing attribute is the AppKit font object of this key.
        let measure = |words: &NSString| unsafe {
            let attributes = NSDictionary::from_slices(&[NSFontAttributeName], &values);
            words.sizeWithAttributes(Some(&attributes))
        };
        let line = measure(ns_string!("X")).height;
        let words = self.string();
        let room = self.bounds().size.width - 2.0 * (TEXT_INSET.width + LINE_PADDING);
        let single = words.length() <= MOST && {
            let size = measure(&words);
            size.width <= room && size.height < 1.5 * line
        };
        let inset = line_inset(scroll.contentSize().height, line, single);
        if self.textContainerInset().height != inset {
            self.setTextContainerInset(NSSize::new(TEXT_INSET.width, inset));
            self.setNeedsDisplay(true);
        }
    }

    /// Whether there are words to send or an input method is composing some.
    pub fn written(&self) -> bool {
        !self.string().to_string().trim().is_empty()
    }

    fn report(&self, focused: bool) {
        let state = EditorState {
            written: self.written(),
            focused,
        };
        if self.ivars().state.replace(state) != state {
            if let Some(watch) = &*self.ivars().watch.borrow() {
                watch(state);
            }
        }
    }
}

/// The room over the first line of a field that is `height` points tall.
fn line_inset(height: f64, line: f64, single: bool) -> f64 {
    if single {
        ((height - line) / 2.0).floor().max(TEXT_INSET.height)
    } else {
        TEXT_INSET.height
    }
}

pub struct QuestionInput {
    pub editor: Retained<QuestionEditor>,
    scroll: Retained<NSScrollView>,
}

impl QuestionInput {
    pub fn install(
        content: &NSView,
        gpui_view: &NSView,
        mtm: MainThreadMarker,
        inset: NSSize,
        height: f64,
        submit: impl Fn(String) + 'static,
    ) -> Self {
        let bounds = content.bounds();
        let size = NSSize::new((bounds.size.width - 2.0 * inset.width).max(0.0), height);
        let scroll = NSScrollView::initWithFrame(
            NSScrollView::alloc(mtm),
            NSRect::new(
                NSPoint::new(inset.width, bounds.size.height - inset.height - height),
                size,
            ),
        );
        scroll.setDrawsBackground(false);
        scroll.setHasVerticalScroller(true);
        scroll.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewMinYMargin,
        );
        let editor = QuestionEditor::new(mtm, NSRect::new(NSPoint::ZERO, size), submit);
        editor.setEditable(true);
        editor.setRichText(false);
        editor.setImportsGraphics(false);
        editor.setDrawsBackground(false);
        editor.setAllowsUndo(true);
        editor.setTextContainerInset(TEXT_INSET);
        editor.setFont(Some(&NSFont::systemFontOfSize(14.0)));
        editor.setTextColor(Some(&NSColor::whiteColor()));
        editor.setInsertionPointColor(Some(&NSColor::whiteColor()));
        editor.setVerticallyResizable(true);
        editor.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        editor.setAccessibilityLabel(Some(ns_string!("Question draft")));
        // The default text system belongs to the retained editor.
        if let Some(container) = unsafe { editor.textContainer() } {
            container.setWidthTracksTextView(true);
        }
        scroll.setDocumentView(Some(&editor));
        editor.fit_line();
        content.addSubview_positioned_relativeTo(
            &scroll,
            NSWindowOrderingMode::Above,
            Some(gpui_view),
        );
        Self { editor, scroll }
    }

    pub fn selection(&self) -> [usize; 2] {
        let range = self.editor.selectedRange();
        [range.location, range.length]
    }

    pub fn scroll_offset(&self) -> f64 {
        self.scroll.contentView().bounds().origin.y
    }

    /// Takes the words out as one edit, so Undo brings them back.
    pub fn clear(&self) {
        // Otherwise it is the end of typing them, and Undo takes back both.
        self.editor.breakUndoCoalescing();
        // AppKit ends a group with the next event. Words that came without
        // one, as from dictation, are still in it. The new group takes the
        // place of the one that AppKit began, or the next edit has none.
        let undo = &self.editor.ivars().undo;
        if undo.groupingLevel() == 1 {
            undo.endUndoGrouping();
            undo.beginUndoGrouping();
        }
        let whole = NSRange::new(0, self.editor.string().length());
        let nothing = NSString::new();
        let nothing: &AnyObject = &nothing;
        // The empty replacement is a string, as the method requires.
        unsafe { self.editor.insertText_replacementRange(nothing, whole) };
        // The next question is an edit of its own as well.
        self.editor.breakUndoCoalescing();
    }

    pub fn restore(&self, draft: &str, [location, length]: [usize; 2], scroll: f64) {
        let text = NSString::from_str(draft);
        self.editor.setString(&text);
        // What was typed before is about other words.
        self.editor.ivars().undo.removeAllActions();
        self.editor.fit_line();
        self.editor.report(self.editor.ivars().state.get().focused);
        let start = location.min(text.length());
        let length = length.min(text.length() - start);
        self.editor.setSelectedRange(NSRange::new(start, length));
        self.scroll.layoutSubtreeIfNeeded();
        let clip = self.scroll.contentView();
        let bounds = NSRect::new(NSPoint::new(0.0, scroll.max(0.0)), clip.bounds().size);
        clip.scrollToPoint(clip.constrainBoundsRect(bounds).origin);
        self.scroll.reflectScrolledClipView(&clip);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_line_stands_in_the_middle_and_more_begin_at_the_top() {
        assert_eq!(line_inset(62.0, 17.0, true), 22.0);
        assert_eq!(line_inset(62.0, 17.0, false), TEXT_INSET.height);
        // Very large words have no room to move.
        assert_eq!(line_inset(62.0, 41.0, true), TEXT_INSET.height);
    }
}
