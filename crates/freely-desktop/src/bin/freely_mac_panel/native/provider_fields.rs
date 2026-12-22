//! The native text fields of the connection editors. AppKit edits the text
//! and keeps keys secret, and GPUI draws the field around it, so a field
//! looks like every other control and follows its row wherever that is.
use super::meeting_context_editor::native_frame;
use crate::appearance::{scaled_length, theme, ENDPOINT_FIELD_HEIGHT};
use crate::Message;
use block2::RcBlock;
use freely_desktop::kit;
use freely_desktop::theme::{radius, space};
use gpui::{canvas, point, prelude::*, px, size, Bounds, Div, Pixels, ScrollHandle, Window};
use objc2::rc::{Retained, Weak};
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2::MainThreadOnly;
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSColor, NSControlTextDidChangeNotification, NSFocusRingType,
    NSTextField, NSView, NSWindowOrderingMode,
};
use objc2_foundation::{
    MainThreadMarker, NSNotification, NSNotificationCenter, NSPoint, NSRect, NSString,
};
use std::cell::Cell;
use std::ptr::NonNull;
use std::rc::Rc;
use tokio::sync::mpsc::UnboundedSender;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Field {
    Model,
    Key,
    Route,
    Project,
    LocalEndpoint,
    ApiKey,
}

impl Field {
    pub(super) const COUNT: usize = 6;

    /// Keys never leave their field through copy or cut.
    pub(super) fn secure(self) -> bool {
        matches!(self, Self::Key | Self::ApiKey)
    }
}

/// What the field over a list of models shows.
pub(crate) struct ModelSearch {
    pub typed: String,
    pub label: &'static str,
    pub editable: bool,
}

/// Tells the panel that the text of a field changed.
pub(super) struct TextWatch {
    center: Retained<NSNotificationCenter>,
    observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

impl TextWatch {
    pub(super) fn start(row: Field, field: &NSTextField, send: UnboundedSender<Message>) -> Self {
        let center = NSNotificationCenter::defaultCenter();
        let callback = RcBlock::new(move |_: NonNull<NSNotification>| {
            let _ = send.send(Message::FieldTyped(row));
        });
        // The observer only sends a message. The panel loop reads the field.
        let observer = unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(NSControlTextDidChangeNotification),
                Some(field),
                None,
                &callback,
            )
        };
        Self { center, observer }
    }
}

impl Drop for TextWatch {
    fn drop(&mut self) {
        unsafe { self.center.removeObserver(self.observer.as_ref()) };
    }
}

#[derive(Clone, Default)]
pub(crate) struct ProviderFields {
    rows: [Option<Weak<NSTextField>>; Field::COUNT],
    scroll: ScrollHandle,
    focus: Rc<Cell<Option<Field>>>,
    /// The field whose problem comes into sight next.
    shown: Rc<Cell<Option<Field>>>,
    generation: Rc<Cell<u64>>,
    /// Where each row was drawn last, for the order Tab follows.
    tops: Rc<Cell<[f32; Field::COUNT]>>,
}

impl ProviderFields {
    pub(super) fn install(
        content: &NSView,
        gpui: &NSView,
        fields: [Option<&NSTextField>; Field::COUNT],
        mtm: MainThreadMarker,
    ) -> Self {
        let rows = fields.map(|field| {
            let field = field?;
            field.setBezeled(false);
            field.setBordered(false);
            field.setDrawsBackground(false);
            field.setFocusRingType(NSFocusRingType::None);
            field.setUsesSingleLineMode(true);
            field.setTextColor(Some(&NSColor::labelColor()));
            // Keep visibility of the native editor (including secure input)
            // distinct from the portion visible through the GPUI scroll mask.
            let clip = NSView::initWithFrame(NSView::alloc(mtm), NSRect::ZERO);
            clip.setClipsToBounds(true);
            clip.setHidden(true);
            field.setAutoresizingMask(NSAutoresizingMaskOptions::empty());
            field.removeFromSuperview();
            clip.addSubview(field);
            content.addSubview_positioned_relativeTo(
                &clip,
                NSWindowOrderingMode::Above,
                Some(gpui),
            );
            Some(Weak::new(field))
        });
        Self {
            rows,
            ..Default::default()
        }
    }

