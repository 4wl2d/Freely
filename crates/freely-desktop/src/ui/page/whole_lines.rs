//! A list that ends with a whole line while it rests. The sky behind it has
//! no single colour to fade into, so a line or a control that the edge would
//! cut is left out until it is scrolled into sight.
//!
//! A thin thumb at the panel's edge says that there is more.
use super::{follow, theme};
use crate::theme::space;
use gpui::{
    div, fill, point, prelude::*, px, rems, size, AbsoluteLength, AnyElement, App, AvailableSpace,
    Bounds, ContentMask, Div, Element, ElementId, GlobalElementId, HitboxBehavior,
    InspectorElementId, LayoutId, Pixels, Rems, Window,
};
use std::cell::RefCell;

/// A line of text has as much margin above and below it, in points. The edge
/// of a list may cut that off. What has no margin of its own reaches as far
/// beyond itself to stay whole.
pub const MARGIN: f32 = 3.;

/// The most blank room between two parts, or around them.
const BLANK: f32 = 20.;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Part {
    /// A line of text, or a control.
    Line,
    /// A row's mark, in the middle of its height.
    Mark,
    /// A row with its margins.
    Row,
    /// The name of the rows under it.
    Heading,
    /// A row whose words and controls are parts of their own.
    Block,
}

/// The top and bottom of a part of a list, in window points.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Span {
    top: f32,
    bottom: f32,
    part: Part,
}

impl Span {
    fn of(bounds: Bounds<Pixels>, part: Part) -> Self {
        Self {
            top: bounds.top().into(),
            bottom: bounds.bottom().into(),
            part,
        }
    }
}

thread_local! {
    /// What the list that is being laid out is made of. None outside a list,
    /// as in Settings, which shows some of the same rows.
    static SPANS: RefCell<Option<Vec<Span>>> = const { RefCell::new(None) };
}

/// Lays out what scrolls inside a list without telling the list about it.
pub(super) fn apart(prepaint: impl FnOnce()) {
    let list = SPANS.take();
    prepaint();
    SPANS.set(list);
}

fn note(spans: impl IntoIterator<Item = Span>) {
    SPANS.with_borrow_mut(|list| {
        if let Some(list) = list {
            list.extend(spans);
        }
    });
}

/// Notes a line of text that an element sets by itself, such as a field to
/// write in.
pub fn text_line(bounds: Bounds<Pixels>) {
    note([Span::of(bounds, Part::Line)]);
}

/// Text in a list, with the size it is set in. Its line height is that of
/// the element around it, so set that there.
pub struct Lines {
    build: Box<dyn Fn() -> AnyElement>,
    size: Rems,
}

pub fn lines<E: IntoElement>(size: Rems, build: impl Fn() -> E + 'static) -> Lines {
    Lines {
        build: Box::new(move || build().into_any_element()),
        size,
    }
}

impl IntoElement for Lines {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Lines {
    /// The height of one line.
    type RequestLayoutState = f32;
    type PrepaintState = AnyElement;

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
    ) -> (LayoutId, f32) {
        let mut style = window.text_style();
        style.font_size = AbsoluteLength::Rems(self.size);
        let line = style.line_height_in_pixels(window.rem_size());
        ((self.build)().request_layout(window, cx), line.into())
    }

    /// Text keeps the shape it was last measured in, which can be that of a
    /// column with no width yet. So it is laid out again in its final width.
    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        line: &mut f32,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let whole = Span::of(bounds, Part::Line);
        let height = whole.bottom - whole.top;
        let count = (height / line.max(1.)).round().max(1.);
        note((0..count as usize).map(|at| Span {
            top: whole.top + at as f32 * height / count,
            bottom: whole.top + (at + 1) as f32 * height / count,
            part: Part::Line,
        }));
        // An icon beside words would take its natural width without this.
        let mut text = div()
            .w(bounds.size.width)
            .child((self.build)())
            .into_any_element();
        let room = size(
            AvailableSpace::Definite(bounds.size.width),
            AvailableSpace::MinContent,
        );
        text.layout_as_root(room, window, cx);
        text.prepaint_at(bounds.origin, window, cx);
        text
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut f32,
        text: &mut AnyElement,
        window: &mut Window,
        cx: &mut App,
    ) {
        text.paint(window, cx);
    }
}

