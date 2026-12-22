//! Scrolled text that begins and ends with a whole line while it rests.
//! The sky behind it has no single colour to fade into, so a line that the
//! edge would cut is left out until it is scrolled into sight.
use super::follow;
use super::whole_lines::{apart, paint_thumb};
use gpui::{
    canvas, div, prelude::*, px, size, AnyElement, App, AvailableSpace, Bounds, ContentMask, Div,
    Element, ElementId, GlobalElementId, HitboxBehavior, InspectorElementId, IntoElement, LayoutId,
    Pixels, ScrollHandle, TextLayout, Window,
};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// What a page of text is made of, noted while it is built and laid out.
#[derive(Clone, Default)]
pub struct Lines {
    texts: Rc<RefCell<Vec<TextLayout>>>,
    /// Buttons between the text, which are as whole as a line.
    boxes: Rc<RefCell<Vec<Bounds<Pixels>>>>,
    /// Buttons after the text that also stand somewhere in sight.
    spare: Rc<RefCell<Vec<Bounds<Pixels>>>>,
    /// Buttons that mean nothing without the words over them.
    owned: Rc<RefCell<Vec<Bounds<Pixels>>>>,
    /// The fills behind blocks of code.
    plates: Rc<RefCell<Vec<Bounds<Pixels>>>>,
    /// Where Read on left the text. It rests there too.
    turned: Rc<Cell<Option<Pixels>>>,
    /// Whether the page ends before the text does.
    goes_on: Rc<Cell<bool>>,
}

impl Lines {
    pub fn clear(&self) {
        self.texts.borrow_mut().clear();
        self.boxes.borrow_mut().clear();
        self.spare.borrow_mut().clear();
        self.owned.borrow_mut().clear();
        self.plates.borrow_mut().clear();
    }

    /// Notes a text once it has its place. This is a listener for
    /// `on_children_prepainted` of the element around the text: a text that
    /// was only built has no bounds to ask for.
    pub fn text(
        &self,
        layout: &TextLayout,
    ) -> impl Fn(Vec<Bounds<Pixels>>, &mut Window, &mut App) + 'static {
        let (texts, layout) = (self.texts.clone(), layout.clone());
        move |_, _, _| texts.borrow_mut().push(layout.clone())
    }

    pub fn boxes(&self, bounds: Vec<Bounds<Pixels>>) {
        self.boxes.borrow_mut().extend(bounds);
    }

    /// Notes buttons that are no reason to read on.
    pub fn spare(&self, bounds: Vec<Bounds<Pixels>>) {
        self.spare.borrow_mut().extend(bounds);
    }

    /// Notes the children of an element as buttons of the words over them.
    pub fn owned(&self) -> impl Fn(Vec<Bounds<Pixels>>, &mut Window, &mut App) + 'static {
        let owned = self.owned.clone();
        move |bounds, _, _| owned.borrow_mut().extend(bounds)
    }

    /// Notes the children of an element as fills with lines of their own.
    pub fn plates(&self) -> impl Fn(Vec<Bounds<Pixels>>, &mut Window, &mut App) + 'static {
        let plates = self.plates.clone();
        move |bounds, _, _| plates.borrow_mut().extend(bounds)
    }

    /// Whether a line under the page waits to be scrolled into sight.
    pub fn go_on(&self) -> bool {
        self.goes_on.get()
    }

    /// Turns to the next page of a text that shows between the edges of
    /// `view`. It begins with a whole line, and what stood in the last
    /// `overlap` points stays in sight.
    pub fn turn(&self, scroll: &ScrollHandle, overlap: f32) {
        let view = scroll.bounds();
        let by = next_page(
            (view.top().into(), view.bottom().into()),
            overlap,
            &self.spans().lines,
        );
        let offset = scroll.offset();
        let next = (offset.y - px(by)).max(-scroll.max_offset().height);
        scroll.set_offset(gpui::point(offset.x, next));
        self.turned.set(Some(next));
    }

    /// Brings what begins at `top` to the upper edge, as far as the text under
    /// it reaches by now. The page rests there. Returns where it stands.
    pub fn bring(&self, scroll: &ScrollHandle, top: Pixels) -> Pixels {
        let offset = scroll.offset();
        let by = top - scroll.bounds().top();
        let next = (offset.y - by).clamp(-scroll.max_offset().height, px(0.));
        scroll.set_offset(gpui::point(offset.x, next));
        self.turned.set(Some(next));
        next
    }

    fn rest(&self, scroll: &ScrollHandle) -> bool {
        rests(scroll)
            || self
                .turned
                .get()
                .is_some_and(|turned| (turned - scroll.offset().y).abs() < px(1.))
    }

    fn spans(&self) -> Spans {
        let spans = |bounds: &RefCell<Vec<Bounds<Pixels>>>| -> Vec<(f32, f32)> {
            let bounds = bounds.borrow();
            let span = |bounds: &Bounds<Pixels>| (bounds.top().into(), bounds.bottom().into());
            bounds.iter().map(span).collect()
        };
        let mut lines = Vec::new();
        for text in self.texts.borrow().iter() {
            let (bounds, line) = (text.bounds(), f32::from(text.line_height()));
            let count = (f32::from(bounds.size.height) / line).round() as usize;
            let top = f32::from(bounds.top());
            lines.extend(
                (0..count).map(|at| (top + at as f32 * line, top + (at + 1) as f32 * line)),
            );
        }
        Spans::new(
            lines,
            spans(&self.boxes),
            spans(&self.owned),
            spans(&self.spare),
            spans(&self.plates),
        )
    }
}

