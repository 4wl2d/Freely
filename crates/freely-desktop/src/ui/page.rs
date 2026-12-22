//! The parts of a page in the panel, on both platforms: the line it opens
//! with, the list that scrolls under it, and the water with the place in
//! setup and the page's actions.
//!
//! How they are laid out depends on the room the panel has, which is known
//! only while a page is drawn. So each part is a component that measures the
//! window first, and takes its colours from the theme that window called
//! [`draw_with`] for.
//!
//! What is around words here is a [`stack`], never a plain box.
use crate::horizon;
use crate::icons::{icon_sized, Icon};
use crate::kit::{self, Role};
use crate::prose::prose;
use crate::theme::{space, text, Theme, Tone};
use gpui::{
    div, prelude::*, px, relative, rems, rgb, AnyElement, App, Div, ElementId, FontWeight, Pixels,
    Refineable, Rems, ScrollHandle, SharedString, Stateful, StyleRefinement, Window,
};
use std::cell::Cell;

pub mod beside;
mod follow;
mod header;
mod sides;
mod summary;
pub mod text_lines;
pub(crate) mod whole_lines;

use follow::RING;
pub use follow::{area, note as note_control, show, show_focused, show_here, show_keyboard, Area};
pub use header::{share_row, Shared};
pub use sides::{list_under, side, Named, Sides};
pub use summary::{over_rows, row_area, row_list, RowState, SummaryRow};
pub use whole_lines::{block, heading, lines, row_bounds, text_line, uncut, whole, MARGIN};

thread_local! {
    /// The theme of the window that is being drawn.
    static THEME: Cell<Option<Theme>> = const { Cell::new(None) };
}

/// Lends the parts of a page the theme to draw with. Every window calls it
/// when it starts to render, and its parts are drawn before the next window
/// does the same.
pub fn draw_with(theme: Theme) {
    THEME.set(Some(theme));
    follow::begin();
}

fn theme() -> Theme {
    THEME
        .get()
        .unwrap_or_else(|| Theme::new(true, false, 1., false, false))
}

/// What the panel keeps clear at its edges. Containers begin here.
pub const PANEL_INSET: f32 = 16.;
/// Where words on the open sky begin, inside the panel's own inset.
pub const INSET: f32 = 4.;
/// How far a row's fill reaches past its words on each side.
pub const ROW_REACH: f32 = 10.;
/// The narrowest step that holds its name, in points at 100% text.
const STEP_WIDTH: f32 = 96.;

/// The panel's room in points at 100% text, so one number answers for a
/// small panel and for large text alike.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Room {
    pub width: f32,
    pub height: f32,
    pub scale: f32,
}

impl Room {
    pub fn of(window: &Window) -> Self {
        let size = window.viewport_size();
        let scale = f32::from(window.rem_size()) / 16.;
        Self {
            width: f32::from(size.width) / scale,
            height: f32::from(size.height) / scale,
            scale,
        }
    }

    /// The list needs every line: the headline gives up its size.
    pub fn tight(self) -> bool {
        self.height < 420.
    }

    /// The page needs every point: the header closes up, and what would stay
    /// in sight above the list scrolls with it.
    pub fn low(self) -> bool {
        self.height < 330.
    }

    /// A row's value fits beside its label.
    pub fn wide(self) -> bool {
        self.width >= 460.
    }

    /// The buttons in the water need all of its width, so they keep only
    /// their words.
    pub fn narrow(self) -> bool {
        self.width < 300.
    }
}

/// A column. The layout engine measures a plain box by laying out what is in
/// it, and may leave that in its natural width: a row's fill then ends early
/// and a sentence runs out of its row. It only computes the size of a column.
pub fn stack() -> Div {
    div().flex().flex_col()
}

type Build = Box<dyn FnOnce(Room, &mut Window) -> AnyElement>;

/// A part of a page that is built once the panel's room is known.
#[derive(IntoElement)]
pub struct Adaptive(Build);

pub fn adaptive<E: IntoElement>(build: impl FnOnce(Room, &mut Window) -> E + 'static) -> Adaptive {
    Adaptive(Box::new(move |room, window| {
        build(room, window).into_any_element()
    }))
}

impl RenderOnce for Adaptive {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        (self.0)(Room::of(window), window)
    }
}

