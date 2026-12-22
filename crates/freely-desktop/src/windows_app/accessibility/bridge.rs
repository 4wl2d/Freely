//! Collect clipped controls from a single painted GPUI frame, then publish
//! that frame as a unit. The native adapter can outlive the root view.
use super::tree::{empty_samples, record_fixed, Disclosure, Published, Sample, State, NODE_COUNT};
use super::{Choice, Invocation, Scope, SetupWindow, Target};
use accesskit::{
    Action, ActionHandler, ActionRequest, ActivationHandler, NodeId, Rect, TreeId, TreeUpdate,
};
use accesskit_windows::SubclassingAdapter;
use freely_desktop::kit::Mark;
use gpui::{canvas, px, Context, IntoElement, Styled, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use tokio::sync::mpsc;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};

struct Activation {
    hwnd: HWND,
    published: Rc<RefCell<Published>>,
}

impl ActivationHandler for Activation {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        Some(if is_visible(self.hwnd) {
            self.published.borrow().tree()
        } else {
            Published::default().tree()
        })
    }
}

struct Invoke(mpsc::Sender<(NodeId, Action)>);

impl ActionHandler for Invoke {
    fn do_action(&mut self, request: ActionRequest) {
        // Invoke sends Click. A disclosure has no Invoke pattern once it
        // reads as expanded or collapsed: its ExpandCollapse pattern sends
        // Expand or Collapse instead.
        if matches!(
            request.action,
            Action::Click | Action::Expand | Action::Collapse
        ) && request.target_tree == TreeId::ROOT
        {
            // UI Automation may call this off the window thread.
            let _ = self.0.try_send((request.target_node, request.action));
        }
    }
}

pub(in crate::windows_app) struct Bridge {
    hwnd: HWND,
    visible: Cell<bool>,
    adapter: RefCell<SubclassingAdapter>,
    published: Rc<RefCell<Published>>,
    frame_revision: Cell<u64>,
    published_revision: Cell<u64>,
}

impl Drop for Bridge {
    fn drop(&mut self) {
        crate::windows_app::close_trace::mark("accesskit-adapter-dropping");
    }
}

impl Bridge {
    // Test-only observation of the last clipped frame, without sending system
    // input to the disabled hosted fixture or changing the active application.
    #[cfg(test)]
    pub(in crate::windows_app) fn painted_buttons(&self) -> Vec<String> {
        self.published
            .borrow()
            .tree()
            .nodes
            .into_iter()
            .filter_map(|(_, node)| {
                node.supports_action(Action::Click)
                    .then(|| node.label().map(str::to_owned))
                    .flatten()
            })
            .collect()
    }