/// The top and bottom of what a page is made of, in window points.
#[derive(Default)]
struct Spans {
    /// Every line of text, and every button, which is as whole as a line.
    lines: Vec<(f32, f32)>,
    /// Those of them that are buttons.
    buttons: Vec<(f32, f32)>,
    /// A button like "Answer this" with the last line of its words.
    owned: Vec<(f32, f32)>,
    /// Those of the lines that are no reason to read on.
    spare: Vec<(f32, f32)>,
    plates: Vec<(f32, f32)>,
}

impl Spans {
    fn new(
        mut lines: Vec<(f32, f32)>,
        mut buttons: Vec<(f32, f32)>,
        owned: Vec<(f32, f32)>,
        spare: Vec<(f32, f32)>,
        plates: Vec<(f32, f32)>,
    ) -> Self {
        lines.extend(&buttons);
        buttons.extend(&owned);
        buttons.extend(&spare);
        let owned: Vec<_> = owned
            .iter()
            .map(|button| {
                let over = lines
                    .iter()
                    .filter(|line| line.1 <= button.0 + 1.)
                    .max_by(|one, other| one.1.total_cmp(&other.1));
                (over.map_or(button.0, |line| line.0), button.1)
            })
            .collect();
        lines.extend(&buttons);
        Self {
            lines,
            buttons,
            owned,
            spare,
            plates,
        }
    }

    /// Whether something that is only here does not fit above `bottom`.
    fn goes_on(&self, bottom: f32) -> bool {
        self.lines
            .iter()
            .any(|line| line.1 - SLACK > bottom && !self.spare.contains(line))
    }
}

/// A line may be cut by less than its own margin. A button has none: its fill
/// and its outline reach up to its edge.
const SLACK: f32 = 3.;

/// How far to scroll for the next page.
fn next_page(view: (f32, f32), overlap: f32, spans: &[(f32, f32)]) -> f32 {
    let last = view.1 - overlap;
    let first = spans
        .iter()
        .map(|line| line.0)
        .filter(|top| *top > view.0 + 1. && *top <= last)
        .fold(None, |first: Option<f32>, top| {
            Some(first.map_or(top, |first| first.max(top)))
        });
    // A page lower than the overlap still moves on.
    first.unwrap_or(last.max(view.0 + overlap)) - view.0
}

/// The top of the only line in `view`, which its foot cuts although there
/// would be room for it higher up. So it is once a message has taken room
/// from a page that Read on had turned.
fn sinks(view: (f32, f32), lines: &[(f32, f32)]) -> Option<f32> {
    let whole = |line: &&(f32, f32)| line.0 + SLACK >= view.0 && line.1 - SLACK <= view.1;
    if lines.iter().any(|line| whole(&line)) {
        return None;
    }
    lines
        .iter()
        .map(|line| line.0)
        .filter(|top| *top > view.0 + 1. && *top < view.1)
        .min_by(f32::total_cmp)
}