/// The type size, in rems, that keeps a title on one line, and whether it
/// does. `natural` is the title's width at `largest`; both widths are in the
/// same unit.
fn fitted(largest: f32, smallest: f32, natural: f32, room: f32) -> (f32, bool) {
    if natural <= room {
        return (largest, true);
    }
    // A hair less than the exact ratio, because letters set tighter as they
    // grow and looser as they shrink.
    let size = largest * room / natural * 0.98;
    (size.max(smallest), size >= smallest)
}

/// The width of a line of semibold text in points on screen.
pub fn words_width(line: SharedString, size: Rems, window: &mut Window) -> f32 {
    let mut style = window.text_style();
    style.font_weight = FontWeight::SEMIBOLD;
    let run = style.to_run(line.len());
    let size = window.rem_size() * size.0;
    let line = window.text_system().shape_line(line, size, &[run], None);
    line.width.into()
}

/// A title that shrinks before it wraps. The sizes are in rems and `width`
/// is the room it has, in points on screen.
pub fn one_line(
    label: SharedString,
    largest: f32,
    smallest: f32,
    width: f32,
    window: &mut Window,
) -> Div {
    let natural = words_width(label.clone(), rems(largest), window);
    let (size, fits) = fitted(largest, smallest, natural, width);
    div()
        .min_w_0()
        .text_size(rems(size))
        .line_height(rems(size * 1.22))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(theme().palette.ink))
        .when(fits, |title| title.whitespace_nowrap())
        .child(prose(label))
}

/// The one line a page says, above its list. It never scrolls away.
#[derive(IntoElement)]
pub struct Headline {
    label: SharedString,
    marker: Option<AnyElement>,
    trouble: bool,
    end: Option<AnyElement>,
}

pub fn headline(label: impl Into<SharedString>) -> Headline {
    Headline {
        label: label.into(),
        marker: None,
        trouble: false,
        end: None,
    }
}

impl Headline {
    /// The headline's VoiceOver element.
    pub fn marker(mut self, marker: Option<impl IntoElement>) -> Self {
        self.marker = marker.map(IntoElement::into_any_element);
        self
    }

    /// The page says what went wrong.
    pub fn trouble(mut self) -> Self {
        self.trouble = true;
        self
    }

    /// A small control at the end of the line, such as Close.
    pub fn end(mut self, control: impl IntoElement) -> Self {
        self.end = Some(control.into_any_element());
        self
    }
}

impl RenderOnce for Headline {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        let room = Room::of(window);
        let tight = room.tight();
        let mut width = f32::from(window.viewport_size().width) - 2. * (PANEL_INSET + INSET);
        if self.trouble {
            width -= 34. * room.scale;
        }
        if self.end.is_some() {
            width -= 34. * room.scale;
        }
        let largest = if tight {
            text::title()
        } else {
            text::headline()
        };
        // In the smallest room a second line would take half of the list.
        let smallest = if room.narrow() { text::body().0 } else { 1.125 };
        let title = one_line(self.label, largest.0, smallest, width, window);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(space::M))
            .px(px(INSET))
            .pt(px(if tight { 0. } else { space::L }))
            .pb(px(if tight { space::S } else { space::L }))
            .when(self.trouble, |line| {
                line.child(
                    icon_sized(Icon::Error, rems(if tight { 1.125 } else { 1.5 }))
                        .flex_none()
                        .text_color(rgb(theme().palette.danger)),
                )
            })
            .child(
                stack()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .children(self.marker)
                    .child(title),
            )
            .children(self.end)
    }
}

/// The part of a page that scrolls. Its words start where the headline does,
/// and it reaches the panel's edges so a row's fill is never cut. A control
/// that gets the keyboard is brought into sight ([`show_keyboard`]).
#[derive(IntoElement)]
pub struct List {
    id: ElementId,
    body: Div,
    scroll: Option<ScrollHandle>,
    style: StyleRefinement,
}

pub fn list(id: impl Into<ElementId>, body: Div) -> List {
    List {
        id: id.into(),
        body: body.flex().flex_col().flex_none(),
        scroll: None,
        style: StyleRefinement::default(),
    }
}

