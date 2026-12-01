use objc2::rc::Retained;
use objc2::MainThreadOnly;
use objc2_app_kit::{
    NSAccessibility, NSAutoresizingMaskOptions, NSColor, NSFont, NSScrollView, NSTextInputClient,
    NSTextView, NSView, NSWindow, NSWindowOrderingMode,
};
use objc2_foundation::{ns_string, MainThreadMarker, NSPoint, NSRange, NSRect, NSSize, NSString};

pub(crate) const INSTRUCTIONS_LABEL_HEIGHT: f32 = 26.0;
pub(crate) const INSTRUCTIONS_HEIGHT: f32 = 112.0;

pub(super) struct MeetingContextEditor {
    pub(super) scroll: Retained<NSScrollView>,
    pub(super) text: Retained<NSTextView>,
}

impl MeetingContextEditor {
    pub(super) fn install(
        content: &NSView,
        gpui_view: &NSView,
        mtm: MainThreadMarker,
        inset: NSSize,
    ) -> Self {
        let bounds = content.bounds();
        let height = f64::from(INSTRUCTIONS_HEIGHT);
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

        let text =
            NSTextView::initWithFrame(NSTextView::alloc(mtm), NSRect::new(NSPoint::ZERO, size));
        text.setRichText(false);
        text.setImportsGraphics(false);
        text.setDrawsBackground(false);
        text.setSelectable(true);
        text.setAllowsUndo(true);
        text.setTextContainerInset(NSSize::new(8.0, 5.0));
        text.setFont(Some(&NSFont::systemFontOfSize(14.0)));
        text.setTextColor(Some(&NSColor::whiteColor()));
        text.setInsertionPointColor(Some(&NSColor::whiteColor()));
        text.setVerticallyResizable(true);
        text.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        // AppKit's retained editor owns the text container.
        if let Some(container) = unsafe { text.textContainer() } {
            container.setWidthTracksTextView(true);
        }
        scroll.setDocumentView(Some(&text));
        scroll.setHidden(true);
        content.addSubview_positioned_relativeTo(
            &scroll,
            NSWindowOrderingMode::Above,
            Some(gpui_view),
        );
        Self { scroll, text }
    }

    pub(super) fn show(&self, instructions: &str, label: &str) {
        self.text
            .setAccessibilityLabel(Some(&NSString::from_str(label)));
        self.text.setString(&NSString::from_str(instructions));
        self.text.setSelectedRange(NSRange::new(0, 0));
        self.text.setEditable(true);
        self.scroll.setHidden(false);
    }

    pub(super) fn hide(&self) {
        self.scroll.setHidden(true);
        if self.text.hasMarkedText() {
            self.text.unmarkText();
        }
        self.text.setString(ns_string!(""));
    }

    pub(super) fn focus(&self, window: &NSWindow) {
        if !self.scroll.isHidden() && self.text.isEditable() {
            window.makeKeyWindow();
            window.makeFirstResponder(Some(&self.text));
        }
    }
}