/// Moves the edges of `view` inwards until neither cuts a line. An edge
/// stays when that would take more than half of the text away.
fn trimmed(view: (f32, f32), spans: &Spans) -> (f32, f32) {
    /// The least height in which half a line can still be read.
    const LEAST: f32 = 16.;
    if view.1 - view.0 < LEAST {
        return (view.0, view.0);
    }
    let half = (view.1 - view.0) / 2.;
    let (mut top, mut bottom) = view;
    let lines = &spans.lines;
    let buttons = &spans.buttons;
    while let Some(line) = lines
        .iter()
        .find(|line| line.0 + SLACK < top && line.1 - SLACK > top)
        .or_else(|| {
            let mut buttons = buttons.iter().chain(&spans.owned);
            buttons.find(|button| button.0 + SLACK < top && button.1 > top)
        })
    {
        top = line.1;
    }
    while let Some(line) = lines
        .iter()
        .find(|line| line.0 + SLACK < bottom && line.1 - SLACK > bottom)
        .or_else(|| {
            let mut buttons = buttons.iter();
            buttons.find(|button| button.0 < bottom && button.1 - SLACK > bottom)
        })
    {
        bottom = line.0;
    }
    // The rim of a plate without a line in it is only a stroke.
    let shows = |plate: &(f32, f32)| {
        lines
            .iter()
            .any(|line| line.0 >= plate.0.max(top - SLACK) && line.1 <= plate.1.min(bottom + SLACK))
    };
    let (mut above, mut under) = (top, bottom);
    for plate in spans.plates.iter().filter(|plate| !shows(plate)) {
        if plate.0 < top && plate.1 > top {
            above = above.max(plate.1);
        }
        if plate.0 < bottom && plate.1 > bottom {
            under = under.min(plate.0);
        }
    }
    let (top, bottom) = (above, under);
    (
        if top - view.0 > half { view.0 } else { top },
        if view.1 - bottom > half {
            view.1
        } else {
            bottom
        },
    )
}

/// Whether the text stands at its beginning or its end.
pub fn rests(scroll: &ScrollHandle) -> bool {
    let offset = -scroll.offset().y;
    offset <= px(1.) || offset >= scroll.max_offset().height - px(1.)
}

/// Words in at most `rows` rows, the last of which ends with an ellipsis.
///
/// The text engine shortens what it measures to the first width it is given,
/// and keeps the ends of its styles there when more room comes later. Letters
/// of two bytes, such as Russian ones, may then be split, which stops the
/// app. So the words that take part in the layout are never shortened, and
/// the ones that are drawn are only laid out in their final width.
pub fn cut<E: IntoElement>(rows: usize, words: impl Fn() -> E + 'static) -> Div {
    let room = div()
        .invisible()
        .overflow_hidden()
        .line_clamp(rows)
        .child(words());
    let drawn = canvas(
        move |bounds, window, cx| {
            // Edges are rounded to whole pixels, which may take a part of one
            // from words that fit.
            let width = bounds.size.width + px(1.);
            let room = size(AvailableSpace::Definite(width), AvailableSpace::MinContent);
            let mut whole = div().w(width).child(words()).into_any_element();
            let height = whole.layout_as_root(room, window, cx).height;
            // The engine adds up single letters to see what fits. Together
            // they are narrower, so it would shorten words that have room.
            if height <= window.line_height() * rows as f32 + px(1.) {
                whole.prepaint_at(bounds.origin, window, cx);
                return whole;
            }
            let mut words = div()
                .w(bounds.size.width)
                .overflow_hidden()
                .text_ellipsis()
                .line_clamp(rows)
                .child(words())
                .into_any_element();
            words.layout_as_root(room, window, cx);
            words.prepaint_at(bounds.origin, window, cx);
            words
        },
        |_, mut words, window, cx| words.paint(window, cx),
    );
    div()
        .relative()
        .flex()
        .flex_col()
        .min_w_0()
        .child(room)
        .child(drawn.absolute().inset_0())
}

