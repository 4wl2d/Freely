//! The AppKit text fields over the fields a page draws: the meeting's notes
//! and facts in the panel, and the instructions in Settings. The page draws
//! the field, and the words follow it wherever it goes.
use super::provider_fields::clipped_field;
use block2::RcBlock;
use freely_desktop::text_room::TextRoom;
use freely_platform_mac::panel::PhysicalKey;
use gpui::{canvas, point, px, Bounds, IntoElement, Pixels, ScrollHandle, Styled, Window};
use objc2::rc::{Retained, Weak};
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSAccessibility, NSAutoresizingMaskOptions, NSColor, NSEvent, NSEventMask,
    NSEventModifierFlags, NSFont, NSResponder, NSScrollView, NSTextInputClient, NSTextView, NSView,
    NSWindow, NSWindowOrderingMode,
};
use objc2_foundation::{
    MainThreadMarker, NSPoint, NSRange, NSRect, NSSize, NSString, NSUndoManager,
};
use std::cell::Cell;
use std::ptr::NonNull;
use std::rc::Rc;

/// The room around the words, inside what the page leaves clear of the
/// field's edge.
const TEXT_INSET: NSSize = NSSize::new(9.0, 4.0);

/// What the page around a text field draws from it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TextState {
    pub(crate) focused: bool,
    pub(crate) room: TextRoom,
}

pub(crate) struct ContextTextIvars {
    state: Rc<Cell<TextState>>,
    limit: Cell<usize>,
    /// The words are a name, which has no second line.
    one_line: Cell<bool>,
    /// The field's own, or Undo would reach into another one.
    undo: Retained<NSUndoManager>,
    changed: Box<dyn Fn()>,
}

define_class!(
    #[unsafe(super(NSTextView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ContextTextIvars]
    pub(crate) struct ContextText;

    impl ContextText {
        #[unsafe(method_id(undoManager))]
        fn undo_manager(&self) -> Option<Retained<NSUndoManager>> {
            Some(self.ivars().undo.clone())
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
            let ivars = self.ivars();
            ivars.state.set(self.state(ivars.state.get().focused));
            (ivars.changed)();
        }

        /// Return adds nothing to a name, and pasted lines become one.
        #[unsafe(method(shouldChangeTextInRange:replacementString:))]
        fn should_change_text(&self, range: NSRange, replacement: Option<&NSString>) -> bool {
            let words = replacement.filter(|_| self.ivars().one_line.get());
            if let Some(joined) = words.and_then(|words| joined_lines(&words.to_string())) {
                if !joined.is_empty() {
                    let joined = NSString::from_str(&joined);
                    // The replacement is a string, as the method requires.
                    unsafe { self.insertText_replacementRange(&joined, range) };
                }
                return false.into();
            }
            unsafe { msg_send![super(self), shouldChangeTextInRange: range, replacementString: replacement] }
        }
    }
);

impl ContextText {
    fn new(mtm: MainThreadMarker, frame: NSRect, changed: impl Fn() + 'static) -> Retained<Self> {
        let text = Self::alloc(mtm).set_ivars(ContextTextIvars {
            state: Rc::default(),
            limit: Cell::new(usize::MAX),
            one_line: Cell::default(),
            undo: NSUndoManager::new(mtm),
            changed: Box::new(changed),
        });
        unsafe { msg_send![super(text), initWithFrame: frame] }
    }

    /// Shows other words. What was typed before cannot be undone in them.
    fn replace(&self, words: &str) {
        self.setString(&NSString::from_str(words));
        self.ivars().undo.removeAllActions();
    }

    fn state(&self, focused: bool) -> TextState {
        TextState {
            focused,
            room: TextRoom::of(&self.string().to_string(), self.ivars().limit.get()),
        }
    }

    fn report(&self, focused: bool) {
        let state = self.state(focused);
        if self.ivars().state.replace(state) != state {
            (self.ivars().changed)();
        }
    }
}

/// Several lines as one. None when it is one already.
fn joined_lines(words: &str) -> Option<String> {
    let end = |letter: char| matches!(letter, '\n' | '\r' | '\u{2028}' | '\u{2029}');
    words.contains(end).then(|| {
        let lines = words.split(end).map(str::trim);
        lines
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    })
}

define_class!(
    #[unsafe(super(NSScrollView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Weak<NSView>]
    struct ContextScroll;

    impl ContextScroll {
        /// A field whose words all fit leaves the wheel to the page, which
        /// is not among its ancestors.
        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            let fits = self
                .documentView()
                .is_none_or(|text| text.frame().size.height <= self.contentSize().height + 1.0);
            match self.ivars().load().filter(|_| fits) {
                Some(page) => page.scrollWheel(event),
                None => unsafe { msg_send![super(self), scrollWheel: event] },
            }
        }
    }
);

