use crate::Message;
use block2::RcBlock;
use freely_platform_mac::panel::panel_display_identity;
use freely_storage::PanelGeometry;
use gpui::AsyncApp;
use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_app_kit::{
    NSApplicationDidChangeScreenParametersNotification, NSEvent, NSScreen, NSWindow,
};
use objc2_foundation::{MainThreadMarker, NSNotification, NSNotificationCenter, NSPoint, NSRect};
use std::ptr::NonNull;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;

const DRAG_POLL: Duration = Duration::from_millis(50);

pub(super) struct PanelPlacement {
    mtm: MainThreadMarker,
    compact: Option<PanelGeometry>,
    expanded: Option<PanelGeometry>,
    expanded_frame: Option<NSRect>,
    drag: Option<(u64, [f64; 2])>,
    revision: u64,
}

impl PanelPlacement {
    pub(super) fn new(
        mtm: MainThreadMarker,
        compact: Option<PanelGeometry>,
        expanded: Option<PanelGeometry>,
    ) -> Self {
        Self {
            mtm,
            compact: compact.filter(|geometry| !geometry.expanded && geometry.is_valid()),
            expanded: expanded.filter(|geometry| geometry.expanded && geometry.is_valid()),
            expanded_frame: None,
            drag: None,
            revision: 0,
        }
    }

    pub(super) fn restore(&mut self, window: &NSWindow, compact: bool) {
        let mut frame = window.frame();
        let saved = if compact {
            self.compact.as_ref()
        } else {
            self.expanded.as_ref()
        };
        if let Some(saved) = saved {
            frame = restored_frame(frame, saved, window.minSize());
        }
        if let Some(screen) = select_screen(self.mtm, frame, saved) {
            set_frame_if_changed(window, clamp_frame(frame, screen.visibleFrame()));
        }
        self.expanded_frame = (!compact).then(|| window.frame());
    }

    pub(super) fn displays_changed(&mut self, visible_window: Option<&NSWindow>) {
        self.drag = None;
        if let Some(window) = visible_window {
            let frame = window.frame();
            if let Some(screen) = select_screen(self.mtm, frame, None) {
                set_frame_if_changed(window, clamp_frame(frame, screen.visibleFrame()));
            }
            // Monitor recovery must not overwrite a placement on a detached display.
            if self.expanded_frame.is_some() {
                self.expanded_frame = Some(window.frame());
            }
        }
    }

    pub(super) fn drag_started(
        &mut self,
        origin: [f64; 2],
        cx: &AsyncApp,
        send: &UnboundedSender<Message>,
    ) {
        self.revision = self.revision.wrapping_add(1);
        self.drag = Some((self.revision, origin));
        schedule_drag_poll(cx, send, self.revision);
    }

    pub(super) fn poll_drag(
        &mut self,
        revision: u64,
        window: &NSWindow,
        cx: &AsyncApp,
        send: &UnboundedSender<Message>,
    ) -> Option<PanelGeometry> {
        if self.drag.is_none_or(|(active, _)| active != revision) {
            return None;
        }
        if left_pressed() {
            schedule_drag_poll(cx, send, revision);
            return None;
        }
        self.finish_placement(window)
    }

    pub(super) fn finish_placement(&mut self, window: &NSWindow) -> Option<PanelGeometry> {
        let frame = window.frame();
        let moved = self
            .drag
            .take()
            .is_some_and(|(_, origin)| [frame.origin.x, frame.origin.y] != origin);
        let resized = self
            .expanded_frame
            .is_some_and(|previous| previous.size != frame.size);
        if (!moved && !resized) || left_pressed() || !window.isVisible() || !window.isMovable() {
            return None;
        }
        let screen = select_screen(self.mtm, frame, None)?;
        let (display_id, display_uuid) = panel_display_identity(&screen)?;
        let frame = clamp_frame(frame, screen.visibleFrame());
        let geometry = PanelGeometry {
            display_id,
            expanded: self.expanded_frame.is_some(),
            x: frame.origin.x,
            y: frame.origin.y,
            width: frame.size.width,
            height: frame.size.height,
            display_uuid,
        };
        if !geometry.is_valid() {
            return None;
        }
        set_frame_if_changed(window, frame);
        if geometry.expanded {
            self.expanded = Some(geometry.clone());
            self.expanded_frame = Some(frame);
        } else {
            self.compact = Some(geometry.clone());
        }
        Some(geometry)
    }
}

fn restored_frame(
    mut frame: NSRect,
    saved: &PanelGeometry,
    minimum: objc2_foundation::NSSize,
) -> NSRect {
    // Compact height follows text size. Expanded dimensions are user-resizable.
    if saved.expanded {
        frame.size.width = saved.width.max(minimum.width);
        frame.size.height = saved.height.max(minimum.height);
    }
    frame.origin = NSPoint::new(saved.x, saved.y + saved.height - frame.size.height);
    frame
}