/// A list whose content fills the room there is, such as a page to write on.
/// It scrolls once its least height does not fit.
pub fn filling(id: impl Into<ElementId>, scroll: &ScrollHandle, body: Div) -> List {
    List {
        body: body.flex().flex_col().flex_grow().flex_shrink_0(),
        ..list(id, div()).track_scroll(scroll)
    }
}

impl List {
    /// The page moves the list as well. Without it the list keeps its place
    /// for as long as the page shows it.
    pub fn track_scroll(mut self, scroll: &ScrollHandle) -> Self {
        self.scroll = Some(scroll.clone());
        self
    }
}

impl Styled for List {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for List {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let mut body = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .mx(px(-PANEL_INSET))
            .px(px(PANEL_INSET + INSET))
            // The focus ring of the first row is drawn around it, and at the
            // foot there is as much room and the margin of a row.
            .mt(px(-RING))
            .pt(px(RING))
            .mb(px(-RING - MARGIN))
            .pb(px(RING + MARGIN));
        body.style().refine(&self.style);
        let body = body
            .id(self.id.clone())
            .child(uncut(self.body.pb(px(space::XS))));
        let area = area(self.id, body);
        match &self.scroll {
            Some(scroll) => area.track_scroll(scroll),
            None => area,
        }
    }
}

/// The choices under the line that explains them, which is `gap` points
/// away. In the smallest room the line alone would fill the list, so there
/// the choices come first.
pub fn explained(line: Div, choices: Div, gap: f32) -> Adaptive {
    adaptive(move |room, _| {
        let both = stack().gap(px(gap));
        if room.narrow() {
            both.child(choices).child(line)
        } else {
            both.child(line).child(choices)
        }
    })
}

/// Rows whose words line up with the text above them. High contrast gives
/// every row an outline, and outlines that nearly touch read as one border.
pub fn rows() -> Div {
    div()
        .flex()
        .flex_col()
        .mx(px(-ROW_REACH))
        .when(theme().contrast, |rows| rows.gap(px(space::S)))
}

/// Rows to choose from, a hair apart, so that two that are lit stay two.
pub fn choices() -> Div {
    rows().when(!theme().contrast, |rows| rows.gap(px(space::XXS)))
}

/// A hairline between two rows. A full width measures as nothing between
/// rows that measure themselves, so the line grows instead.
pub fn hairline(theme: Theme) -> Div {
    div().flex().child(kit::divider(theme).flex_1())
}

/// A hairline that goes with the row under it, for rows that do not say where
/// they are. Where that row is left out, a line would only close the list.
/// `first_line` is where the row's first line ends, in rems.
pub fn hairline_over(first_line: f32) -> Div {
    // A list may cut as much as a margin off a part. A line on its own is
    // less than that, so the part begins a margin above it.
    let row = div()
        .absolute()
        .top(px(-MARGIN))
        .pt(px(MARGIN))
        .child(div().h(rems(first_line)));
    hairline(theme()).relative().child(whole(row))
}

/// The place in setup, drawn on the waterline.
pub struct Steps {
    pub labels: Vec<SharedString>,
    pub current: usize,
    /// The current step in one line, such as "Audio · Step 2 / 5".
    pub position: SharedString,
    pub marker: Option<AnyElement>,
}

/// The quiet way back at the left of the water. Its arrow stands under the
/// page's text edge.
pub fn way_back(id: impl Into<ElementId>, label: &'static str, disabled: bool) -> Stateful<Div> {
    kit::button(id, label)
        .role(Role::Quiet)
        .icon(Icon::ChevronLeft)
        .disabled(disabled)
        .build(theme())
        .map(|back| match theme().system_colors {
            // Its outline would leave the window with large text.
            true => back.ml(px(-9.)),
            false => back.ml(rems(-0.5625)),
        })
}

/// The same way back where its words have no room. VoiceOver and the tooltip
/// still say them.
pub fn short_way_back(
    id: impl Into<ElementId>,
    label: &'static str,
    disabled: bool,
) -> Stateful<Div> {
    kit::icon_button(id, Icon::ChevronLeft)
        .disabled(disabled)
        .build(theme())
        .map(|back| match theme().system_colors {
            true => back.ml(px(-7.)),
            false => back.ml(rems(-0.4375)),
        })
        .tooltip(kit::tooltip(theme(), label))
}