/// A part of a list, or the list itself.
pub struct Whole {
    content: AnyElement,
    part: Option<Part>,
}

/// A control in a list, such as a button under a row's words.
pub fn whole(control: impl IntoElement) -> Whole {
    Whole {
        content: control.into_any_element(),
        part: Some(Part::Line),
    }
}

/// A row of parts. It is left out as a whole where that costs little room.
/// A tall one ends with one of its parts instead.
pub fn block(row: impl IntoElement) -> Whole {
    Whole {
        content: row.into_any_element(),
        part: Some(Part::Block),
    }
}

/// The name of the rows under it. A list never ends with one, which would
/// read as a list with nothing in it.
pub fn heading(name: impl IntoElement) -> Whole {
    Whole {
        content: name.into_any_element(),
        part: Some(Part::Heading),
    }
}

/// Says where a row and the mark in the middle of its height are. The row
/// needs to be `.relative()`.
pub fn row_bounds() -> Div {
    let mark = Whole {
        content: div().size(rems(1.)).into_any_element(),
        part: Some(Part::Mark),
    };
    let row = div().size_full().flex().items_center().child(mark);
    // High contrast draws an outline around what this lies in.
    let outline = if theme().contrast { px(-1.) } else { px(0.) };
    div().absolute().inset(outline).child(Whole {
        content: row.into_any_element(),
        part: Some(Part::Row),
    })
}

/// What a list shows of itself.
#[derive(Default)]
pub struct Shown {
    /// The part with whole lines, while the list rests.
    whole: Option<ContentMask<Pixels>>,
    /// Whether something of the list is not in there, as far as it said what
    /// it is made of.
    more: Option<bool>,
}

/// The content of a scroll area, whose edges never cut a line or a control
/// that said it is one.
pub fn uncut(content: impl IntoElement) -> Whole {
    Whole {
        content: content.into_any_element(),
        part: None,
    }
}

