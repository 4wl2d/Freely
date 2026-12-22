//! Parts of the meeting's page that are built once their room is known. A
//! row that chooses what it has room for needs the width of its words, and
//! the page needs the height of what stands over it. Both exist only while
//! the window is laid out, after the panel's own `render` returned.
use super::Page;
use crate::windows_app::accessibility::Frame;
use crate::windows_app::view::style::Style as Look;
use crate::windows_app::SetupWindow;
use freely_desktop::page::Room;
use gpui::{
    div, point, px, relative, size, AnyElement, App, AvailableSpace, Bounds, Element, ElementId,
    Entity, GlobalElementId, InspectorElementId, IntoElement, LayoutId, Pixels, RenderOnce, Size,
    Style, Window,
};

/// What a late part needs to build a [`Page`] again.
#[derive(Clone)]
pub(super) struct Parts {
    pub(super) view: Entity<SetupWindow>,
    pub(super) frame: Option<Frame>,
    pub(super) style: Look,
}

impl Parts {
    /// Builds from the meeting as it is now, or nothing when it is over.
    pub(super) fn with<T: 'static>(
        &self,
        window: &mut Window,
        cx: &mut App,
        build: impl FnOnce(Page<'_>, &mut Window) -> T,
    ) -> Option<T> {
        let room = Room::of(window);
        self.view.update(cx, |view, cx| {
            let live = view.desktop.as_ref()?.meeting.as_ref()?;
            let page = Page {
                live,
                view,
                frame: self.frame.as_ref(),
                style: self.style,
                room,
                cx,
            };
            Some(build(page, window))
        })
    }
}

/// The height of `element` in a column of this width.
pub(super) fn height(element: AnyElement, width: f32, window: &mut Window, cx: &mut App) -> f32 {
    let mut element = element;
    let room = size(
        AvailableSpace::Definite(px(width)),
        AvailableSpace::MinContent,
    );
    element.layout_as_root(room, window, cx).height.into()
}

type BuildRow = Box<dyn FnOnce(Page<'_>, &mut Window) -> AnyElement>;

/// A row that measures its words before it is built.
#[derive(gpui::IntoElement)]
pub(super) struct Late {
    parts: Parts,
    build: BuildRow,
}

pub(super) fn late<E: IntoElement>(
    parts: Parts,
    build: impl FnOnce(Page<'_>, &mut Window) -> E + 'static,
) -> Late {
    Late {
        parts,
        build: Box::new(move |page, window| build(page, window).into_any_element()),
    }
}

impl RenderOnce for Late {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        self.parts
            .with(window, cx, self.build)
            .unwrap_or_else(|| div().into_any_element())
    }
}

type BuildPage = Box<dyn FnOnce(&Parts, Size<Pixels>, &mut Window, &mut App) -> AnyElement>;

/// Everything from here down to the voices, in one piece as wide as the
/// window. It scrolls inside, so the list around it never does.
pub(super) struct Fill {
    parts: Parts,
    build: Option<BuildPage>,
}

pub(super) fn fill(
    parts: Parts,
    build: impl FnOnce(&Parts, Size<Pixels>, &mut Window, &mut App) -> AnyElement + 'static,
) -> Fill {
    Fill {
        parts,
        build: Some(Box::new(build)),
    }
}

impl IntoElement for Fill {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Fill {
    type RequestLayoutState = ();
    type PrepaintState = Option<AnyElement>;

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
        // The room is not known yet. A page of no height cannot scroll.
        let style = Style {
            size: size(relative(1.).into(), px(1.).into()),
            ..Style::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        let view = window.content_mask().bounds;
        let origin = point(view.left(), bounds.top());
        let room = size(view.size.width, (view.bottom() - bounds.top()).max(px(0.)));
        let build = self.build.take()?;
        let mut page = build(&self.parts, room, window, cx);
        page.layout_as_root(room.map(AvailableSpace::Definite), window, cx);
        page.prepaint_at(origin, window, cx);
        Some(page)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        page: &mut Option<AnyElement>,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(page) = page {
            page.paint(window, cx);
        }
    }
}