/// What stands in a button of the water.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fit {
    /// The primary that goes on: words and an arrow.
    Forward,
    /// Any other primary.
    Primary,
    /// A second way on beside the primary.
    Secondary,
}

impl Fit {
    /// The margin beside the words, in points on screen. Large text in a
    /// small panel needs that room more than the margins do.
    fn margin(self, room: Room) -> f32 {
        match self {
            _ if room.narrow() => space::L,
            _ if room.width < 400. => space::XL,
            Self::Secondary => 13. * room.scale,
            Self::Forward | Self::Primary => 18. * room.scale,
        }
    }

    /// The width of a button that says `label` on one line, and the least
    /// width it takes when it wraps between the words.
    pub fn widths(self, label: &'static str, room: Room, window: &mut Window) -> [f32; 2] {
        let mut width = |words: &'static str| words_width(words.into(), text::heading(), window);
        let line = width(label);
        let word = label.split_whitespace().map(width).fold(0., f32::max);
        [line, word].map(|words| self.least(words, room))
    }

    /// The least width of a button whose longest word is `word` points wide.
    fn least(self, word: f32, room: Room) -> f32 {
        let outline = 2.;
        let arrow = match self {
            Self::Forward if !room.narrow() => 18. * room.scale + space::S,
            _ => 0.,
        };
        let floor = match self {
            Self::Forward | Self::Primary if !room.narrow() => 120. * room.scale,
            _ => 0.,
        };
        (word.ceil() + arrow + 2. * self.margin(room) + outline).max(floor)
    }
}

/// A button in the water. It may shrink and wrap between words, but never
/// inside one.
pub fn snug(button: Stateful<Div>, label: &'static str, fit: Fit) -> Adaptive {
    let button = button.flex_shrink();
    adaptive(move |room, window| {
        let [_, least] = fit.widths(label, room, window);
        button.px(px(fit.margin(room))).min_w(px(least))
    })
}

/// What the water says: a quiet promise, or why the primary cannot run.
struct Words {
    copy: SharedString,
    marker: Option<AnyElement>,
    reason: bool,
}

/// Everything from the last clear line above the water down to the panel's
/// foot: the place in setup, the way back, a few words and the one primary.
#[derive(IntoElement, Default)]
pub struct Water {
    steps: Option<Steps>,
    lead: Option<AnyElement>,
    short_lead: Option<AnyElement>,
    words: Option<Words>,
    others: Vec<AnyElement>,
    primary: Option<AnyElement>,
    clear: f32,
    small_words: bool,
}

impl Water {
    pub fn steps(mut self, steps: Steps) -> Self {
        self.steps = Some(steps);
        self
    }

    /// The quiet way back, at the left.
    pub fn lead(mut self, lead: Option<impl IntoElement>) -> Self {
        self.lead = lead.map(IntoElement::into_any_element);
        self
    }

    /// The way back without its words, for a page whose buttons may need
    /// their room.
    pub fn short_lead(mut self, lead: Option<impl IntoElement>) -> Self {
        self.short_lead = lead.map(IntoElement::into_any_element);
        self
    }

    /// Words that may give way when there is no room for them.
    pub fn promise(
        mut self,
        copy: impl Into<SharedString>,
        marker: Option<impl IntoElement>,
    ) -> Self {
        self.words = Some(Words {
            copy: copy.into(),
            marker: marker.map(IntoElement::into_any_element),
            reason: false,
        });
        self
    }

    /// Why the primary cannot run. It is always on screen: above the line
    /// when the buttons leave no room beside them.
    pub fn reason(
        mut self,
        copy: impl Into<SharedString>,
        marker: Option<impl IntoElement>,
    ) -> Self {
        self = self.promise(copy, marker);
        if let Some(words) = &mut self.words {
            words.reason = true;
        }
        self
    }

    pub fn other(mut self, other: Option<impl IntoElement>) -> Self {
        self.others.extend(other.map(IntoElement::into_any_element));
        self
    }

    pub fn primary(mut self, primary: Option<impl IntoElement>) -> Self {
        self.primary = primary.map(IntoElement::into_any_element);
        self
    }

