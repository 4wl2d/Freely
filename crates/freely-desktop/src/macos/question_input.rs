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
};

// A draft and a session snapshot share the bounded Show frame. JSON may use
// up to six bytes per UTF-16 code unit.
const MAX_DRAFT_UTF16: usize = 32 * 1024;
const RETURN_KEY: u16 = 36;
const KEYPAD_ENTER_KEY: u16 = 76;

define_class!(
    #[unsafe(super(NSTextView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Box<dyn Fn(String)>]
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
                // The drawing attributes are the AppKit font and color
                // objects corresponding to these two attributed-string keys.
                unsafe {
                    let attributes = NSDictionary::from_slices(
                        &[NSFontAttributeName, NSForegroundColorAttributeName], &values,
                    );
                    prompt.drawAtPoint_withAttributes(NSPoint::new(12.0, 6.0), Some(&attributes));
                }
            }
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(needsPanelToBecomeKey))]
        fn needs_panel_to_become_key(&self) -> bool {
            true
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
                    (self.ivars())(self.string().to_string());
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
        let editor = Self::alloc(mtm).set_ivars(Box::new(submit));
        unsafe { msg_send![super(editor), initWithFrame: frame] }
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
        editor.setTextContainerInset(NSSize::new(6.0, 6.0));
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

    pub fn restore(&self, draft: &str, [location, length]: [usize; 2], scroll: f64) {
        let text = NSString::from_str(draft);
        self.editor.setString(&text);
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
