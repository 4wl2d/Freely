use super::SetupWindow;
use accesskit::{
    Action, ActionHandler, ActionRequest, ActivationHandler, Live, Node, NodeId, Rect, Role,
    TreeId, TreeInfo, TreeUpdate,
};
use accesskit_windows::SubclassingAdapter;
use freely_app::QuickAction;
use freely_core::SessionPhase;
use gpui::{canvas, px, Context, IntoElement, Styled, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use tokio::sync::mpsc;
use uuid::Uuid;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};

const ROOT: NodeId = NodeId(0);
const NODE_COUNT: usize = 6;

#[derive(Clone, Copy)]
pub(super) enum Target {
    Status,
    Hint,
    Say,
    Clarify,
    Summary,
    Answer,
}

impl Target {
    const ALL: [Self; NODE_COUNT] = [
        Self::Status,
        Self::Hint,
        Self::Say,
        Self::Clarify,
        Self::Summary,
        Self::Answer,
    ];

    fn action(self) -> Option<QuickAction> {
        match self {
            Self::Status | Self::Answer => None,
            Self::Hint => Some(QuickAction::Hint),
            Self::Say => Some(QuickAction::Say),
            Self::Clarify => Some(QuickAction::Clarify),
            Self::Summary => Some(QuickAction::Summary),
        }
    }

    fn id(self, generation: u64) -> NodeId {
        NodeId(generation * (NODE_COUNT as u64 + 1) + self as u64 + 1)
    }
}