    /// Keeps at least `points` free above the waterline, for what the
    /// landscape draws there, such as the voices of a meeting.
    pub fn clear(mut self, points: f32) -> Self {
        self.clear = points;
        self
    }

    /// Sets the words beside the buttons a size smaller, for a panel where
    /// they would fill the water.
    pub fn small_words(mut self, small: bool) -> Self {
        self.small_words = small;
        self
    }

    /// Whether a short sentence fits beside the buttons, in the water.
    fn words_fit(&self, room: Room) -> bool {
        let lead = if self.lead.is_some() { 84. } else { 0. };
        let others = 132. * self.others.len() as f32;
        let primary = if self.primary.is_some() { 190. } else { 0. };
        room.width - 2. * (PANEL_INSET + INSET) - lead - others - primary >= 130.
    }

    /// Whether the buttons leave no room for the words of the way back.
    fn crowded(&self, room: Room) -> bool {
        match self.others.len() {
            0 => false,
            1 => room.narrow(),
            _ => room.width < 600.,
        }
    }
}

/// What stands on the waterline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shore {
    /// Every step by name.
    Names,
    /// The current step in one line.
    Place,
    /// Only the clear strip a page keeps above the water.
    Clear,
}

fn shore(steps: Option<usize>, room: Room) -> Shore {
    match steps {
        Some(count) if room.width / count as f32 >= STEP_WIDTH => Shore::Names,
        // The header still names the step in a panel this short.
        Some(_) if room.height >= 250. => Shore::Place,
        _ => Shore::Clear,
    }
}

impl RenderOnce for Water {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        let theme = theme();
        let p = theme.palette;
        let room = Room::of(window);
        let fits = self.words_fit(room);
        let crowded = self.crowded(room);
        let beside = self.lead.is_some();
        let lead = self.short_lead.filter(|_| crowded).or(self.lead);
        // The last one is the way out of what holds the others up.
        let hidden = if crowded { self.others.len() - 1 } else { 0 };
        let others = self.others.into_iter().skip(hidden);
        let mut copy = None;
        let mut marker = None;
        let mut above = None;
        if let Some(words) = self.words {
            marker = words.marker;
            if fits {
                copy = Some(words.copy);
            } else if words.reason {
                above = Some(words.copy);
            }
        }
        let shore = match &above {
            // The reason takes the place of the names: both would leave the
            // list too little.
            Some(_) => Shore::Clear,
            None => shore(self.steps.as_ref().map(|steps| steps.labels.len()), room),
        };
        let (names, progress) = match self.steps {
            Some(steps) => (
                Some((steps.labels, steps.current, steps.position)),
                steps.marker,
            ),
            None => (None, None),
        };
        let width = f32::from(window.viewport_size().width);
        let shore = stack()
            .relative()
            .flex_none()
            .mx(px(-PANEL_INSET))
            .children(progress)
            .map(|strip| match (shore, names) {
                (Shore::Names, Some((labels, current, _))) => strip
                    .pt(px(space::M))
                    .child(kit::waterline_steps(theme, &labels, current))
                    .children(step_dots(labels.len(), current)),
                (Shore::Place, Some((labels, current, position))) => {
                    let place = horizon::step_place(current, labels.len());
                    strip.pt(px(space::S)).pb(px(16.)).child(place_label(
                        position,
                        place * width,
                        width,
                        window,
                    ))
                }
                _ => match above {
                    Some(reason) => strip
                        .px(px(PANEL_INSET + INSET))
                        .pt(px(space::S))
                        // Clear of the sun, like the step's name.
                        .pb(px(self.clear.max(16.)))
                        .text_size(text::body())
                        .line_height(rems(1.2))
                        .text_color(rgb(p.muted))
                        .child(reason),
                    None => strip.h(px(space::L.max(self.clear))),
                },
            });
        let [size, line] = match self.small_words {
            true => [text::caption(), rems(1.125)],
            false => [text::body(), rems(1.25)],
        };
        // The block reaches through the panel's inset, not the row in it: a
        // negative margin inside would take the block's own height away.
        let footer = kit::footer(room.scale, 0.)
            .gap(px(space::M))
            .children(lead)
            .child(
                stack()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .pl(px(INSET))
                    .text_size(size)
                    .line_height(line)
                    .text_color(rgb(p.muted))
                    .when(beside, |words| words.text_right().pr(px(space::S)))
                    .children(marker)
                    .children(copy.map(prose)),
            )
            .children(others)
            .children(self.primary);
        div()
            .flex()
            .flex_col()
            .flex_none()
            .mb(px(-PANEL_INSET))
            .child(shore)
            .child(footer)
    }
}