    pub(in crate::windows_app) fn attach(
        window: &Window,
        cx: &mut Context<SetupWindow>,
    ) -> Option<Rc<Self>> {
        let RawWindowHandle::Win32(raw) = HasWindowHandle::window_handle(window).ok()?.as_raw()
        else {
            return None;
        };
        let hwnd = HWND(raw.hwnd.get() as *mut _);
        if unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return None;
        }
        let published = Rc::new(RefCell::new(Published::default()));
        let (send, mut requests) = mpsc::channel(8);
        let adapter = SubclassingAdapter::new(
            accesskit_windows::HWND(hwnd.0),
            Activation {
                hwnd,
                published: published.clone(),
            },
            Invoke(send),
        );
        let bridge = Rc::new(Self {
            hwnd,
            visible: Cell::new(false),
            adapter: RefCell::new(adapter),
            published,
            frame_revision: Cell::new(0),
            published_revision: Cell::new(0),
        });
        cx.spawn_in(window, async move |view, cx| {
            while let Some((target, request)) = requests.recv().await {
                if view
                    .update_in(cx, |view, window, cx| {
                        if let Some(action) = view.accessible_action(window, cx, target, request) {
                            action.apply(view, window, cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        Some(bridge)
    }

    fn next_frame(&self) -> u64 {
        let revision = self.frame_revision.get() + 1;
        self.frame_revision.set(revision);
        revision
    }

    pub(in crate::windows_app) fn retire(&self) {
        self.next_frame();
        self.publish(None, empty_samples(), Vec::new());
    }

    pub(in crate::windows_app) fn sync_visibility(&self) -> bool {
        let visible = is_visible(self.hwnd);
        let changed = self.visible.replace(visible) != visible;
        if changed && !visible {
            self.retire();
        }
        changed
    }

    fn publish(
        &self,
        scope: Option<Scope>,
        samples: [Option<Sample>; NODE_COUNT],
        choices: Vec<(Option<Choice>, Sample)>,
    ) {
        self.published_revision.set(self.frame_revision.get());
        let (scope, samples) = if scope.is_some() && !is_visible(self.hwnd) {
            (None, empty_samples())
        } else {
            (scope, samples)
        };
        let changed = {
            let mut published = self.published.borrow_mut();
            let show_choices = matches!(
                scope,
                Some(
                    Scope::Meeting(_)
                        | Scope::EndDialog(_)
                        | Scope::Setup(_)
                        | Scope::Actions
                        | Scope::PrivacyOnly
                )
            );
            let changed = published.update(scope, samples);
            published.update_choices(if show_choices { choices } else { Vec::new() }) || changed
        };
        if changed {
            // Do not hold either RefCell borrow when raising events.
            let events = self
                .adapter
                .borrow_mut()
                .update_if_active(|| self.published.borrow().tree());
            if let Some(events) = events {
                events.raise();
            }
        }
    }
}

fn is_visible(hwnd: HWND) -> bool {
    unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() }
}

impl SetupWindow {
    fn accessible_action(
        &self,
        window: &Window,
        cx: &Context<Self>,
        target: NodeId,
        request: Action,
    ) -> Option<Invocation> {
        let scope = self.accessibility_scope(window, cx)?;
        let bridge = self.accessibility_bridge(window)?;
        if !is_visible(bridge.hwnd) {
            return None;
        }
        let action = bridge
            .published
            .borrow()
            .invoke_action(target, request, &scope)?;
        // Existing quick actions may be initiated while the call has focus.
        // All edits and approvals require the active window's completed frame.
        if !matches!(action, Invocation::Meeting { .. })
            && (!window.is_window_active()
                || bridge.published_revision.get() != bridge.frame_revision.get())
        {
            return None;
        }
        Some(action)
    }

    fn accessibility_bridge(&self, window: &Window) -> Option<&Rc<Bridge>> {
        if self.primary_window(window) {
            self.accessibility.as_ref()
        } else {
            self.settings_for_window(window)
                .map(|settings| &settings.accessibility)
        }
    }

    pub(in crate::windows_app) fn accessibility_frame(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<Frame> {
        let bridge = self.accessibility_bridge(window)?;
        Some(Frame(Rc::new(FrameState {
            bridge: Rc::downgrade(bridge),
            revision: bridge.next_frame(),
            scope: self.accessibility_scope(window, cx),
            samples: RefCell::new(empty_samples()),
            choices: RefCell::default(),
            scheduled: Cell::new(false),
        })))
    }
}

#[derive(Clone)]
pub(in crate::windows_app) struct Frame(Rc<FrameState>);

struct FrameState {
    bridge: Weak<Bridge>,
    revision: u64,
    scope: Option<Scope>,
    samples: RefCell<[Option<Sample>; NODE_COUNT]>,
    choices: RefCell<Vec<(Option<Choice>, Sample)>>,
    scheduled: Cell<bool>,
}

enum Marker {
    Fixed(Target),
    Choice(Option<Choice>),
}

struct Fields {
    marker: Marker,
    label: String,
    value: Option<String>,
    state: State,
}

impl Frame {
    pub(in crate::windows_app) fn marker(
        &self,
        target: Target,
        label: String,
        value: Option<String>,
    ) -> impl IntoElement + use<> {
        self.canvas(Some(Fields {
            marker: Marker::Fixed(target),
            label,
            value,
            state: State::default(),
        }))
    }

    /// A fixed button that GPUI painted without a click handler. Its name
    /// stays readable, UI Automation reports IsEnabled false and an Invoke
    /// is refused.
    pub(in crate::windows_app) fn disabled_marker(
        &self,
        target: Target,
        label: String,
    ) -> impl IntoElement + use<> {
        self.canvas(Some(Fields {
            marker: Marker::Fixed(target),
            label,
            value: None,
            state: State::DISABLED,
        }))
    }

    /// A fixed row that also reads its mark: a radio row as a selected or
    /// unselected radio button, a check row as a checked or unchecked check
    /// box. A disclosure row stays a button.
    pub(in crate::windows_app) fn row_marker(
        &self,
        target: Target,
        label: String,
        mark: Mark,
        selected: bool,
    ) -> impl IntoElement + use<> {
        self.canvas(Some(Fields {
            marker: Marker::Fixed(target),
            label,
            value: None,
            state: State::marked(mark, selected),
        }))
    }

    /// The same with the small print of the row, which stays out of its name
    /// and is read as its description.
    pub(in crate::windows_app) fn explained_row_marker(
        &self,
        target: Target,
        label: String,
        help: Option<String>,
        mark: Mark,
        selected: bool,
    ) -> impl IntoElement + use<> {
        self.canvas(Some(Fields {
            marker: Marker::Fixed(target),
            label,
            value: help,
            state: State::marked(mark, selected),
        }))
    }

    /// A fixed button that opens and closes a list under it. It reads as
    /// expanded or collapsed, and its node stays the same while it does.
    pub(in crate::windows_app) fn disclosure_marker(
        &self,
        target: Target,
        label: String,
        disclosure: Disclosure,
        expanded: bool,
    ) -> impl IntoElement + use<> {
        self.canvas(Some(Fields {
            marker: Marker::Fixed(target),
            label,
            value: None,
            state: State::disclosure(disclosure, expanded),
        }))
    }

    pub(in crate::windows_app) fn choice_marker(
        &self,
        label: String,
        choice: Option<Choice>,
    ) -> impl IntoElement + use<> {
        self.canvas(Some(Fields {
            marker: Marker::Choice(choice),
            label,
            value: None,
            state: State::default(),
        }))
    }

    /// A painted choice GPUI drew without a click handler. Its name stays
    /// readable, UI Automation reports IsEnabled false and an Invoke is
    /// refused.
    pub(in crate::windows_app) fn disabled_choice_marker(
        &self,
        label: String,
        choice: Choice,
    ) -> impl IntoElement + use<> {
        self.canvas(Some(Fields {
            marker: Marker::Choice(Some(choice)),
            label,
            value: None,
            state: State::DISABLED,
        }))
    }

    /// A painted choice row that also reads its mark, as `row_marker` does.
    pub(in crate::windows_app) fn choice_row_marker(
        &self,
        label: String,
        choice: Choice,
        mark: Mark,
        selected: bool,
    ) -> impl IntoElement + use<> {
        self.canvas(Some(Fields {
            marker: Marker::Choice(Some(choice)),
            label,
            value: None,
            state: State::marked(mark, selected),
        }))
    }

    pub(in crate::windows_app) fn flush_marker(&self) -> impl IntoElement + use<> {
        self.canvas(None)
    }

    fn canvas(&self, fields: Option<Fields>) -> impl IntoElement + use<> {
        let frame = self.0.clone();
        canvas(
            move |bounds, window, cx| {
                if let Some(Fields {
                    marker: target,
                    label,
                    value,
                    state,
                }) = fields.filter(|_| frame.scope.is_some())
                {
                    let bounds = bounds.intersect(&window.content_mask().bounds);
                    if bounds.size.width > px(0.0) && bounds.size.height > px(0.0) {
                        // UIA positions are physical pixels relative to the HWND client origin.
                        let scale = f64::from(window.scale_factor());
                        let x = f64::from(f32::from(bounds.origin.x)) * scale;
                        let y = f64::from(f32::from(bounds.origin.y)) * scale;
                        let width = f64::from(f32::from(bounds.size.width)) * scale;
                        let height = f64::from(f32::from(bounds.size.height)) * scale;
                        let sample = Sample {
                            bounds: Rect::new(x, y, x + width, y + height),
                            label,
                            value,
                            state,
                        };
                        match target {
                            Marker::Fixed(target) => record_fixed(
                                &mut frame.samples.borrow_mut(),
                                &mut frame.choices.borrow_mut(),
                                frame
                                    .scope
                                    .as_ref()
                                    .is_some_and(Scope::reads_in_paint_order),
                                target,
                                sample,
                            ),
                            Marker::Choice(choice) => {
                                frame.choices.borrow_mut().push((choice, sample))
                            }
                        }
                    }
                }
                if !frame.scheduled.replace(true) {
                    window.defer(cx, move |_, _| {
                        if let Some(bridge) = frame.bridge.upgrade() {
                            if bridge.frame_revision.get() == frame.revision {
                                let samples = frame.samples.replace(empty_samples());
                                bridge.publish(frame.scope.clone(), samples, frame.choices.take());
                            }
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
