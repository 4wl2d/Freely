//! The speaker beside a turn. The name stays in sight while the first lines
//! of a long turn are scrolled away, so words never stand without a voice.
use super::text_lines::rests;
use crate::theme::text::reading_line;
use gpui::{
    point, px, AnyElement, App, Bounds, Display, Element, ElementId, FlexDirection,
    GlobalElementId, InspectorElementId, IntoElement, LayoutId, Pixels, Rems, ScrollHandle, Style,
    Window,
};

/// The name and the time under it. They stand in one column as tall as the
/// words of the turn.
pub struct Beside {
    pub name: AnyElement,
    pub time: AnyElement,
    pub width: Rems,
    /// The scroll area that moves the turn.
    pub scroll: ScrollHandle,
}

/// Where the name stands in a turn that is `height` tall, and whether the
/// time has room under it. The first `above` points are out of sight and
/// `own` is the height of the two together. The name starts beside the first
/// whole `line`, or the last one of the turn. Text that `rests` leaves cut
/// lines out, and then a time without words would remain of a short turn.
fn place(above: f32, height: f32, line: f32, own: f32, rests: bool) -> (f32, bool) {
    /// A line may be cut by less than its own margin.
    const SLACK: f32 = 3.;
    let first = ((above - SLACK) / line).ceil().max(0.);
    let last = ((height / line).floor() - 1.).max(0.);
    let top = first.min(last) * line;
    let gone = rests && first > last;
    (top, !gone && (top == 0. || top + own <= height))
}

impl IntoElement for Beside {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Beside {
    type RequestLayoutState = [LayoutId; 2];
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
    ) -> (LayoutId, [LayoutId; 2]) {
        let parts = [&mut self.name, &mut self.time].map(|part| part.request_layout(window, cx));
        let mut style = Style {
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            flex_shrink: 0.,
            ..Style::default()
        };
        style.size.width = self.width.into();
        (window.request_layout(style, parts, cx), parts)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        parts: &mut [LayoutId; 2],
        window: &mut Window,
        cx: &mut App,
    ) {
        let above = self.scroll.bounds().top() - bounds.top();
        let own = window.layout_bounds(parts[1]).bottom() - bounds.top();
        let line = reading_line().to_pixels(window.rem_size());
        let (top, timed) = place(
            above.into(),
            bounds.size.height.into(),
            line.into(),
            own.into(),
            rests(&self.scroll),
        );
        let down = |by: Pixels| point(px(0.), by);
        window.with_element_offset(down(px(top)), |window| self.name.prepaint(window, cx));
        // Without room under the name the time waits over the turn, out of
        // sight with the lines that were scrolled away.
        let time = if timed { px(top) } else { -own };
        window.with_element_offset(down(time), |window| self.time.prepaint(window, cx));
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut [LayoutId; 2],
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.name.paint(window, cx);
        self.time.paint(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::place;

    #[test]
    fn a_name_stays_beside_the_first_whole_line_of_a_long_turn() {
        // Six lines of 24 points. The name and the time take 39.
        let at = |above| place(above, 144., 24., 39., true);
        assert_eq!(at(-300.), (0., true));
        assert_eq!(at(0.), (0., true));
        // A cut within the margin of a line leaves the line whole.
        assert_eq!(at(2.), (0., true));
        assert_eq!(at(10.), (24., true));
        assert_eq!(at(50.), (48., true));
        // The last line has room for the name alone.
        assert_eq!(at(110.), (120., false));
        // The turn has left, and the name does not stand on the next one.
        assert_eq!(at(400.), (120., false));
    }

    #[test]
    fn a_short_turn_keeps_its_name_and_time_together() {
        // One line is lower than the name with its time.
        assert_eq!(place(0., 39., 24., 39., true), (0., true));
        assert_eq!(place(20., 48., 24., 39., true), (24., false));
        // They leave with the line, unless the text is on its way.
        assert_eq!(place(20., 39., 24., 39., true), (0., false));
        assert_eq!(place(20., 39., 24., 39., false), (0., true));
    }
}