/// The steps that are not this one, as dots on the line. The sun, which the
/// landscape draws, is the current one.
fn step_dots(count: usize, current: usize) -> impl Iterator<Item = Div> {
    let p = theme().palette;
    (0..count)
        .filter(move |step| *step != current)
        .map(move |step| {
            div()
                .absolute()
                .bottom(px(-3.))
                .left(relative(horizon::step_place(step, count)))
                .ml(px(-3.))
                .size(px(6.))
                .rounded_full()
                .bg(rgb(if step < current { p.accent } else { p.muted }))
        })
}

/// The current step in one line, centred over its sun unless the panel's
/// edge is nearer.
fn place_label(position: SharedString, sun: f32, width: f32, window: &mut Window) -> Div {
    let natural = words_width(position.clone(), text::caption(), window);
    let edge = PANEL_INSET + INSET;
    let left = (sun - natural / 2.).min(width - edge - natural).max(edge);
    div()
        .ml(px(left))
        .text_size(text::caption())
        .line_height(rems(1.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(theme().palette.ink))
        .whitespace_nowrap()
        .child(position)
}

/// One plain sentence under a headline or above a list.
pub fn sentence(copy: impl Into<SharedString>) -> Div {
    paragraph(copy, text::body(), rems(1.25), theme().palette.muted)
}

/// A few lines of text in a list, set in `size` on lines `line` high.
pub fn paragraph(copy: impl Into<SharedString>, size: Rems, line: Rems, ink: u32) -> Div {
    let copy = copy.into();
    stack()
        .text_size(size)
        .line_height(line)
        .text_color(rgb(ink))
        .child(lines(size, move || div().child(prose(copy.clone()))))
}

/// Two texts as one that is read aloud, or fits one line. The first may end
/// with its own mark, as a question or a running step does.
pub fn joined(first: &str, then: &str) -> String {
    let stop = if first.ends_with(['.', '?', '!', '…', ':']) {
        ""
    } else {
        "."
    };
    format!("{first}{stop} {then}")
}

/// A hint in the middle of a page. It breaks between its sentences before it
/// breaks inside one.
pub fn sentences(copy: &str) -> Div {
    let ends = copy
        .match_indices(". ")
        .map(|(at, end)| at + end.len())
        .chain([copy.len()]);
    let mut from = 0;
    let sentences = ends.map(|end| {
        let sentence = copy[from..end].trim_end().to_owned();
        from = end;
        div().min_w_0().max_w_full().child(prose(sentence))
    });
    div()
        .flex()
        .flex_wrap()
        .justify_center()
        .gap_x(rems(0.25))
        .children(sentences.collect::<Vec<_>>())
}

/// The words of a row: its title and, under it, a detail that may wrap.
pub fn row_text(title: impl Into<SharedString>, detail: Option<SharedString>) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .whitespace_normal()
        .child(row_title(title))
        .children(detail.map(|detail| {
            lines(text::caption(), move || {
                div()
                    .min_w_0()
                    .text_size(text::caption())
                    .text_color(rgb(theme().palette.muted))
                    .child(prose(detail.clone()))
            })
        }))
}

/// A row's title, or the name of a group of rows.
pub fn row_title(title: impl Into<SharedString>) -> impl IntoElement {
    let title = title.into();
    lines(text::body(), move || kit::row_title(theme(), title.clone()))
}

/// A sentence with the icon that says what it is about.
pub fn note(glyph: Icon, copy: impl Into<SharedString>) -> Div {
    let accent = theme().palette.accent;
    beside(
        icon_sized(glyph, rems(1.)).text_color(rgb(accent)),
        sentence(copy),
    )
}

/// A sentence about work in progress, in line with the notes around it.
pub fn working_note(id: impl Into<ElementId>, copy: impl Into<SharedString>) -> Div {
    beside(kit::spinner(theme(), id), sentence(copy))
}

