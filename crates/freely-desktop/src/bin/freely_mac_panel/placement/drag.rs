//! AppKit owns pointer tracking. GPUI supplies the actual bounds of the
//! non-interactive part of the header, including at large text sizes.
use super::{guides::Guides, select_screen};
use freely_desktop::panel_snap::PanelSnap;
use gpui::{canvas, point, prelude::*, px, Bounds, CursorStyle, Div, Pixels};
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType, NSWindow};
use objc2_core_graphics::CGEvent;
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect};
use std::cell::Cell;
use std::rc::Rc;

#[derive(Clone, Default)]
pub(crate) struct DragHeader(Rc<Cell<Option<Bounds<Pixels>>>>);

impl DragHeader {
    pub(crate) fn mark(&self, title: Div) -> Div {
        let region = self.0.clone();
        title.relative().cursor(CursorStyle::OpenHand).child(
            canvas(
                move |bounds, window, _| {
                    region.set(Some(bounds.intersect(&window.content_mask().bounds)));
                },
                |_, (), _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        )
    }

    pub(crate) fn contains(&self, x: f64, top: f64) -> bool {
        self.0.get().is_some_and(|bounds| {
            bounds.size.width > px(0.)
                && bounds.size.height > px(0.)
                && bounds.contains(&point(px(x as f32), px(top as f32)))
        })
    }
}

pub(crate) struct PanelDrag {
    origin: NSPoint,
    grab: NSPoint,
    moving: bool,
    snap: PanelSnap,
    guides: Guides,
}

impl PanelDrag {
    pub(crate) fn new(origin: NSPoint, grab: NSPoint) -> Self {
        Self {
            origin,
            grab,
            moving: false,
            snap: PanelSnap::default(),
            guides: Guides::default(),
        }
    }

    pub(crate) fn update(&mut self, window: &NSWindow, event: &NSEvent, mtm: MainThreadMarker) {
        // Always use the original grab point, even when the window has
        // stopped on a guide or several mouse events have been coalesced.
        // A polled mouse position may be ahead of the queued event. Use
        // the actual desktop location, including the final mouse-up.
        let mouse = event
            .CGEvent()
            .map_or_else(NSEvent::mouseLocation, |event| {
                CGEvent::unflipped_location(Some(&event))
            });
        let Some(origin) = self.desired(mouse) else {
            return;
        };
        let current = window.frame();
        let desired = NSRect::new(origin, current.size);
        let precise = event.modifierFlags().contains(NSEventModifierFlags::Option);
        let screen = (!precise)
            .then(|| select_screen(mtm, desired, None))
            .flatten();
        let target = if let Some(screen) = screen {
            let work = screen.visibleFrame();
            let target = self.align(desired, work);
            if event.r#type() == NSEventType::LeftMouseDragged {
                let lines = self.snap.guides([current.size.width, current.size.height]);
                self.guides.update(window, work, lines, mtm);
            }
            target
        } else {
            self.release_guides();
            origin
        };
        if current.origin != target {
            window.setFrameOrigin(target);
        }
    }

    pub(crate) fn release_guides(&mut self) {
        self.snap = PanelSnap::default();
        self.guides = Guides::default();
    }

    fn desired(&mut self, mouse: NSPoint) -> Option<NSPoint> {
        let raw = NSPoint::new(mouse.x - self.grab.x, mouse.y - self.grab.y);
        // A click with a little pointer jitter must not reposition the panel.
        self.moving |= (raw.x - self.origin.x).hypot(raw.y - self.origin.y) >= 3.;
        self.moving.then_some(raw)
    }

    fn align(&mut self, desired: NSRect, work: NSRect) -> NSPoint {
        // AppKit uses bottom-left origins with positive Y pointing up.
        let [x, y] = self.snap.align(
            [desired.origin.x, -desired.origin.y - desired.size.height],
            [work.origin.x, -work.origin.y - work.size.height],
            [
                work.origin.x + work.size.width - desired.size.width,
                -work.origin.y - desired.size.height,
            ],
            1.,
        );
        NSPoint::new(x, -y - desired.size.height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::size;
    use objc2_foundation::NSSize;

    #[test]
    fn only_the_measured_header_is_draggable() {
        let header = DragHeader::default();
        assert!(!header.contains(20., 18.));
        header.0.set(Some(Bounds::new(
            point(px(16.), px(16.)),
            size(px(348.), px(39.)),
        )));
        assert!(header.contains(20., 18.));
        assert!(header.contains(356., 52.));
        assert!(!header.contains(370., 40.)); // Toolbar button
        assert!(!header.contains(180., 70.)); // Question field
    }

    #[test]
    fn a_click_is_stationary_and_snap_never_changes_the_pointer_anchor() {
        let origin = NSPoint::new(-1300., -100.);
        let mut drag = PanelDrag::new(origin, NSPoint::new(120., 390.));
        assert_eq!(drag.desired(NSPoint::new(-1179., 292.)), None);
        let work = NSRect::new(NSPoint::new(-1600., -200.), NSSize::new(1600., 1000.));
        let mut at = |mouse| {
            let raw = drag.desired(mouse).unwrap();
            drag.align(NSRect::new(raw, NSSize::new(600., 400.)), work)
        };
        // The upper guide is 150 points down the 600 points of travel.
        assert_eq!(at(NSPoint::new(-985., 646.)), NSPoint::new(-1100., 250.));
        assert_eq!(at(NSPoint::new(-971., 635.)), NSPoint::new(-1100., 250.));
        assert_eq!(at(NSPoint::new(-962., 607.)), NSPoint::new(-1082., 217.));
        assert_eq!(at(NSPoint::new(-1479., 193.)), NSPoint::new(-1600., -200.));
    }
}