impl From<QuickAction> for Target {
    fn from(action: QuickAction) -> Self {
        match action {
            QuickAction::Hint => Self::Hint,
            QuickAction::Say => Self::Say,
            QuickAction::Clarify => Self::Clarify,
            QuickAction::Summary => Self::Summary,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Scope {
    session: Uuid,
    compact: bool,
    can_invoke: bool,
}

#[derive(PartialEq)]
struct Sample {
    bounds: Rect,
    label: String,
    value: Option<String>,
}

#[derive(Default)]
struct Published {
    scope: Option<Scope>,
    generation: u64,
    samples: [Option<Sample>; NODE_COUNT],
}

impl Published {
    fn update(&mut self, scope: Option<Scope>, samples: [Option<Sample>; NODE_COUNT]) -> bool {
        if self.scope == scope && self.samples == samples {
            return false;
        }
        if self.scope.map(|scope| scope.session) != scope.map(|scope| scope.session) {
            self.generation += 1;
        }
        self.scope = scope;
        self.samples = samples;
        true
    }

    fn tree(&self) -> TreeUpdate {
        let mut root = Node::new(Role::Window);
        root.set_label("Freely");
        let mut children = Vec::new();
        if let Some(scope) = self.scope {
            for (target, sample) in Target::ALL.into_iter().zip(&self.samples) {
                let Some(sample) = sample else { continue };
                let mut node = Node::new(match target {
                    Target::Status => Role::Status,
                    Target::Answer => Role::Label,
                    _ => Role::Button,
                });
                node.set_label(sample.label.clone());
                node.set_bounds(sample.bounds);
                if let Some(value) = &sample.value {
                    // Narrator reads the Name of read-only text controls.
                    node.set_label(value.clone());
                    node.set_description(sample.label.clone());
                    node.set_value(value.clone());
                }
                if matches!(target, Target::Status) {
                    node.set_live(Live::Polite);
                }
                if target.action().is_some() {
                    if scope.can_invoke {
                        // The Windows adapter exposes AccessKit Click as UIA Invoke.
                        node.add_action(Action::Click);
                    } else {
                        node.set_disabled();
                    }
                }
                children.push((target.id(self.generation), node));
            }
        }
        root.set_children(children.iter().map(|(id, _)| *id).collect::<Vec<_>>());
        children.push((ROOT, root));
        TreeUpdate {
            nodes: children,
            tree: Some(TreeInfo::new(ROOT)),
            tree_id: TreeId::ROOT,
            // Nothing in this projection replaces GPUI's keyboard focus path.
            focus: ROOT,
        }
    }

    fn invoke(&self, target: NodeId, current: Scope) -> Option<QuickAction> {
        let scope = self.scope?;
        if !current.can_invoke || !scope.can_invoke || scope.session != current.session {
            return None;
        }
        Target::ALL
            .into_iter()
            .zip(&self.samples)
            .find_map(|(item, sample)| {
                (sample.is_some() && item.id(self.generation) == target)
                    .then(|| item.action())
                    .flatten()
            })
            .filter(|action| !current.compact || *action == QuickAction::Hint)
    }
}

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

struct Invoke(mpsc::Sender<NodeId>);

impl ActionHandler for Invoke {
    fn do_action(&mut self, request: ActionRequest) {
        if request.action == Action::Click && request.target_tree == TreeId::ROOT {
            // UI Automation may call this off the window thread.
            let _ = self.0.try_send(request.target_node);
        }
    }
}

pub(super) struct Bridge {
    hwnd: HWND,
    visible: Cell<bool>,
    adapter: RefCell<SubclassingAdapter>,
    published: Rc<RefCell<Published>>,
    frame_revision: Cell<u64>,
}

impl Drop for Bridge {
    fn drop(&mut self) {
        super::close_trace::mark("accesskit-adapter-dropping");
    }
}

impl Bridge {
    pub(super) fn attach(window: &Window, cx: &mut Context<SetupWindow>) -> Option<Rc<Self>> {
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
            hwnd,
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
        });
        cx.spawn_in(window, async move |view, cx| {
            while let Some(target) = requests.recv().await {
                if view
                    .update_in(cx, |view, window, cx| {
                        let action = view.accessibility_scope().and_then(|scope| {
                            let bridge = view.accessibility.as_ref()?;
                            if !is_visible(bridge.hwnd) {
                                return None;
                            }
                            Some((scope, bridge.published.borrow().invoke(target, scope)?))
                        });
                        if let Some((scope, action)) = action {
                            if scope.compact {
                                view.show_hint(window, cx);
                            } else {
                                view.request_quick_action(action, cx);
                            }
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

    pub(super) fn retire(&self) {
        self.next_frame();
        self.publish(None, Default::default());
    }

    pub(super) fn sync_visibility(&self) -> bool {
        let visible = is_visible(self.hwnd);
        let changed = self.visible.replace(visible) != visible;
        if changed && !visible {
            self.retire();
        }
        changed
    }

    fn publish(&self, scope: Option<Scope>, samples: [Option<Sample>; NODE_COUNT]) {
        let (scope, samples) = if scope.is_some() && !is_visible(self.hwnd) {
            (None, Default::default())
        } else {
            (scope, samples)
        };
        if self.published.borrow_mut().update(scope, samples) {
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
    fn accessibility_scope(&self) -> Option<Scope> {
        if self.display_ui_hidden()
            || self.hint_shortcut_editor.is_some()
            || self
                .display_share
                .as_ref()
                .is_some_and(|owner| owner.confirming)
        {
            return None;
        }
        let live = self.desktop.as_ref()?.meeting.as_ref()?;
        if live.confirm_end || live.saving {
            return None;
        }
        Some(Scope {
            session: live.status.session_id?,
            compact: live.is_compact(),
            can_invoke: live.has_answers
                && matches!(
                    live.status.phase,
                    SessionPhase::Running | SessionPhase::Recovering
                )
                && !live.screen_control.blocks_questions(),
        })
    }

    pub(super) fn accessibility_frame(&self) -> Option<Frame> {
        let bridge = self.accessibility.as_ref()?;
        Some(Frame(Rc::new(FrameState {
            bridge: Rc::downgrade(bridge),
            revision: bridge.next_frame(),
            scope: self.accessibility_scope(),
            samples: RefCell::new(Default::default()),
            scheduled: Cell::new(false),
        })))
    }
}

pub(super) struct Frame(Rc<FrameState>);

struct FrameState {
    bridge: Weak<Bridge>,
    revision: u64,
    scope: Option<Scope>,
    samples: RefCell<[Option<Sample>; NODE_COUNT]>,
    scheduled: Cell<bool>,
}

impl Frame {
    pub(super) fn marker(
        &self,
        target: Target,
        label: String,
        value: Option<String>,
    ) -> impl IntoElement + use<> {
        self.canvas(Some((target, label, value)))
    }

    pub(super) fn flush_marker(&self) -> impl IntoElement + use<> {
        self.canvas(None)
    }

    fn canvas(&self, fields: Option<(Target, String, Option<String>)>) -> impl IntoElement + use<> {
        let frame = self.0.clone();
        canvas(
            move |bounds, window, cx| {
                if let Some((target, label, value)) = fields.filter(|_| frame.scope.is_some()) {
                    let bounds = bounds.intersect(&window.content_mask().bounds);
                    if bounds.size.width > px(0.0) && bounds.size.height > px(0.0) {
                        // UIA positions are physical pixels relative to the HWND client origin.
                        let scale = f64::from(window.scale_factor());
                        let x = f64::from(f32::from(bounds.origin.x)) * scale;
                        let y = f64::from(f32::from(bounds.origin.y)) * scale;
                        let width = f64::from(f32::from(bounds.size.width)) * scale;
                        let height = f64::from(f32::from(bounds.size.height)) * scale;
                        frame.samples.borrow_mut()[target as usize] = Some(Sample {
                            bounds: Rect::new(x, y, x + width, y + height),
                            label,
                            value,
                        });
                    }
                }
                if !frame.scheduled.replace(true) {
                    window.defer(cx, move |_, _| {
                        if let Some(bridge) = frame.bridge.upgrade() {
                            if bridge.frame_revision.get() == frame.revision {
                                bridge.publish(frame.scope, frame.samples.take());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembered_uia_action_cannot_invoke_after_hide_or_session_change() {
        let scope = Scope {
            session: Uuid::new_v4(),
            compact: false,
            can_invoke: true,
        };
        let hint = || {
            let mut samples: [Option<Sample>; NODE_COUNT] = Default::default();
            samples[Target::Hint as usize] = Some(Sample {
                bounds: Rect::new(1., 2., 8., 9.),
                label: "Hint".to_owned(),
                value: None,
            });
            samples
        };
        let mut published = Published::default();
        assert!(published.update(Some(scope), hint()));
        let action = Target::Hint.id(published.generation);
        assert_eq!(published.invoke(action, scope), Some(QuickAction::Hint));
        let new_scope = Scope {
            session: Uuid::new_v4(),
            ..scope
        };
        assert_eq!(published.invoke(action, new_scope), None);
        assert!(published.update(None, Default::default()));
        assert_eq!(published.tree().nodes.len(), 1);
        assert_eq!(published.invoke(action, scope), None);
        assert!(published.update(Some(scope), hint()));
        assert_eq!(published.invoke(action, scope), None);
        assert_eq!(
            published.invoke(Target::Hint.id(published.generation), scope),
            Some(QuickAction::Hint)
        );
    }
}
