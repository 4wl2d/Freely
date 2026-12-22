//! What a page scrolls to by itself. Tab goes to the controls below its edge
//! as well, and the page follows, so the control with the keyboard is always
//! in sight. So it does when rows open under the edge.
use super::MARGIN;
use gpui::{
    prelude::*, px, AnyElement, App, Bounds, Div, Element, ElementId, FocusHandle, GlobalElementId,
    InspectorElementId, LayoutId, Pixels, Point, ScrollHandle, Stateful, Window, WindowId,
};
use std::cell::RefCell;

/// A row or a control of a page. The handle only tells whether the keyboard
/// is in it: it takes no focus and is no stop for Tab.
struct Part {
    window: WindowId,
    handle: FocusHandle,
    bounds: Bounds<Pixels>,
    /// The list that holds it.
    list: Option<ScrollHandle>,
}

#[derive(Default)]
struct Parts {
    /// A window has started to draw, and what it showed before is gone with
    /// its first part.
    fresh: bool,
    /// The list that is being prepared.
    list: Option<ScrollHandle>,
    all: Vec<Part>,
    /// The list that was moved last, by its corner, and how far.
    left_at: Option<(Point<Pixels>, Pixels)>,
}

thread_local! {
    static PARTS: RefCell<Parts> = RefCell::default();
}

pub(super) fn begin() {
    PARTS.with_borrow_mut(|parts| parts.fresh = true);
}

/// Prepares what `scroll` moves.
pub(super) fn within(
    scroll: &ScrollHandle,
    area: &mut AnyElement,
    window: &mut Window,
    cx: &mut App,
) {
    let around = PARTS.with_borrow_mut(|parts| parts.list.replace(scroll.clone()));
    area.prepaint(window, cx);
    PARTS.with_borrow_mut(|parts| parts.list = around);
}

/// A part of a page that scrolls. A control in it that gets the keyboard is
/// brought into sight ([`show_keyboard`]). It keeps its place for as long as
/// the page shows it.
#[derive(IntoElement)]
pub struct Area {
    id: ElementId,
    area: Stateful<Div>,
    scroll: Option<ScrollHandle>,
}

/// `id` is that of `area`, which is a column.
pub fn area(id: impl Into<ElementId>, area: Stateful<Div>) -> Area {
    Area {
        id: id.into(),
        area,
        scroll: None,
    }
}

impl Area {
    /// The page moves the area as well.
    pub fn track_scroll(mut self, scroll: &ScrollHandle) -> Self {
        self.scroll = Some(scroll.clone());
        self
    }
}

impl RenderOnce for Area {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        let scroll = self.scroll.unwrap_or_else(|| {
            window.with_global_id(self.id, |id, window| {
                window.with_element_state(id, |kept: Option<ScrollHandle>, _| {
                    let kept = kept.unwrap_or_default();
                    (kept.clone(), kept)
                })
            })
        });
        let area = self.area.overflow_y_scroll().track_scroll(&scroll);
        Within {
            area: area.into_any_element(),
            scroll,
        }
    }
}

/// Tells the controls in `area` what moves them.
struct Within {
    area: AnyElement,
    scroll: ScrollHandle,
}

