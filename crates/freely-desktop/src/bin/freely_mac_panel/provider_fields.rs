use super::meeting_context_editor::native_frame;
use crate::appearance::{scaled_length, PANEL_GAP};
use crate::local_answers::ENDPOINT_LABEL_WIDTH;
use gpui::{canvas, div, point, prelude::*, px, Bounds, Div, Pixels, ScrollHandle, Stateful};
use objc2::rc::Weak;
use objc2::MainThreadOnly;
use objc2_app_kit::{NSAutoresizingMaskOptions, NSTextField, NSView, NSWindowOrderingMode};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect};
use std::cell::Cell;
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Field {
    Model,
    Key,
    Route,
    Project,
}

#[derive(Clone, Default)]
pub(crate) struct ProviderFields {
    rows: [Option<Weak<NSTextField>>; 4],
    scroll: ScrollHandle,
    focus: Rc<Cell<Option<Field>>>,
    generation: Rc<Cell<u64>>,
}

impl ProviderFields {
    pub(super) fn install(
        content: &NSView,
        gpui: &NSView,
        fields: [Option<&NSTextField>; 4],
        mtm: MainThreadMarker,
    ) -> Self {
        let rows = fields.map(|field| {
            let field = field?;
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

    pub(crate) fn reset(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
        self.focus.set(None);
        self.scroll.set_offset(point(px(0.0), px(0.0)));
        for field in self.rows.iter().flatten().filter_map(Weak::load) {
            // Installation retains the wrapper in the content view. AppKit
            // callbacks are main-thread only, and detached fields return nil.
            if let Some(clip) = unsafe { field.superview() } {
                clip.setHidden(true);
            }
        }
    }

    pub(crate) fn focus(&self, row: Field) {
        if !self.rows[row as usize]
            .as_ref()
            .and_then(Weak::load)
            .is_some_and(|field| !field.isHidden() && field.isEditable())
        {
            return;
        }
        self.focus.set(Some(row));
        self.scroll.scroll_to_item(row as usize);
    }

    pub(crate) fn body(&self, id: &'static str) -> Stateful<Div> {
        div()
            .id(id)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(PANEL_GAP))
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
    }

    pub(crate) fn row(&self, row: Field, control: Div) -> Div {
        let fields = self.clone();
        let generation = self.generation.get();
        control.relative().child(
            canvas(
                move |bounds, window, cx| {
                    let clip = bounds.intersect(&window.content_mask().bounds);
                    window.defer(cx, move |_, _| {
                        if generation == fields.generation.get() {
                            fields.place(row, bounds, clip);
                        }
                    });
                },
                |_, (), _, _| {},
            )
            .absolute()
            .left(scaled_length(ENDPOINT_LABEL_WIDTH))
            .right_0()
            .top_0()
            .bottom_0(),
        )
    }

    fn place(&self, row: Field, bounds: Bounds<Pixels>, clip: Bounds<Pixels>) {
        let Some(field) = self.rows[row as usize].as_ref().and_then(Weak::load) else {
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
        let Some((viewport, editor)) =
            clipped_field(bounds, clip, content.bounds(), content.isFlipped())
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
        if self.focus.get() == Some(row) {
            self.focus.set(None);
            if field.isEditable() && window.isKeyWindow() {
                window.makeFirstResponder(Some(&field));
            }
        }
    }
}

fn clipped_field(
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
    use gpui::size;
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
}
