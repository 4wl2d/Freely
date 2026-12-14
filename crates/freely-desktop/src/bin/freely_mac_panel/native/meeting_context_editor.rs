use block2::RcBlock;
use freely_platform_mac::panel::PhysicalKey;
use gpui::{canvas, px, Bounds, IntoElement, Pixels, Styled};
use objc2::rc::{Retained, Weak};
use objc2::runtime::AnyObject;
use objc2::MainThreadOnly;
use objc2_app_kit::{
    NSAccessibility, NSAutoresizingMaskOptions, NSColor, NSEvent, NSEventMask,
    NSEventModifierFlags, NSFont, NSResponder, NSScrollView, NSTextInputClient, NSTextView, NSView,
    NSWindow, NSWindowOrderingMode,
};
use objc2_foundation::{ns_string, MainThreadMarker, NSPoint, NSRange, NSRect, NSSize, NSString};
use std::cell::Cell;
use std::ptr::NonNull;
use std::rc::Rc;

pub(crate) const INSTRUCTIONS_LABEL_HEIGHT: f32 = 26.0;
pub(crate) const INSTRUCTIONS_HEIGHT: f32 = 112.0;

pub(crate) struct MeetingContextEditor {
    pub(crate) scroll: Retained<NSScrollView>,
    pub(crate) text: Retained<NSTextView>,
    active: Rc<Cell<bool>>,
    generation: Rc<Cell<u64>>,
    measured: bool,
}

impl MeetingContextEditor {
    pub(crate) fn install(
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
        Self {
            scroll,
            text,
            active: Rc::new(Cell::new(false)),
            generation: Rc::new(Cell::new(0)),
            measured: false,
        }
    }

    pub(crate) fn measured_slot(
        &mut self,
        content: &NSView,
        gpui_view: &NSView,
    ) -> InstructionsSlot {
        self.measured = true;
        self.scroll
            .setAutoresizingMask(NSAutoresizingMaskOptions::empty());
        InstructionsSlot {
            scroll: Weak::from_retained(&self.scroll),
            content: Weak::new(content),
            gpui_view: Weak::new(gpui_view),
            active: Rc::clone(&self.active),
            generation: Rc::clone(&self.generation),
        }
    }

    pub(crate) fn show(&self, instructions: &str, label: &str) {
        self.set_active(true);
        self.text
            .setAccessibilityLabel(Some(&NSString::from_str(label)));
        self.text.setString(&NSString::from_str(instructions));
        self.text.setSelectedRange(NSRange::new(0, 0));
        self.text.setEditable(true);
        if !self.measured {
            self.scroll.setHidden(false);
        }
    }

    pub(crate) fn hide(&self) {
        self.set_active(false);
        self.scroll.setHidden(true);
        if self.text.hasMarkedText() {
            self.text.unmarkText();
        }
        self.text.setString(ns_string!(""));
    }

    pub(crate) fn focus(&self, window: &NSWindow) {
        if !self.scroll.isHidden() && self.text.isEditable() {
            window.makeKeyWindow();
            window.makeFirstResponder(Some(&self.text));
        }
    }

    pub(crate) fn composing(&self) -> bool {
        self.active.get() && self.text.hasMarkedText()
    }

    pub(crate) fn committed_text(&self) -> Option<String> {
        (self.active.get() && !self.text.hasMarkedText()).then(|| self.text.string().to_string())
    }

    fn set_active(&self, active: bool) {
        self.active.set(active);
        self.generation.set(self.generation.get().wrapping_add(1));
    }
}

#[derive(Clone)]
pub(crate) struct InstructionsSlot {
    scroll: Weak<NSScrollView>,
    content: Weak<NSView>,
    gpui_view: Weak<NSView>,
    active: Rc<Cell<bool>>,
    generation: Rc<Cell<u64>>,
}