fn schedule_drag_poll(cx: &AsyncApp, send: &UnboundedSender<Message>, revision: u64) {
    let executor = cx.background_executor();
    let timer = executor.timer(DRAG_POLL);
    let send = send.clone();
    executor
        .spawn(async move {
            timer.await;
            let _ = send.send(Message::PollPanelDrag(revision));
        })
        .detach();
}

fn left_pressed() -> bool {
    NSEvent::pressedMouseButtons() & 1 != 0
}

fn select_screen(
    mtm: MainThreadMarker,
    frame: NSRect,
    preferred: Option<&PanelGeometry>,
) -> Option<Retained<NSScreen>> {
    let screens = NSScreen::screens(mtm);
    if let Some(preferred) = preferred {
        if let Some(screen) = screens.iter().find(|screen| {
            panel_display_identity(screen).is_some_and(|(id, uuid)| match &preferred.display_uuid {
                Some(wanted) => uuid
                    .as_deref()
                    .is_some_and(|uuid| wanted.eq_ignore_ascii_case(uuid)),
                None => id == preferred.display_id,
            })
        }) {
            return Some(screen);
        }
    }
    screens
        .iter()
        .map(|screen| (intersection_area(frame, screen.frame()), screen))
        .filter(|(area, _)| *area > 0.0)
        .max_by(|(a, _), (b, _)| a.total_cmp(b))
        .map(|(_, screen)| screen)
        .or_else(|| screens.firstObject())
}

fn intersection_area(a: NSRect, b: NSRect) -> f64 {
    let width =
        (a.origin.x + a.size.width).min(b.origin.x + b.size.width) - a.origin.x.max(b.origin.x);
    let height =
        (a.origin.y + a.size.height).min(b.origin.y + b.size.height) - a.origin.y.max(b.origin.y);
    width.max(0.0) * height.max(0.0)
}

fn clamp_frame(mut frame: NSRect, visible: NSRect) -> NSRect {
    frame.size.width = frame.size.width.min(visible.size.width);
    frame.size.height = frame.size.height.min(visible.size.height);
    frame.origin.x = frame.origin.x.clamp(
        visible.origin.x,
        (visible.origin.x + visible.size.width - frame.size.width).max(visible.origin.x),
    );
    frame.origin.y = frame.origin.y.clamp(
        visible.origin.y,
        (visible.origin.y + visible.size.height - frame.size.height).max(visible.origin.y),
    );
    frame
}

fn set_frame_if_changed(window: &NSWindow, frame: NSRect) {
    if frame != window.frame() {
        window.setFrame_display(frame, true);
    }
}

pub(super) struct ScreenChangeWatch {
    center: Retained<NSNotificationCenter>,
    observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

impl ScreenChangeWatch {
    pub(super) fn start(send: UnboundedSender<Message>) -> Self {
        let center = NSNotificationCenter::defaultCenter();
        let callback = RcBlock::new(move |_: NonNull<NSNotification>| {
            let _ = send.send(Message::DisplaysChanged);
        });
        // Native AppKit displays are read only from the main loop.
        let observer = unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(NSApplicationDidChangeScreenParametersNotification),
                None,
                None,
                &callback,
            )
        };
        Self { center, observer }
    }
}

impl Drop for ScreenChangeWatch {
    fn drop(&mut self) {
        unsafe { self.center.removeObserver(self.observer.as_ref()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_foundation::NSSize;

    #[test]
    fn expanded_dimensions_restore_without_reverting_compact_text_scale() {
        let mut saved = PanelGeometry {
            display_id: 2,
            display_uuid: None,
            x: -800.0,
            y: 120.0,
            width: 940.0,
            height: 640.0,
            expanded: true,
        };
        let current = NSRect::new(NSPoint::new(15.0, 26.0), NSSize::new(720.0, 192.0));
        let minimum = NSSize::new(520.0, 360.0);
        let restored = restored_frame(current, &saved, minimum);
        assert_eq!(
            restored,
            NSRect::new(NSPoint::new(-800.0, 120.0), NSSize::new(940.0, 640.0))
        );
        let available = NSRect::new(NSPoint::new(0.0, 24.0), NSSize::new(800.0, 600.0));
        assert_eq!(clamp_frame(restored, available), available);
        saved.expanded = false;
        saved.height = 128.0;
        assert_eq!(
            restored_frame(current, &saved, minimum),
            NSRect::new(NSPoint::new(-800.0, 56.0), current.size,)
        );
    }

    #[test]
    fn frame_on_removed_left_display_moves_inside_the_remaining_work_area() {
        let frame = NSRect::new(NSPoint::new(-900.0, 760.0), NSSize::new(720.0, 128.0));
        let screen = NSRect::new(NSPoint::new(0.0, 28.0), NSSize::new(800.0, 700.0));
        assert_eq!(intersection_area(frame, screen), 0.0);
        assert_eq!(
            clamp_frame(frame, screen),
            NSRect::new(NSPoint::new(0.0, 600.0), NSSize::new(720.0, 128.0))
        );
    }
}