/// Words beside an icon that stands in their first line.
pub fn beside(glyph: impl IntoElement, words: Div) -> Div {
    let place = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .w(rems(1.))
        .h(rems(1.25));
    div()
        .flex()
        .items_start()
        // The words begin where those of a row with a mark do.
        .gap(px(space::M + 2.))
        .child(place.child(glyph))
        .child(words.flex_1().min_w_0())
}

/// Gives the words of a full row their width: what is left after the radio
/// mark and `end` points at the row's end. A column that starts from no
/// width is measured there first, and wrapped text can keep that shape.
fn words_beside(words: Div, room: Room, end: f32) -> Div {
    let width = beside_width(room, end);
    words.flex_none().flex_basis(width).w(width)
}

fn beside_width(room: Room, end: f32) -> Pixels {
    let edge = space::M + 2.;
    let row = room.width * room.scale - 2. * (PANEL_INSET + INSET - ROW_REACH);
    // The last two points are the outline of a high contrast row.
    px((row - 3. * edge - 16. * room.scale - end - 2.).max(0.))
}

/// The words of a full radio row that ends with a chevron.
pub fn row_words(words: Div) -> Adaptive {
    adaptive(move |room, _| words_beside(words, room, 16. * room.scale + space::M + 2.))
}

/// The words of the chosen row with the button that changes the choice: at
/// the row's end, or under the words when the row is short.
pub fn chosen_words(words: Div, change: Option<Stateful<Div>>) -> Adaptive {
    // System colours outline both, so there the button stays clear of the
    // row's own outline.
    let outlined = theme().system_colors;
    let reach = if outlined { 0. } else { -1. };
    adaptive(move |room, _| match change {
        None => words_beside(words, room, 0.),
        Some(change) if room.wide() => {
            let line = div().flex().items_center().justify_between();
            words_beside(line, room, 0.)
                .child(words_beside(words, room, 216. * room.scale))
                // Its arrow stands under those of the rows that open.
                .child(whole(change.mr(rems(0.5625 * reach))))
        }
        Some(change) => words_beside(words, room, 0.).child(
            div()
                .flex()
                .ml(rems(0.625 * reach))
                .when(outlined, |line| line.pt(px(space::XS)))
                // Large words in a small panel go on to a second line.
                .child(whole(change.max_w(beside_width(room, 0.)))),
        ),
    })
}

/// Whether what a row says still reads well between its name and its button.
/// Long words in a small panel would break inside themselves.
pub fn fix_fits_beside(problem: &str, room: Room, window: &mut Window) -> bool {
    let natural = words_width(problem.to_owned().into(), text::body(), window);
    reads_beside(natural, room)
}

/// `natural` is the problem on one line, in points on screen.
fn reads_beside(natural: f32, room: Room) -> bool {
    // The row without its name, the problem's icon, the longest button, the
    // arrow and the gaps between them.
    let row = room.width * room.scale - 2. * (PANEL_INSET + INSET) - 3. * space::L;
    let left = row - (160. + 20. + 184. + 16.) * room.scale;
    natural <= 2. * left
}

/// Ends a row that opens something. The words before it take the whole row,
/// so a sentence wraps only at the chevron.
pub fn opens(row: Stateful<Div>) -> Stateful<Div> {
    row.child(
        icon_sized(Icon::ChevronRight, rems(1.))
            .flex_none()
            .text_color(rgb(theme().palette.muted)),
    )
    .relative()
    .child(row_bounds())
}

/// Work in progress: a spinner and muted words.
pub fn working(id: impl Into<ElementId>, copy: impl Into<SharedString>) -> Div {
    let (id, copy) = (id.into(), copy.into());
    stack().min_w_0().child(lines(text::body(), move || {
        kit::working_line(theme(), id.clone(), copy.clone())
    }))
}

/// A state in its tone's colour and icon, set tight enough that the icon
/// stands beside the first line.
pub fn status(tone: Tone, copy: impl Into<SharedString>) -> Div {
    let copy = copy.into();
    stack()
        .min_w_0()
        .line_height(rems(1.125))
        .child(lines(text::body(), move || {
            kit::status_line(theme(), tone, copy.clone())
        }))
}