/// The content of the scroll area that `scroll` moves.
pub struct WholeLines {
    content: AnyElement,
    lines: Lines,
    scroll: ScrollHandle,
    thumb: bool,
}

pub fn whole_lines(content: AnyElement, lines: Lines, scroll: ScrollHandle) -> WholeLines {
    WholeLines {
        content,
        lines,
        scroll,
        thumb: false,
    }
}

impl WholeLines {
    /// A thumb at the edge says that there is more, where Read on would
    /// scroll away with the rest.
    pub fn thumb(mut self) -> Self {
        self.thumb = true;
        self
    }
}

impl IntoElement for WholeLines {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for WholeLines {
    type RequestLayoutState = ();
    /// The part of the page with whole lines, while the text rests.
    type PrepaintState = Option<ContentMask<Pixels>>;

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
        (self.content.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        // It scrolls by itself, so the list around it has no part in this.
        apart(|| {
            follow::within(&self.scroll, &mut self.content, window, cx);
        });
        let view = window.content_mask().bounds;
        let spans = self.lines.spans();
        let goes_on = spans.goes_on(view.bottom().into());
        if self.lines.goes_on.replace(goes_on) != goes_on {
            // Read on was built before the text had its place.
            window.on_next_frame(|window, _| window.refresh());
        }
        if !self.lines.rest(&self.scroll) {
            return None;
        }
        let edges = (view.top().into(), view.bottom().into());
        if let Some(top) = sinks(edges, &spans.lines).filter(|_| !rests(&self.scroll)) {
            self.lines.bring(&self.scroll, px(top));
            window.on_next_frame(|window, _| window.refresh());
        }
        let (top, bottom) = trimmed(edges, &spans);
        let part = |top: Pixels, bottom: Pixels| {
            Bounds::from_corners(
                gpui::point(view.left(), top),
                gpui::point(view.right(), bottom),
            )
        };
        // What is not drawn takes no clicks either.
        for left_out in [part(view.top(), px(top)), part(px(bottom), view.bottom())] {
            if left_out.size.height > px(0.) {
                window.insert_hitbox(left_out, HitboxBehavior::BlockMouseExceptScroll);
            }
        }
        Some(ContentMask {
            bounds: part(px(top), px(bottom)),
        })
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        whole: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_content_mask(whole.take(), |window| self.content.paint(window, cx));
        if self.thumb {
            paint_thumb(bounds, window);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_edges_move_to_whole_lines() {
        let lines = [(0., 24.), (24., 48.), (48., 72.), (86., 110.), (110., 134.)];
        let lines = text(&lines);
        // The last line that fits ends the text.
        assert_eq!(trimmed((0., 124.), &lines), (0., 110.));
        // An edge between two paragraphs stays where it is.
        assert_eq!(trimmed((0., 80.), &lines), (0., 80.));
        // Only the margin of a line is cut, so it stays.
        assert_eq!(trimmed((0., 132.), &lines), (0., 132.));
        assert_eq!(trimmed((30., 134.), &lines), (48., 134.));
    }

    #[test]
    fn a_name_beside_the_words_is_as_whole_as_they_are() {
        // The time under a name ends in the middle of the second line.
        let lines = text(&[(0., 24.), (24., 48.), (48., 72.), (0., 18.), (18., 36.)]);
        assert_eq!(trimmed((10., 200.), &lines), (48., 200.));
    }

    #[test]
    fn a_line_that_is_left_out_is_announced() {
        let lines = text(&[(0., 24.), (24., 48.), (48., 72.)]);
        // Two thirds of the last line would show, so it is left out.
        assert_eq!(trimmed((0., 64.), &lines), (0., 48.));
        assert!(lines.goes_on(64.));
        // Only its margin is missing.
        assert!(!lines.goes_on(70.));
        // Buttons after the text that are in sight elsewhere as well.
        let spare = Spans::new(
            lines.lines,
            Vec::new(),
            Vec::new(),
            vec![(76., 102.)],
            Vec::new(),
        );
        assert!(!spare.goes_on(74.));
        assert!(spare.goes_on(64.));
        assert_eq!(trimmed((0., 90.), &spare), (0., 76.));
    }

    #[test]
    fn the_next_page_begins_with_a_whole_line_and_keeps_the_last_ones() {
        let lines = [(0., 24.), (24., 48.), (48., 72.), (86., 110.), (110., 134.)];
        assert_eq!(next_page((0., 120.), 48., &lines), 48.);
        assert_eq!(next_page((0., 140.), 48., &lines), 86.);
        // One tall picture or a very low page: it moves on all the same.
        assert_eq!(next_page((0., 120.), 48., &[(0., 400.)]), 72.);
        assert_eq!(next_page((0., 40.), 48., &lines), 48.);
    }

    #[test]
    fn a_line_that_sinks_under_the_foot_is_brought_up() {
        // The gap between two paragraphs, and a line after it.
        let lines = [(0., 24.), (24., 48.), (62., 86.), (86., 110.)];
        assert_eq!(sinks((48., 80.), &lines), Some(62.));
        // It stands at the top now, and a lower page moves no further.
        assert_eq!(sinks((62., 94.), &lines), None);
        assert_eq!(sinks((62., 80.), &lines), None);
        assert_eq!(sinks((48., 90.), &lines), None);
    }

    #[test]
    fn a_small_page_shows_a_cut_line_rather_than_none() {
        let two = text(&[(0., 48.), (48., 96.)]);
        assert_eq!(trimmed((10., 60.), &two), (10., 48.));
        let one = text(&[(0., 48.)]);
        assert_eq!(trimmed((10., 40.), &one), (10., 40.));
        // A sliver of a line says nothing.
        assert_eq!(trimmed((10., 16.), &one), (10., 10.));
    }

    #[test]
    fn a_button_never_stands_without_its_words() {
        // A question of two lines, its button, and the reply after it.
        let page = Spans::new(
            vec![(0., 24.), (24., 48.), (94., 118.), (118., 142.)],
            Vec::new(),
            vec![(54., 80.)],
            Vec::new(),
            Vec::new(),
        );
        // The last line of the question would be cut, so its button goes too.
        assert_eq!(trimmed((30., 142.), &page), (80., 142.));
        assert_eq!(trimmed((24., 142.), &page), (24., 142.));
        // Under a question the page may end before the button.
        assert_eq!(trimmed((0., 60.), &page), (0., 54.));
    }

    #[test]
    fn no_strip_of_a_button_stays_at_an_edge() {
        let lines = || vec![(0., 24.), (94., 118.)];
        let button = || vec![(54., 80.)];
        let none = Vec::new;
        for page in [
            Spans::new(lines(), button(), none(), none(), none()),
            Spans::new(lines(), none(), button(), none(), none()),
            Spans::new(lines(), none(), none(), button(), none()),
        ] {
            // Only its lower outline would show, or only its upper one.
            assert_eq!(trimmed((78., 142.), &page), (80., 142.));
            assert_eq!(trimmed((79.5, 142.), &page), (80., 142.));
            assert_eq!(trimmed((0., 56.), &page), (0., 54.));
            assert_eq!(trimmed((0., 54.5), &page), (0., 54.));
            // It is all there, or all gone.
            assert_eq!(trimmed((0., 80.), &page), (0., 80.));
            assert_eq!(trimmed((80., 142.), &page), (80., 142.));
            // A line of text may still lose its margin.
            assert_eq!(trimmed((0., 116.), &page), (0., 116.));
        }
    }

    #[test]
    fn a_plate_shows_with_a_line_of_code_or_not_at_all() {
        // A paragraph, then a plate with two lines of code.
        let page = Spans::new(
            vec![(0., 24.), (24., 48.), (64., 85.), (85., 106.)],
            Vec::new(),
            Vec::new(),
            Vec::new(),
            vec![(56., 114.)],
        );
        assert_eq!(trimmed((0., 70.), &page), (0., 56.));
        assert_eq!(trimmed((0., 60.), &page), (0., 56.));
        assert_eq!(trimmed((0., 90.), &page), (0., 85.));
        assert_eq!(trimmed((108., 200.), &page), (114., 200.));
    }

    fn text(lines: &[(f32, f32)]) -> Spans {
        let none = Vec::new;
        Spans::new(lines.to_vec(), none(), none(), none(), none())
    }
}