pub(crate) struct MeetingContextEditor {
    pub(crate) text: Retained<ContextText>,
    slot: InstructionsSlot,
}

impl MeetingContextEditor {
    /// `changed` is called when the page around the field has something new
    /// to draw: with every change of its words, and when it gains or loses
    /// the keyboard.
    pub(crate) fn install(
        content: &NSView,
        gpui_view: &NSView,
        mtm: MainThreadMarker,
        changed: impl Fn() + 'static,
    ) -> Self {
        // The part of the field that the page shows, which is less than all
        // of it while the page scrolls.
        let clip = NSView::initWithFrame(NSView::alloc(mtm), NSRect::ZERO);
        clip.setClipsToBounds(true);
        clip.setHidden(true);
        let scroll = ContextScroll::alloc(mtm).set_ivars(Weak::new(gpui_view));
        let scroll: Retained<ContextScroll> =
            unsafe { msg_send![super(scroll), initWithFrame: NSRect::ZERO] };
        scroll.setDrawsBackground(false);
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        scroll.setAutoresizingMask(NSAutoresizingMaskOptions::empty());

        let text = ContextText::new(mtm, NSRect::ZERO, changed);
        text.setRichText(false);
        text.setImportsGraphics(false);
        text.setDrawsBackground(false);
        text.setSelectable(true);
        text.setAllowsUndo(true);
        text.setTextContainerInset(TEXT_INSET);
        text.setFont(Some(&NSFont::systemFontOfSize(14.0)));
        // Follow the light or dark appearance, like the question editor.
        let color = NSColor::labelColor();
        text.setTextColor(Some(&color));
        text.setInsertionPointColor(Some(&color));
        text.setVerticallyResizable(true);
        text.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        // AppKit's retained editor owns the text container.
        if let Some(container) = unsafe { text.textContainer() } {
            container.setWidthTracksTextView(true);
        }
        scroll.setDocumentView(Some(&text));
        clip.addSubview(&scroll);
        content.addSubview_positioned_relativeTo(
            &clip,
            NSWindowOrderingMode::Above,
            Some(gpui_view),
        );
        let slot = InstructionsSlot {
            text: Weak::from_retained(&text),
            state: Rc::clone(&text.ivars().state),
            active: Rc::default(),
            focus: Rc::default(),
            generation: Rc::default(),
        };
        Self { text, slot }
    }

    /// Where the page says the field is.
    pub(crate) fn slot(&self) -> InstructionsSlot {
        self.slot.clone()
    }

    pub(crate) fn set_font_size(&self, points: f64) {
        self.text.setFont(Some(&NSFont::systemFontOfSize(points)));
    }

    /// The field appears once the page has drawn it. `limit` is what it can
    /// keep, in UTF-8 bytes, on one line or on many.
    pub(crate) fn show(&self, text: &str, label: &str, limit: usize, one_line: bool) {
        self.set_active(true);
        self.text
            .setAccessibilityLabel(Some(&NSString::from_str(label)));
        self.text.ivars().limit.set(limit);
        self.text.ivars().one_line.set(one_line);
        self.text.replace(text);
        self.text.setSelectedRange(NSRange::new(0, 0));
        self.text.setEditable(true);
        self.text.report(self.text.ivars().state.get().focused);
    }

    pub(crate) fn hide(&self) {
        self.set_active(false);
        if let Some(clip) = self.slot.clip() {
            clip.setHidden(true);
        }
        if self.text.hasMarkedText() {
            self.text.unmarkText();
        }
        self.text.replace("");
    }

    /// Puts the cursor in the field. The page scrolls to it first.
    pub(crate) fn focus(&self) {
        if self.slot.active.get() && self.text.isEditable() {
            self.slot.focus.set(true);
        }
    }

    pub(crate) fn active(&self) -> bool {
        self.slot.active.get()
    }

    pub(crate) fn composing(&self) -> bool {
        self.active() && self.text.hasMarkedText()
    }

    pub(crate) fn committed_text(&self) -> Option<String> {
        self.slot.committed_text()
    }

    fn set_active(&self, active: bool) {
        self.slot.active.set(active);
        self.slot.focus.set(false);
        let generation = &self.slot.generation;
        generation.set(generation.get().wrapping_add(1));
    }
}

