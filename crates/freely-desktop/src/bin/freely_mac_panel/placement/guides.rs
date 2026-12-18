//! Two narrow strips behind the panel. They live only as long as the drag
//! that created them and never become key, intercept input or capture pixels.
use block2::RcBlock;
use freely_desktop::panel_snap::{Guide, SnapGuides};
use objc2::rc::Retained;
use objc2::runtime::Bool;
use objc2::MainThreadOnly;
use objc2_app_kit::{
    NSAccessibility, NSBackingStoreType, NSBezierPath, NSColor, NSImage, NSPanel, NSWindow,
    NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowOrderingMode, NSWindowStyleMask,
};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize};

const PITCH: f64 = 6.;

#[derive(Default)]
pub(super) struct Guides {
    vertical: Option<Strip>,
    horizontal: Option<Strip>,
}

impl Guides {
    pub(super) fn update(
        &mut self,
        panel: &NSWindow,
        work: NSRect,
        lines: SnapGuides,
        mtm: MainThreadMarker,
    ) {
        for (slot, line, vertical) in [
            (&mut self.vertical, lines.x, true),
            (&mut self.horizontal, lines.y, false),
        ] {
            let Some(line) = line else {
                *slot = None;
                continue;
            };
            // The shared geometry uses negative AppKit Y coordinates.
            let frame = strip_frame(work, line, vertical);
            let strip = slot.get_or_insert_with(|| Strip::new(panel, frame, line.snapped, mtm));
            if strip.frame != frame {
                strip.window.setFrame_display(frame, true);
                strip.frame = frame;
            }
            if strip.snapped != line.snapped {
                strip.window.setAlphaValue(alpha(line.snapped));
                strip.snapped = line.snapped;
            }
        }
    }
}

fn strip_frame(work: NSRect, line: Guide, vertical: bool) -> NSRect {
    let inset = |value: f64, start: f64, extent: f64| {
        (value - PITCH / 2.).clamp(start, (start + extent - PITCH).max(start))
    };
    let mut frame = work;
    if vertical {
        frame.origin.x = inset(line.position, work.origin.x, work.size.width);
        frame.size.width = PITCH;
    } else {
        frame.origin.y = inset(-line.position, work.origin.y, work.size.height);
        frame.size.height = PITCH;
    }
    frame
}

fn alpha(snapped: bool) -> f64 {
    if snapped {
        0.70
    } else {
        0.42
    }
}

struct Strip {
    window: Retained<NSPanel>,
    frame: NSRect,
    snapped: bool,
}

impl Strip {
    fn new(panel: &NSWindow, frame: NSRect, snapped: bool, mtm: MainThreadMarker) -> Self {
        let window = NSPanel::initWithContentRect_styleMask_backing_defer(
            NSPanel::alloc(mtm),
            frame,
            NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
            NSBackingStoreType::Buffered,
            false,
        );
        // The retained Rust owner closes and releases its own window.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setAnimationBehavior(NSWindowAnimationBehavior::None);
        window.setIgnoresMouseEvents(true);
        window.setAccessibilityElement(false);
        window.setExcludedFromWindowsMenu(true);
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::Transient
                | NSWindowCollectionBehavior::IgnoresCycle
                | NSWindowCollectionBehavior::FullScreenAuxiliary,
        );
        window.setHidesOnDeactivate(false);
        window.setOpaque(false);
        window.setHasShadow(false);
        window.setBackgroundColor(Some(&dot_pattern()));
        window.setAlphaValue(alpha(snapped));
        window.setLevel(panel.level());
        freely_platform_mac::capture_privacy::protect(&window);
        window.orderWindow_relativeTo(NSWindowOrderingMode::Below, panel.windowNumber());
        Self {
            window,
            frame,
            snapped,
        }
    }
}

impl Drop for Strip {
    fn drop(&mut self) {
        self.window.close();
    }
}

fn dot_pattern() -> Retained<NSColor> {
    let tile = NSSize::new(PITCH, PITCH);
    let draw = RcBlock::new(|_: NSRect| {
        // A fine dark rim keeps the light dots visible over white applications.
        for (radius, white, opacity) in [(1.45, 0., 0.36), (0.85, 0.94, 1.)] {
            let start = PITCH / 2. - radius;
            let rect = NSRect::new(
                NSPoint::new(start, start),
                NSSize::new(2. * radius, 2. * radius),
            );
            NSColor::colorWithWhite_alpha(white, opacity).setFill();
            NSBezierPath::bezierPathWithOvalInRect(rect).fill();
        }
        Bool::YES
    });
    let image = NSImage::imageWithSize_flipped_drawingHandler(tile, false, &draw);
    NSColor::colorWithPatternImage(&image)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guides_flip_y_and_stay_inside_the_selected_display() {
        let work = NSRect::new(NSPoint::new(-1600., -200.), NSSize::new(1600., 1000.));
        let line = |position| Guide {
            position,
            snapped: true,
        };
        let upper = strip_frame(work, line(-650.), false);
        assert_eq!(upper.origin.y + upper.size.height / 2., 650.);
        assert_eq!(upper.origin.x, work.origin.x);
        assert_eq!(upper.size.width, work.size.width);
        let right = strip_frame(work, line(0.), true);
        assert_eq!(right.origin.x + right.size.width, 0.);
        assert_eq!(right.origin.y, work.origin.y);
        assert_eq!(right.size.height, work.size.height);
        assert_eq!(strip_frame(work, line(200.), false).origin.y, -200.);
    }
}