impl IntoElement for Whole {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Whole {
    type RequestLayoutState = ();
    type PrepaintState = Shown;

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
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Shown {
        if let Some(part) = self.part {
            note([Span::of(bounds, part)]);
            follow::note(bounds, window, cx);
            self.content.prepaint(window, cx);
            return Shown::default();
        }
        SPANS.set(Some(Vec::new()));
        self.content.prepaint(window, cx);
        let spans = SPANS.take().unwrap_or_default();
        let view = window.content_mask().bounds;
        let edges = (view.top().into(), view.bottom().into());
        let outlined = theme().contrast;
        let all = (bounds.top().into(), bounds.bottom().into());
        // While it scrolls, lines slide under the edge as anywhere.
        if !rests(bounds, view) && !follow::left_here() {
            return Shown {
                whole: None,
                more: leaves_out(all, edges, &spans, outlined),
            };
        }
        let shown = trimmed(edges, &spans, outlined);
        let more = leaves_out(all, shown, &spans, outlined);
        let (top, bottom) = follow::with_ring(shown, edges, window, cx);
        let part = |top: Pixels, bottom: Pixels| {
            Bounds::from_corners(point(view.left(), top), point(view.right(), bottom))
        };
        let shown = part(px(top), px(bottom));
        // What is left out does not answer to the pointer either.
        for hidden in [
            part(view.top(), shown.top()),
            part(shown.bottom(), view.bottom()),
        ] {
            if hidden.size.height > px(0.) {
                window.insert_hitbox(hidden, HitboxBehavior::BlockMouseExceptScroll);
            }
        }
        Shown {
            whole: Some(ContentMask { bounds: shown }),
            more,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        shown: &mut Shown,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_content_mask(shown.whole.take(), |window| self.content.paint(window, cx));
        if self.part.is_none() {
            paint_thumb_for(bounds, shown.more, window);
        }
    }
}

/// Draws the thumb beside text of which the area around it hides a line.
/// Unlike a list, it has no margin under the last one.
pub(super) fn paint_thumb(content: Bounds<Pixels>, window: &mut Window) {
    let [above, below] = out_of_sight(content, window.content_mask().bounds);
    paint_thumb_for(content, Some(above.max(below) > px(MARGIN)), window);
}

/// Draws the thumb where the edges leave out `more`, however little of the
/// content that is. Without a word about it the height has to tell.
fn paint_thumb_for(content: Bounds<Pixels>, more: Option<bool>, window: &mut Window) {
    let theme = theme();
    let view = window.content_mask().bounds;
    // It is a sign to be read, so it grows with the text.
    let wide = rems(0.1875).to_pixels(window.rem_size());
    let thumb = match more {
        Some(more) => more.then(|| bar(content, view, wide)).flatten(),
        None => thumb(content, view, wide, theme.contrast),
    };
    if let Some(thumb) = thumb {
        let ink = theme.alpha(theme.palette.muted, if theme.contrast { 1. } else { 0.45 });
        window.paint_quad(fill(thumb, ink).corner_radii(wide / 2.));
    }
}

/// How much of `content` lies above and below `view`. Room around the content
/// moves it, so its height alone does not tell.
fn out_of_sight(content: Bounds<Pixels>, view: Bounds<Pixels>) -> [Pixels; 2] {
    [view.top() - content.top(), content.bottom() - view.bottom()].map(|gone| gone.max(px(0.)))
}

/// Whether `shown` leaves out something of a list that reaches over `all`.
/// None where the list has not said what stands at its beginning or its end.
fn leaves_out(all: (f32, f32), shown: (f32, f32), spans: &[Span], outlined: bool) -> Option<bool> {
    let parts = spans.iter().filter(|span| match span.part {
        // The margins of a row say nothing, but its outline does.
        Part::Row => outlined,
        Part::Block => outlined || !in_parts(span, spans),
        _ => true,
    });
    let (top, bottom) = parts.fold((f32::INFINITY, f32::NEG_INFINITY), |(top, bottom), part| {
        (top.min(part.top), bottom.max(part.bottom))
    });
    if top + MARGIN < shown.0 || bottom - MARGIN > shown.1 {
        return Some(true);
    }
    (top - all.0 <= BLANK && all.1 - bottom <= BLANK).then_some(false)
}

/// Which part of the list is in view, as a bar at the panel's edge. The
/// margin that every list keeps under its last line is not worth one. A line
/// that the edge leaves out is, and so is the foot of an `outlined` row.
pub(crate) fn thumb(
    content: Bounds<Pixels>,
    view: Bounds<Pixels>,
    wide: Pixels,
    outlined: bool,
) -> Option<Bounds<Pixels>> {
    // An outline lies a point outside its row, see `row_bounds`.
    let margin = space::XS + if outlined { -1. } else { MARGIN };
    let [above, below] = out_of_sight(content, view);
    if above + below <= px(margin) {
        return None;
    }
    bar(content, view, wide)
}

fn bar(content: Bounds<Pixels>, view: Bounds<Pixels>, wide: Pixels) -> Option<Bounds<Pixels>> {
    let (all, shown) = (content.size.height, view.size.height);
    if shown <= px(0.) {
        return None;
    }
    let [above, below] = out_of_sight(content, view);
    // The room around a list can move a part of it out of sight that would
    // fit.
    let hidden = match all > shown {
        true => all - shown,
        false => (above + below).max(px(1.)),
    };
    let length = (shown * (shown / (shown + hidden))).max(px(16.)).min(shown);
    let gone = (above / hidden).min(1.);
    Some(Bounds::new(
        point(
            view.right() - px(3.) - wide,
            view.top() + (shown - length) * gone,
        ),
        size(wide, length),
    ))
}

/// Whether the list stands at its beginning or its end.
fn rests(content: Bounds<Pixels>, view: Bounds<Pixels>) -> bool {
    content.top() >= view.top() - px(1.) || content.bottom() <= view.bottom() + px(1.)
}

/// Moves the top and bottom edge of `view` inwards until neither cuts a line
/// or a mark, nor leaves a row without a line in it. `outlined` rows are not
/// cut at all: an outline that does not close looks like a mistake.
fn trimmed(view: (f32, f32), spans: &[Span], outlined: bool) -> (f32, f32) {
    let spans = spans
        .iter()
        .map(|span| match span.part {
            Part::Block if !in_parts(span, spans) => Span {
                part: Part::Line,
                ..*span
            },
            _ => *span,
        })
        .collect::<Vec<_>>();
    let upside_down = spans
        .iter()
        .copied()
        .chain(spans.iter().filter_map(|row| titled(row, &spans)))
        .map(|span| Span {
            top: -span.bottom,
            bottom: -span.top,
            // At the top edge it is a line like any other.
            part: match span.part {
                Part::Heading => Part::Line,
                part => part,
            },
        })
        .collect::<Vec<_>>();
    (
        -end((-view.1, -view.0), &upside_down, outlined),
        end(view, &spans, outlined),
    )
}

/// The words of a row. The first of them is its title, and at the top edge
/// the others say little without it, so there the row is a block.
fn titled(row: &Span, spans: &[Span]) -> Option<Span> {
    if row.part != Part::Row {
        return None;
    }
    spans
        .iter()
        .filter(|line| line.part == Part::Line && line.top >= row.top && line.bottom <= row.bottom)
        .copied()
        .reduce(|words, line| Span {
            top: words.top.min(line.top),
            bottom: words.bottom.max(line.bottom),
            part: Part::Line,
        })
        .map(|words| Span {
            part: Part::Block,
            ..words
        })
}

/// Whether a row has said where all of its words and controls are. Otherwise
/// an edge inside it could cut one of them.
fn in_parts(row: &Span, spans: &[Span]) -> bool {
    let mut parts = spans
        .iter()
        .filter(|part| part.part == Part::Line && part.top >= row.top && part.bottom <= row.bottom)
        .collect::<Vec<_>>();
    parts.sort_by(|one, other| one.top.total_cmp(&other.top));
    let told = parts.iter().try_fold(row.top, |told, part| {
        (part.top - told <= BLANK).then_some(told.max(part.bottom))
    });
    told.is_some_and(|told| row.bottom - told <= BLANK)
}

/// What the end of a list may not cut, from the most to the least.
#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Care {
    Words,
    /// Also no strip of a row without a word in it.
    Strips,
    /// Also no name without a row under it.
    Names,
    Marks,
    Outlines,
}

/// Where a list in `view` ends. It gives up half of its room at most, so in
/// a very small one an outline is cut rather than a mark, a mark rather than
/// words, and words rather than all of them. Two columns whose rows overlap
/// have no edge that suits both. There an empty strip of a row is left, as
/// more than one row would have to go. A part that takes more than half of the
/// room ends with one of its own lines before one of those is cut, and so does
/// a block that takes more than a quarter. An outline that can be closed comes
/// before all of that.
fn end(view: (f32, f32), spans: &[Span], outlined: bool) -> f32 {
    /// The hairline between two rows goes with the one that is left out.
    const HAIRLINE: f32 = 1.;
    let of = |part: Part| spans.iter().filter(move |span| span.part == part);
    let half = (view.1 - view.0) / 2.;
    // The next edge above `at`, and whether a row goes for it.
    let above = |at: f32, care: Care, tallest: f32, blocks: bool| {
        let marks = of(Part::Mark).filter(|_| care >= Care::Marks);
        let names = of(Part::Heading).filter(|_| care <= Care::Strips);
        let cut = of(Part::Line)
            .filter(|part| part.bottom - part.top <= tallest)
            .chain(of(Part::Block).filter(|_| blocks))
            // A control has a fill up to its edge, and no strip of it stays.
            .find(|span| span.top < at && span.bottom - MARGIN > at)
            .or_else(|| {
                marks
                    .chain(names)
                    .find(|span| span.top + MARGIN < at && span.bottom - MARGIN > at)
            })
            .map(|span| (span.top, false));
        if cut.is_some() || care == Care::Words {
            return cut;
        }
        let name = of(Part::Heading)
            .filter(|name| care >= Care::Names && name.top + MARGIN < at)
            .find(|name| {
                // Rows that note no line say nothing about where they are.
                let mut under = of(Part::Line)
                    .filter(|line| line.top + MARGIN > name.bottom)
                    .peekable();
                under.peek().is_some() && !under.any(|line| line.bottom - MARGIN <= at)
            })
            .map(|name| (name.top, false));
        name.or_else(|| {
            of(Part::Row)
                .filter(|row| row.top < at && row.bottom > at)
                .find(|row| {
                    care == Care::Outlines
                        || !of(Part::Line)
                            .any(|line| line.top >= row.top && line.bottom - MARGIN <= at)
                })
                .map(|row| (row.top - HAIRLINE, true))
        })
    };
    let limits = [(f32::INFINITY, true), (f32::INFINITY, false), (half, false)];
    let limits = &limits[usize::from(of(Part::Block).next().is_none())..];
    let each = |cares: &'static [Care]| {
        limits.iter().flat_map(move |&(tallest, blocks)| {
            cares.iter().map(move |&care| (care, tallest, blocks))
        })
    };
    let closed: &[Care] = if outlined { &[Care::Outlines] } else { &[] };
    each(closed)
        .chain(each(&[Care::Marks, Care::Names, Care::Strips, Care::Words]))
        .find_map(|(care, tallest, blocks)| {
            let mut at = view.1;
            let mut rows = 0;
            while let Some((next, row)) = above(at, care, tallest, blocks) {
                rows += usize::from(row);
                if rows > 1 {
                    return None;
                }
                at = next;
            }
            let most = if blocks { half / 2. } else { half };
            (view.1 - at <= most).then_some(at)
        })
        .unwrap_or(view.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spans<const N: usize>(part: Part, spans: [(f32, f32); N]) -> Vec<Span> {
        spans
            .map(|(top, bottom)| Span { top, bottom, part })
            .to_vec()
    }

    fn words<const N: usize>(lines: [(f32, f32); N]) -> Vec<Span> {
        spans(Part::Line, lines)
    }

    #[test]
    fn a_list_ends_with_a_whole_line_or_control() {
        let lines = words([(0., 21.), (21., 40.), (40., 59.), (70., 96.)]);
        // The last line that fits ends the list.
        assert_eq!(trimmed((0., 50.), &lines, false), (0., 40.));
        assert_eq!(trimmed((0., 80.), &lines, false), (0., 70.));
        // An edge between two rows, or in a line's margin, stays.
        assert_eq!(trimmed((0., 65.), &lines, false), (0., 65.));
        assert_eq!(trimmed((0., 58.), &lines, false), (0., 58.));
        // At the end of the list the top gives way instead.
        assert_eq!(trimmed((10., 96.), &lines, false), (21., 96.));
    }

    #[test]
    fn the_top_edge_of_a_card_goes_with_its_first_row() {
        // A name, the words under it, and a card that starts with its edge.
        let card = [
            spans(Part::Heading, [(66., 114.5), (210., 214.)]),
            words([(114.5, 206.)]),
            spans(Part::Block, [(218., 323.), (324.5, 474.)]),
        ]
        .concat();
        assert_eq!(trimmed((0., 288.5), &card, true), (0., 210.));
        assert_eq!(trimmed((0., 330.), &card, true), (0., 324.5));
    }

    #[test]
    fn two_columns_end_where_neither_cuts_a_line() {
        let lines = words([(0., 20.), (20., 40.), (40., 60.), (6., 26.), (46., 66.)]);
        assert_eq!(trimmed((0., 50.), &lines, false), (0., 40.));
        assert_eq!(
            trimmed((0., 24.), &lines, false),
            (0., 24.),
            "too little is left"
        );
    }

    #[test]
    fn columns_with_overlapping_rows_never_cut_a_word() {
        // The rows of one side start in the middle of those of the other.
        let rows = [
            spans(Part::Row, [(0., 56.), (57., 93.), (94., 130.)]),
            words([(8., 26.), (28., 46.), (65., 83.), (102., 120.)]),
            spans(
                Part::Row,
                [(0., 36.), (37., 73.), (74., 110.), (111., 165.)],
            ),
            words([(8., 26.), (45., 63.), (82., 100.), (119., 137.)]),
        ]
        .concat();
        let list = |foot: f32| trimmed((0., foot), &rows, false).1;
        assert_eq!(list(130.), 119.);
        assert_eq!(list(165.), 165.);
    }

    #[test]
    fn columns_do_not_empty_half_of_the_page() {
        // Four rows, and eight that start half a row lower.
        let column = |from: f32, rows: usize| {
            (0..rows).flat_map(move |at| {
                let top = from + 36. * at as f32;
                [
                    spans(Part::Row, [(top, top + 35.)]),
                    words([(top + 8., top + 26.)]),
                ]
                .concat()
            })
        };
        let rows = column(0., 4).chain(column(18., 8)).collect::<Vec<_>>();
        // No edge leaves both sides a whole row before the left one ends.
        assert_eq!(trimmed((40., 306.), &rows, false), (44., 306.));
    }

    #[test]
    fn a_small_list_shows_a_cut_line_rather_than_none() {
        assert_eq!(trimmed((0., 30.), &words([(0., 48.)]), false), (0., 30.));
    }

    #[test]
    fn a_part_that_is_too_tall_ends_with_one_of_its_lines() {
        // A consent that is only shown as a whole, and the lines in it.
        let consent = words([(20., 100.), (22., 40.), (40., 58.), (58., 76.), (76., 94.)]);
        assert_eq!(trimmed((0., 30.), &consent, false), (0., 20.));
        assert_eq!(trimmed((0., 98.), &consent, false), (0., 98.));
        // The list has no room for all of it.
        assert_eq!(trimmed((0., 70.), &consent, false), (0., 58.));
        assert_eq!(trimmed((30., 100.), &consent, false), (40., 100.));
    }

    #[test]
    fn a_tall_block_shows_the_parts_that_fit() {
        // A name, a card that starts at 50, and its rows: a label with a
        // control under it.
        let rows = |tall: f32| {
            [
                spans(
                    Part::Block,
                    [(50., 50. + tall), (50. + tall, 50. + 2. * tall)],
                ),
                words([
                    (0., 40.),
                    (54., 74.),
                    (78., 46. + tall),
                    (54. + tall, 74. + tall),
                    (78. + tall, 46. + 2. * tall),
                ]),
            ]
            .concat()
        };
        // The second row goes as a whole where it is a small part of the room.
        assert_eq!(trimmed((0., 160.), &rows(80.), false), (0., 130.));
        // Without its control it still says that there is more.
        assert_eq!(trimmed((0., 210.), &rows(100.), false), (0., 178.));
        // One with a line under its control that it does not note goes as a
        // whole.
        let mut silent = rows(100.);
        silent[1].bottom = 290.;
        assert_eq!(trimmed((0., 270.), &silent, false), (0., 150.));
        // So does one that notes nothing.
        let plain = [spans(Part::Block, [(70., 130.)]), words([(0., 40.)])].concat();
        assert_eq!(trimmed((0., 120.), &plain, false), (0., 70.));
    }

    #[test]
    fn no_strip_of_a_control_is_left() {
        let list = words([(0., 20.), (24., 54.)]);
        assert_eq!(trimmed((0., 26.), &list, false), (0., 24.));
        assert_eq!(trimmed((0., 53.), &list, false), (0., 53.));
        assert_eq!(trimmed((18., 54.), &list, false), (20., 54.));
    }

    #[test]
    fn a_mark_is_cut_only_where_the_words_would_go_with_it() {
        let rows = |mark: f32| {
            let lines = words([(4., 24.), (24., 44.), (56., 76.), (76., 96.)]);
            [lines, spans(Part::Mark, [(mark, mark + 16.)])].concat()
        };
        // The second row goes as a whole: only its title would be left.
        assert_eq!(trimmed((0., 78.), &rows(68.), false), (0., 56.));
        // The only row of a tiny list keeps its title.
        assert_eq!(trimmed((0., 30.), &rows(16.), false), (0., 24.));
    }

    #[test]
    fn no_empty_strip_of_a_row_is_left() {
        let rows = [
            spans(Part::Row, [(0., 50.), (51., 101.), (102., 152.)]),
            words([(8., 24.), (26., 42.), (59., 75.), (77., 93.), (110., 126.)]),
        ]
        .concat();
        // The second row's fill would show above its title, so it goes with
        // the hairline over it.
        assert_eq!(trimmed((0., 58.), &rows, false), (0., 50.));
        assert_eq!(trimmed((0., 70.), &rows, false), (0., 50.));
        // One whole line is worth its row.
        assert_eq!(trimmed((0., 76.), &rows, false), (0., 76.));
        // The same at the top, at the end of the list.
        assert_eq!(trimmed((45., 152.), &rows, false), (51., 152.));
        assert_eq!(trimmed((0., 152.), &rows, false), (0., 152.));
    }

    #[test]
    fn an_outline_closes_or_its_row_is_left_out() {
        let rows = [
            spans(Part::Row, [(0., 50.), (52., 102.), (104., 154.)]),
            words([(8., 24.), (26., 42.), (60., 76.), (78., 94.), (112., 128.)]),
        ]
        .concat();
        // Both lines of the second row fit, but not the foot of its outline.
        assert_eq!(trimmed((0., 97.), &rows, false), (0., 97.));
        assert_eq!(trimmed((0., 97.), &rows, true), (0., 51.));
        // The same at the top, at the end of the list.
        assert_eq!(trimmed((3., 154.), &rows, true), (51., 154.));
        // Without room for it, words are worth more than a closed outline.
        assert_eq!(trimmed((0., 46.), &rows, true), (0., 46.));
        assert_eq!(trimmed((0., 102.), &rows, true), (0., 102.));
    }

    /// A row with its title, `lines - 1` lines under it and its mark.
    fn row(top: f32, lines: usize) -> Vec<Span> {
        let foot = top + 7. + 22.5 + 19.5 * (lines - 1) as f32;
        let mark = (top + foot + 7.) / 2. - 8.;
        let mut parts = words([(top + 7., top + 29.5)]);
        parts.extend((1..lines).flat_map(|line| {
            let top = top + 10. + 19.5 * line as f32;
            words([(top, top + 19.5)])
        }));
        parts.extend(spans(Part::Row, [(top, foot + 7.)]));
        parts.extend(spans(Part::Mark, [(mark, mark + 16.)]));
        parts
    }

    #[test]
    fn no_row_stands_at_the_top_without_its_title() {
        let list = [row(0., 3), row(77.5, 1), row(116., 3)].concat();
        for top in 8..=70 {
            let shown = |outlined| trimmed((top as f32, 400.), &list, outlined).0;
            // The hairline over the next row goes as well.
            let next = 76.5..=77.5;
            assert!(
                top <= 10 || next.contains(&shown(false)),
                "{top}: {}",
                shown(false)
            );
            assert!(next.contains(&shown(true)), "{top}: {}", shown(true));
        }
        // In a low list the row is worth more than its title.
        assert_eq!(trimmed((30., 130.), &list, false).0, 30.);
        // The foot of a list keeps the title, and says that there is more.
        assert_eq!(trimmed((0., 150.), &list, false).1, 145.5);
    }

    #[test]
    fn beside_a_longer_column_a_row_keeps_its_title_as_well() {
        // Microphones beside what a meeting can be heard from. The third and
        // fourth row overlap those of the other side by a few points.
        let left = [row(232., 2), row(290., 1), row(328.5, 1), row(367.5, 1)];
        let right = [
            row(232., 1),
            row(270.5, 1),
            row(309.5, 1),
            row(348., 1),
            row(386.5, 3),
            row(464., 1),
        ];
        let below = [row(656., 3), row(733.5, 2), row(791.5, 2), row(849.5, 1)];
        let columns = [left.concat(), right.concat(), below.concat()].concat();
        let rows = left.iter().chain(&right).chain(&below);
        for outlined in [false, true] {
            for height in 200..=790 {
                let view = (1013.5 - height as f32, 1013.5);
                let (top, foot) = trimmed(view, &columns, outlined);
                assert_eq!(foot, view.1);
                assert!(
                    top - view.0 < 85.,
                    "{height} points give up {}",
                    top - view.0
                );
                for row in rows.clone() {
                    let mut lines = row.iter().filter(|part| part.part == Part::Line);
                    let gone = |line: &Span| line.top + MARGIN < top;
                    let title = lines.next().unwrap();
                    assert!(
                        !gone(title) || lines.all(gone),
                        "{height} points, outlined {outlined}: {title:?} is above {top}"
                    );
                    assert!(row.iter().all(|line| line.part != Part::Line
                        || !gone(line)
                        || line.bottom - MARGIN <= top));
                }
            }
        }
    }

    #[test]
    fn a_line_between_rows_goes_with_the_row_under_it() {
        // A row that ends at 50, a hairline there, and the part that
        // `hairline_over` puts around it.
        let list = words([(26., 42.), (50. - MARGIN, 74.), (60., 76.)]);
        for foot in [50.5, 51., 53., 62., 70.] {
            let (_, end) = trimmed((0., foot), &list, false);
            assert_eq!(end, 50. - MARGIN, "a list {foot} points high");
        }
        assert_eq!(trimmed((0., 76.), &list, false), (0., 76.));
    }

    #[test]
    fn a_heading_goes_with_its_first_row() {
        let list = [
            words([(0., 20.), (20., 40.), (90., 110.), (120., 140.)]),
            spans(Part::Heading, [(50., 80.)]),
        ]
        .concat();
        assert_eq!(trimmed((0., 115.), &list, false), (0., 115.));
        assert_eq!(trimmed((0., 85.), &list, false), (0., 50.));
        assert_eq!(trimmed((0., 65.), &list, false), (0., 50.));
        // Half of the room at most is given up for it.
        assert_eq!(trimmed((45., 85.), &list, false), (45., 85.));
        // Where only the name fits, it stands without a strip of its row.
        let first = [
            spans(Part::Heading, [(0., 50.)]),
            spans(Part::Row, [(52., 136.)]),
            words([(60., 94.), (94., 128.)]),
        ]
        .concat();
        assert_eq!(trimmed((0., 62.), &first, true), (0., 51.));
        // Nothing is known about rows without a line, so they stay in sight.
        let last = [words([(0., 20.)]), spans(Part::Heading, [(50., 80.)])].concat();
        assert_eq!(trimmed((0., 120.), &last, false), (0., 120.));
        // At the end of the list it does not take its rows along.
        assert_eq!(trimmed((60., 140.), &list, false), (80., 140.));
    }

    #[test]
    fn a_thumb_stands_beside_a_list_that_goes_on() {
        let bounds =
            |top: f32, height: f32| Bounds::new(point(px(0.), px(top)), size(px(520.), px(height)));
        let thumb = |content, view| thumb(content, view, px(3.), false);
        assert_eq!(thumb(bounds(50., 107.), bounds(50., 100.)), None);
        let outlined = |all| super::thumb(bounds(50., all), bounds(50., 100.), px(3.), true);
        assert!(outlined(107.).is_some());
        // The last outlined row is left out as soon as its outline is cut.
        assert!(outlined(103.5).is_some() && outlined(103.).is_none());
        assert!(thumb(bounds(50., 108.), bounds(50., 100.)).is_some());
        let start = thumb(bounds(50., 200.), bounds(50., 100.)).unwrap();
        assert_eq!((start.top(), start.size.height), (px(50.), px(50.)));
        let end = thumb(bounds(-50., 200.), bounds(50., 100.)).unwrap();
        assert_eq!(end.bottom(), px(150.));
        assert_eq!(thumb(bounds(0., 0.), bounds(0., 0.)), None);
        // It fits, but the room above it pushes its end out of sight.
        assert!(thumb(bounds(70., 95.), bounds(50., 100.)).is_some());
        // The room around it goes on, not the list.
        assert_eq!(thumb(bounds(70., 80.), bounds(50., 100.)), None);
        assert_eq!(thumb(bounds(40., 95.), bounds(30., 105.)), None);
    }

    #[test]
    fn a_row_that_the_edge_leaves_out_is_announced() {
        let more = |view: (f32, f32), list: &[Span], outlined| {
            let shown = trimmed(view, list, outlined);
            leaves_out((0., 100.), shown, list, outlined)
        };
        let buttons = words([(0., 40.), (50., 90.)]);
        // Only a few points of the second button are out of sight.
        assert_eq!(more((0., 85.), &buttons, false), Some(true));
        // Its margin is worth no sign, and the room under it even less.
        assert_eq!(more((0., 87.), &buttons, false), Some(false));
        assert_eq!(more((0., 95.), &buttons, false), Some(false));
        // Half of the room is too much to give up, so its line is cut.
        assert_eq!(trimmed((0., 30.), &buttons, false), (0., 30.));
        assert_eq!(more((0., 30.), &buttons, false), Some(true));
        // Where the list was scrolled, its beginning is.
        assert_eq!(more((10., 100.), &buttons, false), Some(true));
        // The margin of a row is no loss, but its outline is one.
        let row = [words([(8., 80.)]), spans(Part::Row, [(0., 100.)])].concat();
        assert_eq!(more((0., 90.), &row, false), Some(false));
        assert_eq!(more((0., 90.), &row, true), Some(true));
        // What stands at the end has not said so.
        let start = words([(0., 40.)]);
        assert_eq!(more((0., 90.), &start, false), None);
        assert_eq!(more((0., 90.), &[], false), None);
    }

    #[test]
    fn only_a_list_collects_what_it_is_made_of() {
        note(words([(0., 20.)]));
        assert!(SPANS.take().is_none());
        SPANS.set(Some(Vec::new()));
        note(words([(0., 20.)]));
        assert_eq!(SPANS.take(), Some(words([(0., 20.)])));
    }
}