    fn field(&self, row: Field) -> Option<Retained<NSTextField>> {
        self.rows[row as usize].as_ref().and_then(Weak::load)
    }

    /// Whether a field still waits for its text. A key only says that much.
    pub(crate) fn blank(&self, row: Field) -> bool {
        self.field(row).is_none_or(|field| {
            let text = text_of(&field);
            text.length() == 0 || (!row.secure() && text.to_string().trim().is_empty())
        })
    }

    /// The text of a field that is no key.
    pub(crate) fn text(&self, row: Field) -> String {
        self.field(row)
            .filter(|_| !row.secure())
            .map(|field| text_of(&field).to_string())
            .unwrap_or_default()
    }

    pub(crate) fn reset(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
        self.focus.set(None);
        self.shown.set(None);
        self.to_top();
        for field in self.rows.iter().flatten().filter_map(Weak::load) {
            conceal(&field);
        }
    }

    /// Hides one field until its row is drawn again.
    pub(super) fn hide(&self, row: Field) {
        for wanted in [&self.focus, &self.shown] {
            if wanted.get() == Some(row) {
                wanted.set(None);
            }
        }
        if let Some(field) = self.field(row) {
            conceal(&field);
        }
    }

    /// Shows a page of fields from its beginning.
    pub(crate) fn to_top(&self) {
        self.scroll.set_offset(point(px(0.0), px(0.0)));
    }

    /// Moves the keyboard to a field, scrolling its row into sight first.
    pub(crate) fn focus(&self, row: Field) {
        if self
            .field(row)
            .is_some_and(|field| !field.isHidden() && field.isEditable())
        {
            self.focus.set(Some(row));
        }
    }

    /// Scrolls to a field and to what is said under it. The keyboard stays
    /// where it is.
    pub(crate) fn show(&self, row: Field) {
        if self.field(row).is_some_and(|field| !field.isHidden()) {
            self.shown.set(Some(row));
        }
    }

    /// Whether the keyboard is in this field.
    fn focused(&self, row: Field) -> bool {
        self.field(row).is_some_and(|field| {
            !field.isHidden()
                && field.currentEditor().is_some()
                && field.window().is_some_and(|window| window.isKeyWindow())
        })
    }

    /// The scroll position of a page that holds fields.
    pub(crate) fn scroll(&self) -> &ScrollHandle {
        &self.scroll
    }

    /// Where a field's row was drawn last. Tab goes through them from top to
    /// bottom, whatever the order an editor puts them in.
    pub(super) fn top(&self, row: Field) -> f32 {
        self.tops.get()[row as usize]
    }

    /// The field as people see it. The native text lies inside it, in the
    /// middle of its height.
    pub(crate) fn slot(&self, row: Field) -> Div {
        let fields = self.clone();
        let generation = self.generation.get();
        kit::field(theme(), self.focused(row))
            .rounded(px(radius::CONTROL))
            .relative()
            .h(scaled_length(ENDPOINT_FIELD_HEIGHT))
            .child(
                canvas(
                    |_, _, _| {},
                    // While painting, the mask also leaves out a row that the
                    // edge of its list would cut.
                    move |bounds, (), window, cx| {
                        let clip = bounds.intersect(&window.content_mask().bounds);
                        window.defer(cx, move |window, _| {
                            if generation == fields.generation.get() {
                                fields.place(row, bounds, clip, window);
                            }
                        });
                    },
                )
                .absolute()
                .left(px(space::M))
                .right(px(space::M))
                .top_0()
                .bottom_0(),
            )
    }