impl IntoElement for Within {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Within {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.area.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        within(&self.scroll, &mut self.area, window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.area.paint(window, cx);
    }
}

/// Notes the part whose element is being prepared.
pub fn note(bounds: Bounds<Pixels>, window: &mut Window, cx: &App) {
    let handle = cx.focus_handle();
    window.set_focus_handle(&handle, cx);
    let window = window.window_handle().window_id();
    PARTS.with_borrow_mut(|parts| {
        if std::mem::take(&mut parts.fresh) {
            parts.all.retain(|part| part.window != window);
        }
        let list = parts.list.clone();
        parts.all.push(Part {
            window,
            handle,
            bounds,
            list,
        });
    });
}

/// Moves `scroll` as little as it takes to show the control that has just
/// got the keyboard. Does nothing when that is elsewhere.
pub fn show_focused(scroll: &ScrollHandle, window: &Window, cx: &mut App) {
    if let Some((part, _)) = focused(window, cx) {
        follow(scroll, part);
    }
}

/// The same for whichever list holds that control.
pub fn show_keyboard(window: &Window, cx: &mut App) {
    if let Some((part, Some(list))) = focused(window, cx) {
        follow(&list, part);
    }
}

/// The part of the page that has the keyboard, and its list.
fn focused(window: &Window, cx: &mut App) -> Option<(Bounds<Pixels>, Option<ScrollHandle>)> {
    let id = window.window_handle().window_id();
    PARTS.with_borrow(|parts| {
        parts
            .all
            .iter()
            .filter(|part| part.window == id)
            // A row holds its mark, and is the taller of the two.
            .filter(|part| {
                part.handle.contains_focused(window, cx) || part.handle.within_focused(window, cx)
            })
            .max_by(|one, other| {
                let tall = |part: &Part| f32::from(part.bounds.size.height);
                tall(one).total_cmp(&tall(other))
            })
            .map(|part| (part.bounds, part.list.clone()))
    })
}

/// Moves `scroll` as little as it takes to show `parts`, which have just
/// opened and are being prepared.
pub fn show(scroll: &ScrollHandle, parts: Vec<Bounds<Pixels>>, window: &Window) {
    let all = parts.into_iter().reduce(|all, part| all.union(&part));
    if all.is_some_and(|all| follow(scroll, all)) {
        window.request_animation_frame();
    }
}

/// The same for the list whose content is being prepared.
pub fn show_here(parts: Vec<Bounds<Pixels>>, window: &Window) {
    if let Some(list) = PARTS.with_borrow(|parts| parts.list.clone()) {
        show(&list, parts, window);
    }
}

fn span(bounds: Bounds<Pixels>) -> (f32, f32) {
    (bounds.top().into(), bounds.bottom().into())
}

fn follow(scroll: &ScrollHandle, part: Bounds<Pixels>) -> bool {
    moved(scroll, way(span(scroll.bounds()), span(part)))
}

fn moved(scroll: &ScrollHandle, by: f32) -> bool {
    if by == 0. {
        return false;
    }
    let mut offset = scroll.offset();
    offset.y -= px(by);
    scroll.set_offset(offset);
    PARTS.with_borrow_mut(|parts| parts.left_at = Some((scroll.bounds().origin, offset.y)));
    true
}

/// Whether the list that is being prepared still stands where the page moved
/// it. It rests there, so its edges cut nothing.
pub(super) fn left_here() -> bool {
    PARTS.with_borrow(|parts| {
        let list = parts.list.as_ref();
        list.zip(parts.left_at).is_some_and(|(list, (corner, at))| {
            list.bounds().origin == corner && (list.offset().y - at).abs() < px(1.)
        })
    })
}

/// The focus ring around a control, in points.
pub(super) const RING: f32 = 2.;

/// `shown` with the ring of the control that has the keyboard and stands at
/// one of its edges, as far as `view` goes.
pub(super) fn with_ring(
    shown: (f32, f32),
    view: (f32, f32),
    window: &Window,
    cx: &mut App,
) -> (f32, f32) {
    match focused(window, cx) {
        Some((part, _)) => ringed(shown, view, span(part)),
        None => shown,
    }
}

fn ringed(shown: (f32, f32), view: (f32, f32), part: (f32, f32)) -> (f32, f32) {
    let touches = |gap: f32| (-1. ..=RING).contains(&gap);
    (
        if touches(part.0 - shown.0) {
            (part.0 - RING).max(view.0).min(shown.0)
        } else {
            shown.0
        },
        if touches(shown.1 - part.1) {
            (part.1 + RING).min(view.1).max(shown.1)
        } else {
            shown.1
        },
    )
}

/// How far `view` has to go down to show `part`. The top of one that is too
/// tall is worth more than its end.
fn way(view: (f32, f32), part: (f32, f32)) -> f32 {
    let (top, bottom) = (part.0 - MARGIN, part.1 + MARGIN);
    if top < view.0 {
        top - view.0
    } else {
        (bottom - view.1).min(top - view.0).max(0.)
    }
}

#[cfg(test)]
mod tests {
    use super::{left_here, moved, ringed, way, PARTS};
    use gpui::{point, px, ScrollHandle};

    #[test]
    fn a_list_rests_where_the_page_left_it() {
        let list = ScrollHandle::new();
        PARTS.with_borrow_mut(|parts| parts.list = Some(list.clone()));
        assert!(!left_here());
        moved(&list, 40.);
        assert!(left_here());
        // The person goes on from there.
        list.set_offset(point(px(0.), px(-52.)));
        assert!(!left_here());
    }

    #[test]
    fn the_ring_of_the_row_at_the_edge_shows_whole() {
        let view = (100., 300.);
        // The rows under this one are left out.
        assert_eq!(ringed((100., 251.), view, (200., 250.)), (100., 252.));
        assert_eq!(ringed((149., 300.), view, (150., 200.)), (148., 300.));
        // It does not reach out of the list, nor from inside to its edge.
        assert_eq!(ringed((100., 300.), view, (250., 299.)), (100., 300.));
        assert_eq!(ringed((100., 251.), view, (150., 200.)), (100., 251.));
    }

    #[test]
    fn a_page_follows_the_keyboard_only_as_far_as_it_has_to() {
        let view = (100., 300.);
        assert_eq!(way(view, (150., 180.)), 0.);
        assert_eq!(way(view, (290., 330.)), 33.);
        assert_eq!(way(view, (60., 90.)), -43.);
        // What does not fit begins at the top.
        assert_eq!(way(view, (250., 600.)), 147.);
    }
}
