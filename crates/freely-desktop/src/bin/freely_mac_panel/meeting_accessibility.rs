use super::Message;
use freely_mac_host::protocol::{MeetingQuickAction, ShellAction};
use gpui::{canvas, px, Bounds, IntoElement, Pixels, Styled};
use objc2::rc::{Retained, Weak};
use objc2::{define_class, msg_send, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityButtonRole, NSAccessibilityGroupRole,
    NSAccessibilityLayoutChangedNotification, NSAccessibilityPostNotification,
    NSAccessibilityStaticTextRole, NSAccessibilityValueChangedNotification, NSButton, NSView,
    NSWindowOrderingMode,
};
use objc2_foundation::{ns_string, MainThreadMarker, NSPoint, NSRect, NSSize, NSString};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use tokio::sync::mpsc::UnboundedSender;

#[derive(Clone, Copy)]
pub(crate) enum Target {
    Status,
    Hint,
    Say,
    Clarify,
    Summary,
    Answer,
}

const NODE_COUNT: usize = 6;

impl Target {
    const ALL: [Self; NODE_COUNT] = [
        Self::Status,
        Self::Hint,
        Self::Say,
        Self::Clarify,
        Self::Summary,
        Self::Answer,
    ];

    fn action(self) -> Option<MeetingQuickAction> {
        match self {
            Self::Status | Self::Answer => None,
            Self::Hint => Some(MeetingQuickAction::Hint),
            Self::Say => Some(MeetingQuickAction::Say),
            Self::Clarify => Some(MeetingQuickAction::Clarify),
            Self::Summary => Some(MeetingQuickAction::Summary),
        }
    }

    fn identifier(self) -> &'static str {
        match self {
            Self::Status => "freely-meeting-status",
            Self::Hint => "freely-quick-hint",
            Self::Say => "freely-quick-say",
            Self::Clarify => "freely-quick-clarify",
            Self::Summary => "freely-quick-summary",
            Self::Answer => "freely-meeting-answer",
        }
    }
}

impl From<MeetingQuickAction> for Target {
    fn from(action: MeetingQuickAction) -> Self {
        match action {
            MeetingQuickAction::Hint => Self::Hint,
            MeetingQuickAction::Say => Self::Say,
            MeetingQuickAction::Clarify => Self::Clarify,
            MeetingQuickAction::Summary => Self::Summary,
        }
    }
}

struct Action {
    kind: MeetingQuickAction,
    send: UnboundedSender<Message>,
}

define_class!(
    #[unsafe(super(NSButton))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Action]
    struct ActionView;

    impl ActionView {
        #[unsafe(method(drawRect:))]
        fn draw(&self, _dirty_rect: NSRect) {
            // GPUI draws the button in this same rectangle.
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            false
        }

        #[unsafe(method(accessibilityPerformPress))]
        fn perform_press(&self) -> bool {
            let action = self.ivars();
            !self.isHiddenOrHasHiddenAncestor()
                && self.window().is_some_and(|window| window.isVisible())
                && action
                    .send
                    .send(Message::Action(ShellAction::QuickAction { action: action.kind }))
                    .is_ok()
        }
    }
);

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = [Retained<NSView>; NODE_COUNT]]
    pub(crate) struct MeetingAccessibility;

    impl MeetingAccessibility {
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> Option<Retained<NSView>> {
            // GPUI and the native editors own pointer input and keyboard focus.
            None
        }
    }
);

impl MeetingAccessibility {
    pub(super) fn install(
        content: &NSView,
        gpui_view: &NSView,
        mtm: MainThreadMarker,
        send: UnboundedSender<Message>,
    ) -> Retained<Self> {
        let nodes = Target::ALL.map(|target| {
            let (view, role) = match target.action() {
                Some(kind) => {
                    let view = ActionView::alloc(mtm).set_ivars(Action {
                        kind,
                        send: send.clone(),
                    });
                    let view: Retained<ActionView> =
                        unsafe { msg_send![super(view), initWithFrame: NSRect::ZERO] };
                    (view.into_super().into_super().into_super(), unsafe {
                        NSAccessibilityButtonRole
                    })
                }
                None => (
                    NSView::initWithFrame(NSView::alloc(mtm), NSRect::ZERO),
                    unsafe { NSAccessibilityStaticTextRole },
                ),
            };
            view.setAccessibilityElement(true);
            view.setAccessibilityRole(Some(role));
            view.setAccessibilityIdentifier(Some(&NSString::from_str(target.identifier())));
            view.setHidden(true);
            view
        });
        let group = Self::alloc(mtm).set_ivars(nodes);
        let group: Retained<Self> =
            unsafe { msg_send![super(group), initWithFrame: content.bounds()] };
        group.setAccessibilityElement(true);
        group.setAccessibilityRole(Some(unsafe { NSAccessibilityGroupRole }));
        group.setAccessibilityLabel(Some(ns_string!("Freely")));
        group.setAutoresizingMask(gpui_view.autoresizingMask());
        for view in group.ivars() {
            group.addSubview(view);
        }
        content.addSubview_positioned_relativeTo(
            &group,
            NSWindowOrderingMode::Above,
            Some(gpui_view),
        );
        group
    }