    fn place(
        &self,
        row: Field,
        bounds: Bounds<Pixels>,
        clip: Bounds<Pixels>,
        gpui_window: &mut Window,
    ) {
        let mut tops = self.tops.get();
        tops[row as usize] = bounds.top().into();
        self.tops.set(tops);
        let Some(field) = self.field(row) else {
            return;
        };
        // The main-thread projection owns these links for the installed
        // window's lifetime. Ignore deferred callbacks after detachment.
        let Some(holder) = (unsafe { field.superview() }) else {
            return;
        };
        let Some(content) = (unsafe { holder.superview() }) else {
            return;
        };
        let Some(window) = content.window().filter(|w| w.isVisible()) else {
            return;
        };
        let focusing = self.focus.get() == Some(row) && !field.isHidden();
        let showing = self.shown.get() == Some(row) && !field.isHidden();
        let needed = if showing { with_words(bounds) } else { bounds };
        if (focusing || showing) && self.reveal(needed) {
            // The next frame draws the row where it can be seen.
            gpui_window.refresh();
            return;
        }
        if showing {
            self.shown.set(None);
        }
        let height = px(field.intrinsicContentSize().height as f32);
        let text = middle(bounds, height);
        let clip = text.intersect(&clip);
        let Some((viewport, editor)) =
            clipped_field(text, clip, content.bounds(), content.isFlipped())
                .filter(|_| !field.isHidden())
        else {
            holder.setHidden(true);
            return;
        };
        if holder.frame() != viewport {
            holder.setFrame(viewport);
        }
        if field.frame() != editor {
            field.setFrame(editor);
        }
        holder.setHidden(false);
        if focusing {
            self.focus.set(None);
            if field.isEditable() && window.isKeyWindow() {
                window.makeFirstResponder(Some(&field));
                gpui_window.refresh();
            }
        }
    }

    /// Scrolls until the row is in sight. False when it is, or when the page
    /// cannot scroll further.
    fn reveal(&self, row: Bounds<Pixels>) -> bool {
        let offset = self.scroll.offset();
        let wanted = revealed(
            row,
            self.scroll.bounds(),
            offset.y,
            self.scroll.max_offset().height,
        );
        if (wanted - offset.y).abs() < px(1.) {
            return false;
        }
        self.scroll.set_offset(point(offset.x, wanted));
        true
    }
}

/// A row with the few lines under it that say what is wrong.
fn with_words(row: Bounds<Pixels>) -> Bounds<Pixels> {
    Bounds::new(row.origin, size(row.size.width, row.size.height * 3.))
}

/// The scroll offset that shows `row` inside `view` with a little room. A row
/// that does not fit settles at the top, so asking again moves nothing.
fn revealed(row: Bounds<Pixels>, view: Bounds<Pixels>, offset: Pixels, furthest: Pixels) -> Pixels {
    let room = px(space::M);
    let to_top = view.top() - row.top() + room;
    let to_bottom = view.bottom() - row.bottom() - room;
    let shift = to_bottom.min(px(0.)).max(to_top);
    (offset + shift).clamp(-furthest, px(0.))
}

/// What a field holds, also while it is being edited.
pub(super) fn text_of(field: &NSTextField) -> Retained<NSString> {
    field
        .currentEditor()
        .map_or_else(|| field.stringValue(), |editor| editor.string())
}

fn conceal(field: &NSTextField) {
    // Installation retains the wrapper in the content view. AppKit callbacks
    // are main-thread only, and detached fields return nil.
    if let Some(clip) = unsafe { field.superview() } {
        clip.setHidden(true);
    }
}

/// A line `height` points high in the middle of `bounds`.
fn middle(bounds: Bounds<Pixels>, height: Pixels) -> Bounds<Pixels> {
    let height = height.min(bounds.size.height);
    Bounds::new(
        point(
            bounds.left(),
            bounds.top() + (bounds.size.height - height) / 2.,
        ),
        size(bounds.size.width, height),
    )
}