impl InstructionsSlot {
    pub(crate) fn marker(&self) -> impl IntoElement + use<> {
        let slot = self.clone();
        let generation = self.generation.get();
        canvas(
            move |bounds, window, cx| {
                let clip = bounds.intersect(&window.content_mask().bounds);
                window.defer(cx, move |_, _| slot.place(generation, bounds, clip));
            },
            |_, (), _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    fn place(&self, generation: u64, bounds: Bounds<Pixels>, clip: Bounds<Pixels>) {
        if !self.active.get() || self.generation.get() != generation {
            return;
        }
        let (Some(scroll), Some(content), Some(gpui_view)) = (
            self.scroll.load(),
            self.content.load(),
            self.gpui_view.load(),
        ) else {
            return;
        };
        let Some(window) = scroll.window().filter(|window| window.isVisible()) else {
            return;
        };
        if !content
            .window()
            .is_some_and(|owner| Retained::as_ptr(&owner) == Retained::as_ptr(&window))
            || !gpui_view
                .window()
                .is_some_and(|owner| Retained::as_ptr(&owner) == Retained::as_ptr(&window))
        {
            return;
        }
        // An AppKit overlay does not inherit GPUI clipping. Hide it until the
        // whole field is in the viewport, while keeping the native draft intact.
        if clip.size.width <= px(0.0)
            || clip.size.height <= px(0.0)
            || clip.size.width + px(0.5) < bounds.size.width
            || clip.size.height + px(0.5) < bounds.size.height
        {
            scroll.setHidden(true);
            return;
        }
        let frame_in_view = native_frame(bounds, gpui_view.bounds(), gpui_view.isFlipped());
        let frame = gpui_view.convertRect_toView(frame_in_view, Some(&content));
        if frame != scroll.frame() {
            scroll.setFrame(frame);
        }
        scroll.setHidden(false);
    }
}

pub(crate) struct InstructionsKeyMonitor(Retained<AnyObject>);

impl InstructionsKeyMonitor {
    pub(crate) fn install(
        window: &NSWindow,
        gpui_view: &NSView,
        editor: &NSTextView,
        mtm: MainThreadMarker,
        tab: impl Fn(bool) + 'static,
    ) -> Option<Self> {
        let window = Weak::new(window);
        let gpui_view = Weak::new(gpui_view);
        let editor = Weak::new(editor);
        let callback = RcBlock::new(move |event: NonNull<NSEvent>| {
            // The event is live for this main-thread AppKit callback.
            let key = unsafe { event.as_ref() };
            let (Some(window), Some(editor)) = (window.load(), editor.load()) else {
                return event.as_ptr();
            };
            if !key
                .window(mtm)
                .is_some_and(|target| Retained::as_ptr(&target) == Retained::as_ptr(&window))
                || !window.firstResponder().as_deref().is_some_and(|responder| {
                    let field: &NSResponder = &editor;
                    std::ptr::eq(responder, field)
                })
                || editor.hasMarkedText()
            {
                return event.as_ptr();
            }
            let modifiers = key.modifierFlags()
                & (NSEventModifierFlags::Command
                    | NSEventModifierFlags::Control
                    | NSEventModifierFlags::Option
                    | NSEventModifierFlags::Shift);
            if key.keyCode() == 48
                && (modifiers.is_empty() || modifiers == NSEventModifierFlags::Shift)
            {
                if let Some(gpui_view) = gpui_view.load() {
                    if !key.isARepeat() {
                        window.makeFirstResponder(Some(&gpui_view));
                        tab(modifiers == NSEventModifierFlags::Shift);
                    }
                    return std::ptr::null_mut();
                }
            }
            if modifiers == NSEventModifierFlags::Command
                && super::input::edit_shortcut(
                    &editor,
                    PhysicalKey::from_macos_keycode(key.keyCode()),
                )
            {
                return std::ptr::null_mut();
            }
            event.as_ptr()
        });
        // The token owns this local, window-filtered monitor until Settings closes.
        let token = unsafe {
            NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &callback)
        }?;
        Some(Self(token))
    }
}

impl Drop for InstructionsKeyMonitor {
    fn drop(&mut self) {
        unsafe { NSEvent::removeMonitor(&self.0) };
    }
}

pub(super) fn native_frame(bounds: Bounds<Pixels>, view: NSRect, flipped: bool) -> NSRect {
    let x = f64::from(f32::from(bounds.origin.x));
    let y = f64::from(f32::from(bounds.origin.y));
    let width = f64::from(f32::from(bounds.size.width));
    let height = f64::from(f32::from(bounds.size.height));
    let top = if flipped {
        y
    } else {
        view.size.height - y - height
    };
    NSRect::new(
        NSPoint::new(view.origin.x + x, view.origin.y + top),
        NSSize::new(width, height),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, size};

    #[test]
    fn measured_instruction_bounds_convert_in_both_appkit_coordinate_orientations() {
        let slot = Bounds::new(point(px(24.0), px(140.0)), size(px(420.0), px(112.0)));
        let view = NSRect::new(NSPoint::new(5.0, 7.0), NSSize::new(620.0, 580.0));
        assert_eq!(
            native_frame(slot, view, false).origin,
            NSPoint::new(29.0, 335.0)
        );
        assert_eq!(
            native_frame(slot, view, true).origin,
            NSPoint::new(29.0, 147.0)
        );
    }
}