    pub(super) fn clear(&self) {
        self.publish(std::array::from_fn(|_| None));
    }

    fn publish(&self, frame: [Option<Sample>; NODE_COUNT]) {
        // A deferred render may outlive Hide. Never republish into an ordered-out window.
        let visible = self.window().is_some_and(|window| window.isVisible());
        let height = self.bounds().size.height;
        let mut layout_changed = false;
        for ((target, view), sample) in Target::ALL.into_iter().zip(self.ivars()).zip(frame) {
            let Some(sample) = sample.filter(|_| visible) else {
                if !view.isHidden() {
                    view.setHidden(true);
                    view.setAccessibilityLabel(None);
                    // The view never owns any other value type.
                    unsafe { view.setAccessibilityValue(None) };
                    layout_changed = true;
                }
                continue;
            };
            let rect = cocoa_frame(sample.bounds, height);
            if rect != view.frame() {
                view.setFrame(rect);
                layout_changed = true;
            }
            let label = NSString::from_str(&sample.label);
            if view.accessibilityLabel().as_deref() != Some(&*label) {
                view.setAccessibilityLabel(Some(&label));
            }
            if let Some(value) = sample.value {
                let value = NSString::from_str(&value);
                let previous = view
                    .accessibilityValue()
                    .and_then(|value| value.downcast::<NSString>().ok());
                if previous.as_deref() != Some(&*value) {
                    // AXStaticText exposes its text to VoiceOver through AXValue.
                    unsafe { view.setAccessibilityValue(Some(&value)) };
                    if matches!(target, Target::Status) && !view.isHidden() {
                        unsafe {
                            NSAccessibilityPostNotification(
                                view,
                                NSAccessibilityValueChangedNotification,
                            )
                        };
                    }
                }
            }
            if view.isHidden() {
                view.setHidden(false);
                layout_changed = true;
            }
        }
        if visible && layout_changed {
            // This event refreshes the tree without moving keyboard or VoiceOver focus.
            unsafe {
                NSAccessibilityPostNotification(self, NSAccessibilityLayoutChangedNotification)
            };
        }
    }
}

struct Sample {
    bounds: Bounds<Pixels>,
    label: String,
    value: Option<String>,
}

pub(crate) struct Frame(Rc<FrameState>);

struct FrameState {
    bridge: Weak<MeetingAccessibility>,
    samples: RefCell<[Option<Sample>; NODE_COUNT]>,
    scheduled: Cell<bool>,
}

impl Frame {
    pub(crate) fn new(bridge: Weak<MeetingAccessibility>) -> Self {
        Self(Rc::new(FrameState {
            bridge,
            samples: RefCell::new(std::array::from_fn(|_| None)),
            scheduled: Cell::new(false),
        }))
    }

    pub(crate) fn marker(
        &self,
        target: Target,
        label: String,
        value: Option<String>,
    ) -> impl IntoElement + use<> {
        let frame = self.0.clone();
        canvas(
            move |bounds, window, cx| {
                let bounds = bounds.intersect(&window.content_mask().bounds);
                if bounds.size.width > px(0.0) && bounds.size.height > px(0.0) {
                    frame.samples.borrow_mut()[target as usize] = Some(Sample {
                        bounds,
                        label,
                        value,
                    });
                }
                if !frame.scheduled.replace(true) {
                    window.defer(cx, move |_, _| {
                        if let Some(bridge) = frame.bridge.load() {
                            bridge.publish(frame.samples.take());
                        }
                    });
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }
}

fn cocoa_frame(bounds: Bounds<Pixels>, view_height: f64) -> NSRect {
    let x = f64::from(f32::from(bounds.origin.x));
    let y = f64::from(f32::from(bounds.origin.y));
    let width = f64::from(f32::from(bounds.size.width));
    let height = f64::from(f32::from(bounds.size.height));
    NSRect::new(
        NSPoint::new(x, view_height - y - height),
        NSSize::new(width, height),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, size};

    #[test]
    fn accessibility_frames_are_flipped_in_content_points() {
        let bounds = Bounds::new(point(px(24.0), px(60.0)), size(px(83.0), px(28.0)));
        let frame = cocoa_frame(bounds, 520.0);
        assert_eq!(frame.origin, NSPoint::new(24.0, 432.0));
        assert_eq!(frame.size, NSSize::new(83.0, 28.0));
    }
}