/// A problem where it happened: what is wrong in the tone's colour, and the
/// control that fixes it on the same line.
/// Its icon stands in line with the marks of the rows around it, and its
/// words start where theirs do.
pub fn trouble(tone: Tone, copy: impl Into<SharedString>, fix: Option<AnyElement>) -> Div {
    let copy = copy.into();
    let words = stack()
        .flex_1()
        .min_w(rems(9.))
        .line_height(rems(1.125))
        .child(lines(text::body(), move || {
            kit::status_line(theme(), tone, copy.clone())
                .pl(rems(0.0625))
                .gap(px(space::M + 3.))
        }));
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(space::M))
        .child(words)
        .children(fix.map(whole))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room(width: f32, height: f32, scale: f32) -> Room {
        Room {
            width: width / scale,
            height: height / scale,
            scale,
        }
    }

    #[test]
    fn a_title_shrinks_before_it_wraps() {
        assert_eq!(fitted(2.25, 1.25, 300., 680.), (2.25, true));
        let (size, fits) = fitted(2.25, 1.25, 1000., 680.);
        assert!(fits && size < 2.25 * 0.68 && size > 1.25);
        // Below the smallest size it wraps instead.
        assert_eq!(fitted(2.25, 1.25, 4000., 680.), (1.25, false));
    }

    #[test]
    fn a_long_problem_puts_its_fix_below_in_a_small_panel() {
        // "Chess is not open" and a failed download, as measured.
        let (short, long) = (118., 450.);
        assert!(reads_beside(short, room(520., 360., 1.)));
        assert!(!reads_beside(long, room(520., 360., 1.)));
        assert!(reads_beside(long, room(720., 520., 1.)));
    }

    #[test]
    fn the_steps_are_named_only_where_every_name_fits() {
        assert_eq!(shore(Some(5), room(720., 520., 1.)), Shore::Names);
        assert_eq!(shore(Some(5), room(520., 360., 1.)), Shore::Names);
        assert_eq!(shore(Some(5), room(720., 520., 2.)), Shore::Place);
        assert_eq!(shore(Some(5), room(520., 360., 2.)), Shore::Clear);
        assert_eq!(shore(None, room(720., 520., 1.)), Shore::Clear);
    }

    #[test]
    fn a_reason_leaves_the_water_when_the_buttons_need_it() {
        let water = || {
            Water::default()
                .lead(Some(div()))
                .primary(Some(div()))
                .reason("Choose a source", None::<Div>)
        };
        assert!(water().words_fit(room(720., 520., 1.)));
        assert!(!water().words_fit(room(720., 520., 2.)));
        // A second button takes the room the words had in a small panel.
        assert!(!water().other(Some(div())).words_fit(room(520., 360., 1.)));
    }

    #[test]
    fn a_button_keeps_its_longest_word_whole() {
        for scale in [1., 1.5, 2.] {
            for size in [(720., 520.), (520., 360.)] {
                let room = room(size.0, size.1, scale);
                for fit in [Fit::Forward, Fit::Primary, Fit::Secondary] {
                    let word = 104. * scale;
                    let inside = fit.least(word, room) - 2. * fit.margin(room) - 2.;
                    assert!(inside >= word, "{fit:?} at {room:?}");
                }
            }
        }
        // "Back", "Not now" and "Use this" in Russian fit the smallest room
        // once the way back is only an arrow.
        let small = room(520., 360., 2.);
        let buttons = Fit::Secondary.least(140., small) + Fit::Primary.least(208., small);
        assert!(buttons + 60. + 3. * space::M <= 520. - 2. * PANEL_INSET);
    }

    #[test]
    fn the_way_back_gives_its_words_up_only_to_other_buttons() {
        let water = |others: usize| {
            (0..others).fold(Water::default().lead(Some(div())), |water, _| {
                water.other(Some(div()))
            })
        };
        for (others, small, large_text, normal) in [
            (0, false, false, false),
            (1, true, false, false),
            (2, true, true, false),
        ] {
            let water = water(others);
            assert_eq!(water.crowded(room(520., 360., 2.)), small, "{others}");
            assert_eq!(water.crowded(room(720., 520., 2.)), large_text, "{others}");
            assert_eq!(water.crowded(room(720., 520., 1.)), normal, "{others}");
        }
    }
}