pub(super) fn clipped_field(
    bounds: Bounds<Pixels>,
    clip: Bounds<Pixels>,
    content: NSRect,
    flipped: bool,
) -> Option<(NSRect, NSRect)> {
    if clip.size.width <= px(0.0) || clip.size.height <= px(0.0) {
        return None;
    }
    let viewport = native_frame(clip, content, flipped);
    // NSView's default coordinate system is bottom-up. A partial row keeps
    // its original field height and font instead of shrinking to the clip.
    let editor = NSRect::new(
        NSPoint::new(
            f64::from(f32::from(bounds.left() - clip.left())),
            f64::from(f32::from(clip.bottom() - bounds.bottom())),
        ),
        native_frame(bounds, content, flipped).size,
    );
    Some((viewport, editor))
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_foundation::NSSize;

    #[test]
    fn four_double_size_fields_scroll_through_a_minimum_window_without_overlap() {
        let content = NSRect::new(NSPoint::new(0., 0.), NSSize::new(520., 360.));
        let mask = Bounds::new(point(px(16.), px(148.)), size(px(488.), px(196.)));
        let field = |top| Bounds::new(point(px(300.), px(top)), size(px(204.), px(60.)));
        for offset in [0., 48., 153., 216.] {
            for index in 0..4 {
                let row = field(148. + 72. * index as f32 - offset);
                let clip = row.intersect(&mask);
                let Some((viewport, editor)) = clipped_field(row, clip, content, false) else {
                    assert!(row.bottom() <= mask.top() || row.top() >= mask.bottom());
                    continue;
                };
                assert_eq!(editor.size.height, 60.);
                assert!(viewport.origin.y >= 16.);
                assert!(viewport.origin.y + viewport.size.height <= 212.);
                assert_eq!(
                    viewport.origin.y + editor.origin.y,
                    360. - f64::from(f32::from(row.bottom()))
                );
            }
        }
    }

    #[test]
    fn the_text_lies_in_the_middle_of_its_field() {
        for (field, line) in [(30., 17.), (60., 34.), (30., 40.)] {
            let row = Bounds::new(point(px(170.), px(120.)), size(px(520.), px(field)));
            let text = middle(row, px(line));
            assert_eq!(text.size.height, px(f32::min(line, field)));
            assert_eq!(text.top() - row.top(), row.bottom() - text.bottom());
            assert_eq!(text.left(), row.left());
        }
    }

    #[test]
    fn a_focused_field_scrolls_only_as_far_as_its_row_needs() {
        let view = Bounds::new(point(px(0.), px(100.)), size(px(500.), px(200.)));
        let row = |top| Bounds::new(point(px(0.), px(top)), size(px(300.), px(30.)));
        // In sight already.
        assert_eq!(revealed(row(150.), view, px(-20.), px(400.)), px(-20.));
        // Under the edge, and above it.
        assert_eq!(revealed(row(290.), view, px(0.), px(400.)), px(-28.));
        assert_eq!(revealed(row(90.), view, px(-50.), px(400.)), px(-32.));
        // With the words under it.
        assert_eq!(revealed(row(210.), view, px(0.), px(400.)), px(0.));
        let words = with_words(row(210.));
        assert_eq!(revealed(words, view, px(0.), px(400.)), px(-8.));
        // A row higher than the page stays put once its top is in sight.
        let low = Bounds::new(view.origin, size(px(500.), px(40.)));
        let settled = revealed(row(150.), low, px(0.), px(400.));
        let next = row(150. + f32::from(settled));
        assert_eq!(revealed(next, low, settled, px(400.)), settled);
        // Never past either end of the page.
        assert_eq!(revealed(row(900.), view, px(0.), px(10.)), px(-10.));
        assert_eq!(revealed(row(90.), view, px(-5.), px(400.)), px(0.));
    }
}