/// A text field as its page knows it: where it belongs, and what to draw
/// around it.
#[derive(Clone)]
pub(crate) struct InstructionsSlot {
    text: Weak<ContextText>,
    state: Rc<Cell<TextState>>,
    active: Rc<Cell<bool>>,
    /// The cursor waits for the field to come into view.
    focus: Rc<Cell<bool>>,
    generation: Rc<Cell<u64>>,
}

impl InstructionsSlot {
    pub(crate) fn state(&self) -> TextState {
        self.state.get()
    }

    /// The words in the field, once none are being composed any more.
    pub(crate) fn committed_text(&self) -> Option<String> {
        let text = self.text.load().filter(|text| !text.hasMarkedText())?;
        self.active.get().then(|| text.string().to_string())
    }

    /// Fills the field that `page` draws. A field that gets the cursor is
    /// scrolled into view first.
    pub(crate) fn marker(&self, page: ScrollHandle) -> impl IntoElement + use<> {
        let slot = self.clone();
        let generation = self.generation.get();
        canvas(
            move |bounds, window, cx| {
                let view = window.content_mask().bounds;
                let by = into_view(bounds, view).filter(|_| slot.focus.get());
                if let Some(by) = by {
                    page.set_offset(page.offset() + point(px(0.0), by));
                }
                let clip = bounds.intersect(&view);
                window.defer(cx, move |window, _| {
                    if by.is_some() {
                        // A frame that is being drawn cannot ask for another.
                        window.refresh();
                    }
                    slot.place(generation, bounds, clip, window)
                });
            },
            |_, (), _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    /// The view that clips the field. It and the field live as long as the
    /// window.
    fn clip(&self) -> Option<Retained<NSView>> {
        unsafe { self.text.load()?.enclosingScrollView()?.superview() }
    }

    fn place(
        &self,
        generation: u64,
        bounds: Bounds<Pixels>,
        clip: Bounds<Pixels>,
        page: &mut Window,
    ) {
        if !self.active.get() || self.generation.get() != generation {
            return;
        }
        let Some((text, holder)) = self.text.load().zip(self.clip()) else {
            return;
        };
        let (Some(scroll), Some(content)) =
            (text.enclosingScrollView(), unsafe { holder.superview() })
        else {
            return;
        };
        let Some(window) = content.window().filter(|window| window.isVisible()) else {
            return;
        };
        let Some((viewport, field)) =
            clipped_field(bounds, clip, content.bounds(), content.isFlipped())
        else {
            holder.setHidden(true);
            return;
        };
        if holder.frame() != viewport {
            holder.setFrame(viewport);
        }
        if scroll.frame() != field {
            scroll.setFrame(field);
        }
        holder.setHidden(false);
        if self.focus.replace(false) && text.isEditable() {
            window.makeKeyWindow();
            window.makeFirstResponder(Some(&text));
            page.refresh();
        }
    }
}

/// How far a page moves to show all of `field`, or its beginning when the
/// view is smaller. None while it is in view.
fn into_view(field: Bounds<Pixels>, view: Bounds<Pixels>) -> Option<Pixels> {
    let by = if field.top() < view.top() || field.size.height > view.size.height {
        view.top() - field.top()
    } else if field.bottom() > view.bottom() {
        view.bottom() - field.bottom()
    } else {
        px(0.0)
    };
    (by.abs() > px(0.5)).then_some(by)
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
            if super::input::edit_shortcut(
                &editor,
                modifiers,
                PhysicalKey::from_macos_keycode(key.keyCode()),
            ) {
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
    use gpui::size;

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

    #[test]
    fn a_name_takes_lines_as_words_beside_each_other() {
        assert_eq!(joined_lines("Sales, Berlin"), None);
        assert_eq!(joined_lines("\n").as_deref(), Some(""));
        let pasted = joined_lines(" Sales\r\n\n  Berlin\u{2028}2026 \n");
        assert_eq!(pasted.as_deref(), Some("Sales Berlin 2026"));
    }

    #[test]
    fn a_page_moves_only_as_far_as_the_field_needs() {
        let view = Bounds::new(point(px(0.0), px(100.0)), size(px(400.0), px(200.0)));
        let field = |top: f32, height: f32| {
            Bounds::new(point(px(10.0), px(top)), size(px(300.0), px(height)))
        };
        assert_eq!(into_view(field(120.0, 80.0), view), None);
        assert_eq!(into_view(field(260.0, 80.0), view), Some(px(-40.0)));
        assert_eq!(into_view(field(60.0, 80.0), view), Some(px(40.0)));
        // A field taller than the page shows its first line.
        assert_eq!(into_view(field(180.0, 300.0), view), Some(px(-80.0)));
    }
}
