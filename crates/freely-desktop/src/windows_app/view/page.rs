//! The frame that every page of the panel stands in, from top to bottom:
//!
//! 1. One header row. At the left the page's headline, or in a meeting its
//!    state and clock. At the right the window's [`Tools`], always in the
//!    same order.
//! 2. The page. It scrolls, ends on whole lines and reaches the window's
//!    edges, so its thumb stands there.
//! 3. The water. At the left the way back or a few words, at the right the
//!    page's one primary button with at most one other button beside it.
//!
//! A page is a function that returns a [`Screen`]. It says what the page is
//! and never draws a header, a border or a bar of its own:
//!
//! ```ignore
//! let label = style.t("Save", "Сохранить");
//! Screen::new("notes", style.t("Meeting notes", "Заметки встречи"), stack().child(…))
//!     .back(way_back("notes-back", style.t("Back", "Назад"), false, |back| bind(back)))
//!     .reason(why, marker)
//!     .primary(label, controls::target_button(…, primary("notes-save", label), can_save))
//! ```
//!
//! Everything a page needs is in this module: the parts of its body are the
//! ones shared with the Mac, and the buttons of the water are [`primary`],
//! [`secondary`] and [`way_back`]. The scrolled list keeps its place and its
//! focus under the page's id, so every page has its own. Containers begin 16
//! points from the window's edge and words 20.
//!
//! The frame makes room by itself. Icons take the place of the tools' and the
//! way back's words, the headline takes its own row, and at last the other
//! button moves to the end of the page. The primary always stays in the water.
//!
//! The same value is drawn in the Settings window by [`Screen::in_settings`],
//! which has no water: the way back, the words and the buttons then stand in
//! the foot of that window.
use super::landscape;
use super::style::Style;
use crate::windows_app::SetupWindow;
use freely_desktop::horizon;
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, Role, Size};
use freely_desktop::page as shared;
use freely_desktop::theme::{space, text, Theme, Tone};
use gpui::{
    div, prelude::*, px, rems, rgb, AnyElement, Context, Div, ElementId, Font, FontFeatures,
    FontWeight, ScrollHandle, SharedString, Stateful, Window,
};
use std::rc::Rc;
use std::sync::Arc;

/// The parts shared with the Mac, so a page finds everything under `page`.
/// Where a name below is the same, it is the Windows form of that part.
pub(in crate::windows_app) use freely_desktop::page::*;

/// The least room between the words of the header and its first tool.
const WORDS_GAP: f32 = space::M;
/// The room between two tools.
const TOOL_GAP: f32 = space::XS;
/// A tool that is only an icon, in rems.
const TOOL: f32 = 1.625;
/// The sun that marks the step in setup stands this high over the waterline,
/// with a little room above it.
const STEP_SUN: f32 = 15.;
/// Below this height, in points at 100% text, the header and the water leave
/// room for two lines at most.
const LOWEST: f32 = 170.;

/// What Enter does on a page while no control has the keyboard.
pub(in crate::windows_app) type Enter =
    Rc<dyn Fn(&mut SetupWindow, &mut Window, &mut Context<SetupWindow>)>;

/// One page of the panel.
pub(in crate::windows_app) struct Screen {
    id: &'static str,
    head: Head,
    held: Vec<AnyElement>,
    body: Div,
    scroll: Option<ScrollHandle>,
    welcome: bool,
    steps: Option<Steps>,
    back: Option<WayBack>,
    words: Option<Words>,
    other: Option<Button>,
    primary: Option<Button>,
    enter: Option<Enter>,
}

/// A button in the water, with its words.
struct Button {
    label: &'static str,
    fit: Fit,
    /// It says that Enter runs it, and whether it can run now.
    keycap: Option<bool>,
    control: Control,
}

const ENTER: &str = "Enter";

enum Control {
    Button(Box<Stateful<Div>>),
    /// It fits itself to the window.
    Own(AnyElement),
}

impl Button {
    fn new(button: Stateful<Div>, label: &'static str, fit: Fit) -> Option<Self> {
        Some(Self {
            label,
            fit,
            keycap: None,
            control: Control::Button(Box::new(button)),
        })
    }

    fn in_water(self, theme: Theme) -> AnyElement {
        match self.control {
            Control::Button(button) => {
                let keycap = self.keycap.map(|runs| {
                    let on_fill = runs.then_some(theme.palette.on_accent);
                    kit::keycap_on(theme, ENTER, on_fill)
                });
                snug(button.children(keycap), self.label, self.fit).into_any_element()
            }
            Control::Own(control) => control,
        }
    }

    fn small(&mut self) {
        if let Control::Button(button) = &mut self.control {
            button.style().text.get_or_insert_default().font_size = Some(text::caption().into());
        }
    }

    /// The room its keycap takes, in points on screen.
    fn keycap_width(&self, window: &mut Window) -> f32 {
        self.keycap.map_or(0., |_| {
            let words = words_width(ENTER.into(), text::caption(), window);
            space::S + words.ceil() + 2. * (space::XS + 2.)
        })
    }

    /// The button in a row of the Settings window. Words in a list that
    /// scrolls keep the shape they were first measured in, which can be that
    /// of a row with no width yet. So the button says its width outright: its
    /// one line with the margins, and less only in a narrower window.
    fn in_settings(self) -> AnyElement {
        match self.control {
            Control::Button(button) => adaptive(move |room, window| {
                let [line, _] = self.fit.widths(self.label, room, window);
                let most = f32::from(window.viewport_size().width) - 2. * space::XXL;
                whole(button.px(px(space::L)).w(px(line.min(most))))
            })
            .into_any_element(),
            Control::Own(control) => control,
        }
    }
}

struct Words {
    copy: SharedString,
    marker: Option<AnyElement>,
    reason: bool,
}

impl Words {
    /// The words as a line of the page.
    fn line(self) -> Div {
        stack()
            .relative()
            .children(self.marker)
            .child(sentence(self.copy))
    }
}

/// What the header says.
enum Head {
    Headline(Headline),
    State(State),
}

struct Headline {
    label: SharedString,
    marker: Option<AnyElement>,
    /// The page says what went wrong, and this control closes it.
    trouble: Option<Option<AnyElement>>,
    /// The first page of all says its one line larger than the others do.
    display: bool,
}

/// A meeting's state in words and its clock, with the mark before them. Only
/// a problem colours the words, and then an icon stands in its place.
pub(in crate::windows_app) struct State {
    pub(in crate::windows_app) words: SharedString,
    pub(in crate::windows_app) tone: Tone,
    pub(in crate::windows_app) marker: Option<AnyElement>,
    pub(in crate::windows_app) clock: SharedString,
    pub(in crate::windows_app) clock_marker: Option<AnyElement>,
}

/// The quiet way back at the left of the water, with its words and as an
/// arrow for a small window. Only the one that fits is drawn.
pub(in crate::windows_app) struct WayBack {
    label: &'static str,
    words: AnyElement,
    /// `None` when the words cannot give way.
    arrow: Option<AnyElement>,
}

/// `bind` gives the button its action and its accessibility marker.
pub(in crate::windows_app) fn way_back(
    id: impl Into<ElementId>,
    label: &'static str,
    disabled: bool,
    bind: impl Fn(Stateful<Div>) -> Stateful<Div>,
) -> WayBack {
    let id = id.into();
    WayBack {
        label,
        words: bind(shared::way_back(id.clone(), label, disabled)).into_any_element(),
        arrow: Some(bind(shared::short_way_back(id, label, disabled)).into_any_element()),
    }
}

/// An answer in the place of the way back, such as Keep meeting running. It
/// goes nowhere, so its words have no arrow.
pub(in crate::windows_app) fn answer_back(
    id: impl Into<ElementId>,
    label: &'static str,
    theme: Theme,
    bind: impl Fn(Stateful<Div>) -> Stateful<Div>,
) -> WayBack {
    let id = id.into();
    let words = kit::button(id.clone(), label)
        .role(Role::Quiet)
        .build(theme)
        .map(|back| match theme.system_colors {
            // Its outline would leave the window with large text.
            true => back.ml(px(-9.)),
            false => back.ml(rems(-0.5625)),
        });
    WayBack {
        label,
        words: bind(words).into_any_element(),
        arrow: Some(bind(shared::short_way_back(id, label, false)).into_any_element()),
    }
}

/// The page's one primary button, for [`Screen::primary`] or
/// [`Screen::forward`]. It names the outcome.
pub(in crate::windows_app) fn primary(
    id: impl Into<ElementId>,
    label: &'static str,
) -> kit::Button {
    kit::button(id, label).role(Role::Primary).size(Size::Large)
}

/// The other button beside the primary, for [`Screen::other`].
pub(in crate::windows_app) fn secondary(
    id: impl Into<ElementId>,
    label: &'static str,
) -> kit::Button {
    kit::button(id, label).role(Role::Secondary)
}

/// The window's own tools at the right of the header. The frame draws them
/// in this order on every page.
#[derive(Default)]
pub(super) struct Tools {
    pub(super) privacy: Option<Privacy>,
    /// Settings, Actions and Collapse, each when the page offers it.
    pub(super) icons: Vec<AnyElement>,
    /// Hide for full-display sharing. In a meeting Actions keeps it when the
    /// row has no room.
    pub(super) hide: Option<AnyElement>,
}

/// The privacy toggle, with its words and as an icon.
pub(super) struct Privacy {
    pub(super) label: &'static str,
    pub(super) words: AnyElement,
    pub(super) icon: AnyElement,
}

impl Tools {
    /// How wide the tools are with the words of Privacy and without them, in
    /// points on screen.
    fn widths(&self, scale: f32, window: &mut Window) -> [f32; 2] {
        let icons = self.icons.len() + usize::from(self.hide.is_some());
        let icons = icons + usize::from(self.privacy.is_some());
        let least = icons as f32 * TOOL * 16. * scale + icons.saturating_sub(1) as f32 * TOOL_GAP;
        let words = self.privacy.as_ref().map_or(0., |privacy| {
            let words = words_width(privacy.label.into(), text::body(), window);
            // Padding, the shield, its gap and the border, less the square
            // that is counted already.
            words + (2. * 0.625 + 0.875 - TOOL) * 16. * scale + space::S + 2.
        });
        [least + words, least]
    }

    fn row(self, words: bool) -> Div {
        let privacy = self.privacy.map(|privacy| match words {
            true => privacy.words,
            false => privacy.icon,
        });
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(TOOL_GAP))
            .children(privacy)
            .children(self.icons)
            .children(self.hide)
    }
}

/// How the way back and the buttons share the water.
#[derive(Debug, PartialEq)]
struct SharedWater {
    /// The way back is only its arrow.
    arrow: bool,
    /// The other button ends the page instead.
    moved: bool,
    /// What is left between them, in points on screen.
    free: f32,
}

/// Shares `room` points between the way back, with its words and as an arrow,
/// and the two buttons, each on one line and at its narrowest. The words of
/// the way back give way first, and then the other button leaves, so that
/// both keep their words on one line. Only a primary that is alone wraps. It
/// is never cut and never leaves the water.
fn share_water(room: f32, lead: [f32; 2], primary: [f32; 2], other: [f32; 2]) -> SharedWater {
    let moved = lead[1] + primary[0] + other[0] > room;
    let beside = if moved { 0. } else { other[0] };
    let left = room - primary[0] - beside;
    let arrow = lead[0] > left;
    SharedWater {
        arrow,
        moved: moved && other[0] > 0.,
        free: left - lead[usize::from(arrow)],
    }
}

impl Screen {
    /// A page that `headline` names. `body` is what scrolls under it.
    pub(in crate::windows_app) fn new(
        id: &'static str,
        headline: impl Into<SharedString>,
        body: Div,
    ) -> Self {
        Self::with(
            id,
            Head::Headline(Headline {
                label: headline.into(),
                marker: None,
                trouble: None,
                display: false,
            }),
            body,
        )
    }

    /// A page of the running meeting. The header says its state instead of a
    /// headline.
    pub(in crate::windows_app) fn meeting(id: &'static str, state: State, body: Div) -> Self {
        Self::with(id, Head::State(state), body)
    }

    fn with(id: &'static str, head: Head, body: Div) -> Self {
        Self {
            id,
            head,
            held: Vec::new(),
            body,
            scroll: None,
            welcome: false,
            steps: None,
            back: None,
            words: None,
            other: None,
            primary: None,
            enter: None,
        }
    }

    /// The headline's accessibility element.
    pub(in crate::windows_app) fn named(mut self, marker: Option<impl IntoElement>) -> Self {
        if let Head::Headline(headline) = &mut self.head {
            headline.marker = marker.map(IntoElement::into_any_element);
        }
        self
    }

    /// The headline says what went wrong. `dismiss` closes the message.
    pub(in crate::windows_app) fn trouble(mut self, dismiss: Option<impl IntoElement>) -> Self {
        if let Head::Headline(headline) = &mut self.head {
            headline.trouble = Some(dismiss.map(IntoElement::into_any_element));
        }
        self
    }

    /// Something that stays in sight between the header and the page, such
    /// as a failure. In a very low window it scrolls with the page.
    pub(in crate::windows_app) fn held(mut self, held: Option<impl IntoElement>) -> Self {
        self.held.extend(held.map(IntoElement::into_any_element));
        self
    }

    /// Follows where the page is scrolled to.
    pub(in crate::windows_app) fn scroll(mut self, scroll: &ScrollHandle) -> Self {
        self.scroll = Some(scroll.clone());
        self
    }

    /// The place in setup, on the waterline.
    pub(in crate::windows_app) fn steps(mut self, steps: Steps) -> Self {
        self.steps = Some(steps);
        self
    }

    /// The first page of all: the water is deeper there, and the page ends
    /// above the picture the landscape draws around it.
    pub(in crate::windows_app) fn welcome(mut self) -> Self {
        self.welcome = true;
        if let Head::Headline(headline) = &mut self.head {
            headline.display = true;
        }
        self
    }

    pub(in crate::windows_app) fn back(mut self, back: Option<WayBack>) -> Self {
        self.back = back;
        self
    }

    /// A meeting's own controls in the water: who Freely hears at the left
    /// and the way out at the right. They fit themselves to the window.
    pub(in crate::windows_app) fn controls(
        mut self,
        audio: impl IntoElement,
        end: impl IntoElement,
    ) -> Self {
        self.back = Some(WayBack {
            label: "",
            words: audio.into_any_element(),
            arrow: None,
        });
        self.primary = Some(Button {
            label: "",
            fit: Fit::Primary,
            keycap: None,
            control: Control::Own(end.into_any_element()),
        });
        self
    }

    /// A quiet sentence that may give way to the buttons.
    pub(in crate::windows_app) fn promise(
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
    pub(in crate::windows_app) fn reason(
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

    /// The other button beside the primary. `label` is the button's words.
    pub(in crate::windows_app) fn other(
        mut self,
        label: &'static str,
        button: Stateful<Div>,
    ) -> Self {
        self.other = Button::new(button, label, Fit::Secondary);
        self
    }

    /// The page's one primary button. `label` is the button's words.
    pub(in crate::windows_app) fn primary(
        mut self,
        label: &'static str,
        button: Stateful<Div>,
    ) -> Self {
        let button = button.py(px(space::XS));
        self.primary = Button::new(button, label, Fit::Primary);
        self
    }

    /// Says beside the primary's words that Enter runs it, after
    /// [`Self::enter`]. Starting and ending a meeting do, as on the Mac.
    pub(in crate::windows_app) fn keycap(mut self) -> Self {
        if let Some(button) = &mut self.primary {
            button.keycap = Some(self.enter.is_some());
        }
        self
    }

    /// The primary that goes on to the next page. The arrow gives its room
    /// to the words when they need it.
    pub(in crate::windows_app) fn forward(
        mut self,
        label: &'static str,
        button: Stateful<Div>,
    ) -> Self {
        let button = button
            .py(px(space::XS))
            .child(adaptive(|room, _| match room.narrow() {
                // Out of the flow, so it leaves no gap beside the words.
                true => div().absolute(),
                false => div().child(icon_sized(Icon::ArrowRight, rems(1.125))),
            }));
        self.primary = Button::new(button, label, Fit::Forward);
        self
    }

    /// What the primary does, for Enter while no control has the keyboard. A
    /// page whose primary allows, agrees or deletes never gives it, and one
    /// that has to wait gives `None`.
    pub(in crate::windows_app) fn enter(
        mut self,
        step: Option<impl Fn(&mut SetupWindow, &mut Window, &mut Context<SetupWindow>) + 'static>,
    ) -> Self {
        self.enter = step.map(|step| Rc::new(step) as Enter);
        self
    }

    /// Where the page is scrolled to, for the window that draws it. `last` is
    /// the page before, which may be the same one.
    pub(super) fn scrolled(
        &mut self,
        last: &(&'static str, ScrollHandle),
    ) -> (&'static str, ScrollHandle) {
        let scroll = self.scroll.get_or_insert_with(|| {
            if last.0 == self.id {
                last.1.clone()
            } else {
                ScrollHandle::new()
            }
        });
        (self.id, scroll.clone())
    }

    /// Takes out what Enter does, for the window that draws the page.
    pub(super) fn take_enter(&mut self) -> Option<Enter> {
        self.enter.take()
    }

    /// Draws the page in the panel, from the window's title bar to its foot.
    /// While a meeting runs, its voices stand on the waterline of every page
    /// and the page keeps clear of them.
    pub(super) fn draw(self, tools: Tools, style: Style) -> impl IntoElement {
        adaptive(move |room, window| self.frame(tools, style, room, window))
    }

    fn frame(
        mut self,
        tools: Tools,
        style: Style,
        room: Room,
        window: &mut Window,
    ) -> Stateful<Div> {
        let theme = style.theme;
        let (back, moved, small) = self.fit(theme, room, window);
        let [top, gap] = if room.low() {
            [space::S, space::S]
        } else if room.tight() {
            [space::L, space::S]
        } else {
            [PANEL_INSET, space::L]
        };
        let (header, opening) = self.head.row(tools, style, room, window);
        let mut held = stack().gap(px(space::S));
        let holds = !self.held.is_empty();
        held = held.children(self.held);
        let (held, moving) = match (holds, room.low()) {
            (false, _) => (None, None),
            (true, false) => (Some(held.flex_none().mb(px(gap))), None),
            // In the list words begin further in than containers do.
            (true, true) => (None, Some(held.mx(px(-INSET)).mb(px(gap)))),
        };
        // Above the line a reason would leave the lowest window no page at all,
        // so there it follows the headline in the page.
        let reason = self
            .words
            .take_if(|words| words.reason && room.height < LOWEST);
        let page = stack()
            .children(moving)
            .children(opening.map(|headline| stack().pb(px(gap)).child(whole(headline))))
            .children(reason.map(|words| words.line().pb(px(gap))))
            .child(self.body)
            .children(moved.map(|button| div().flex().pt(px(space::L)).child(whole(button))));
        // The list begins a margin early, or it would cut the focus ring of
        // its first row.
        let list = list(self.id, page).mt(px(-MARGIN)).pt(px(MARGIN));
        let list = match &self.scroll {
            Some(scroll) => list.track_scroll(scroll),
            None => list,
        };
        let mut water = Water::default()
            .lead(back)
            .other(self.other.map(|button| button.in_water(theme)))
            .primary(self.primary.map(|button| button.in_water(theme)))
            .small_words(small);
        if style.voices {
            water = water.clear(horizon::clearance(room.scale));
        }
        if let Some(steps) = self.steps {
            water = water.steps(steps).clear(STEP_SUN);
        }
        if let Some(words) = self.words {
            water = match words.reason {
                true => water.reason(words.copy, words.marker),
                false => water.promise(words.copy, words.marker),
            };
        }
        div()
            .id("primary-column")
            .relative()
            .tab_group()
            .size_full()
            .flex()
            .flex_col()
            .px(px(PANEL_INSET))
            .pb(px(PANEL_INSET))
            .pt(px(top))
            .child(header.mb(px(gap)))
            .children(held)
            .child(list)
            .children(self.welcome.then(|| {
                let reflection = landscape::reflection(window);
                let deep = horizon::footer_height(room.scale) + reflection;
                let sky = f32::from(window.viewport_size().height) - deep;
                let hills = (0.24 * sky).min(92.);
                div().flex_none().h(px(hills + reflection))
            }))
            .child(water)
    }

    /// Takes the way back in the form that fits, and the other button when it
    /// has to leave the water for the end of the page. Also says whether the
    /// words beside them need a smaller size.
    fn fit(
        &mut self,
        theme: Theme,
        room: Room,
        window: &mut Window,
    ) -> (Option<AnyElement>, Option<AnyElement>, bool) {
        let mut widths = |button: &Option<Button>| match button {
            Some(button) => {
                let [line, word] = button.fit.widths(button.label, room, window);
                // The water holds two lines of words.
                [line, word.max(0.7 * line)].map(|width| width + space::M)
            }
            None => [0.; 2],
        };
        let [primary, other] = [&self.primary, &self.other].map(&mut widths);
        let lead = self.back.as_ref().map_or([0.; 2], |back| {
            // The arrow, its gap and the padding around both.
            let words = words_width(back.label.into(), text::body(), window) + 34. * room.scale;
            let arrow = back.arrow.as_ref().map(|_| TOOL * 16. * room.scale);
            [words, arrow.unwrap_or(words)]
        });
        // Between the way back and the buttons stands the place for words.
        let width = f32::from(window.viewport_size().width) - 2. * PANEL_INSET;
        let width = width - INSET - space::S - space::M;
        let mut shared = share_water(width, lead, primary, other);
        if let Some(button) = &mut self.primary {
            // A third line would leave the water.
            if primary[1] > width - lead[usize::from(shared.arrow)] {
                button.small();
            }
            // Before any words give way, the keycap does.
            let keycap = button.keycap_width(window);
            let words = self.words.as_ref().map_or(0., |words| {
                words_width(words.copy.clone(), text::body(), window)
            });
            if room.narrow() || shared.arrow || shared.moved || shared.free < keycap + words {
                button.keycap = None;
            } else {
                shared.free -= keycap;
            }
        }
        // A promise that has less than half of its line gives way too. Welcome
        // moves its line to the page instead.
        self.words.take_if(|words| {
            let line = words_width(words.copy.clone(), text::body(), window);
            let no_room = self.other.is_some() && line > 2. * shared.free;
            !words.reason && (no_room || (self.welcome && !room.wide()))
        });
        // Without a way back the words begin at the page's edge.
        let free = match self.back {
            Some(_) => shared.free,
            None => shared.free + space::S + space::M,
        };
        let small = self
            .words
            .as_ref()
            .is_some_and(|words| fills_the_water(words.copy.clone(), free, window));
        let back = self.back.take().map(|back| match back.arrow {
            Some(arrow) if shared.arrow => arrow,
            _ => back.words,
        });
        let moved = self.other.take_if(|_| shared.moved);
        (back, moved.map(|button| button.in_water(theme)), small)
    }

    /// Draws the page as an editor of the Settings window, whose own frame
    /// scrolls it. The way back, the words of the water and the buttons come
    /// after it, for the foot of the window, where nothing moves when the
    /// words come and go.
    pub(in crate::windows_app) fn in_settings(self, style: Style) -> (Div, Option<Div>) {
        let (label, marker, trouble) = match self.head {
            Head::Headline(headline) => (headline.label, headline.marker, headline.trouble),
            Head::State(state) => (state.words, state.marker, None),
        };
        let theme = style.theme;
        let title = stack()
            .relative()
            .min_w_0()
            .flex_1()
            .children(marker)
            .child(lines(text::title(), move || {
                kit::title(theme, label.clone())
            }));
        let headline = div()
            .flex()
            .items_center()
            .gap(px(space::M))
            .when(trouble.is_some(), |line| {
                line.child(
                    icon_sized(Icon::Error, rems(1.375))
                        .flex_none()
                        .text_color(rgb(theme.palette.danger)),
                )
            })
            .child(title)
            .children(trouble.flatten());
        // It stays at the left where it has a line of its own as well.
        let back = self
            .back
            .map(|back| div().mr_auto().child(whole(back.words)));
        let other = self.other.map(Button::in_settings);
        let primary = self.primary.map(Button::in_settings);
        let mut words = self.words.map(Words::line);
        // The same places as in the water: the way back at the left, what the
        // page says and its action at the right.
        let foot = (back.is_some() || other.is_some() || primary.is_some()).then(|| {
            let words = words.take().map(|words| {
                div()
                    .flex()
                    .flex_1()
                    .min_w(rems(9.))
                    .justify_end()
                    .child(words.min_w_0())
            });
            // The margin beside Back takes no part of the line it shares with
            // the others, whose gaps would go with it.
            let space = words.is_none().then(|| div().flex_1());
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap(px(space::M))
                .children(back)
                .children(words)
                .children(space)
                .children(other)
                .children(primary)
        });
        let page = stack()
            .gap(px(space::L))
            .child(headline)
            .children(self.held)
            .child(self.body)
            .children(words);
        (page, foot)
    }
}

/// The width of a clock whatever it shows. A narrow digit would otherwise
/// bring a word back beside it for a second.
pub(in crate::windows_app) fn clock_width(clock: &str, window: &mut Window) -> f32 {
    let widest: String = clock
        .chars()
        .map(|letter| if letter.is_ascii_digit() { '0' } else { letter })
        .collect();
    words_width(widest.into(), text::heading(), window)
}

impl Head {
    /// The header row, and the headline when it has no room beside the tools
    /// and opens the page instead.
    fn row(
        self,
        mut tools: Tools,
        style: Style,
        room: Room,
        window: &mut Window,
    ) -> (Div, Option<Div>) {
        let width = f32::from(window.viewport_size().width) - 2. * PANEL_INSET - INSET;
        let row = |words: Option<Div>, tools: Div| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_between()
                .gap(px(WORDS_GAP))
                .pl(px(INSET))
                .min_h(rems(if room.tight() { TOOL } else { 2.125 }))
                .child(words.unwrap_or_else(div).flex_1().min_w_0())
                .child(tools)
        };
        match self {
            Head::Headline(headline) => {
                let widths = tools.widths(room.scale, window);
                let gap = if widths[0] > 0. { WORDS_GAP } else { 0. };
                let [largest, smallest] = headline.sizes(room);
                let beside = headline.beside(room);
                let natural = words_width(headline.label.clone(), rems(largest), window);
                let shared = share_row(natural, largest, smallest, width - gap - beside, widths);
                let left = width - gap - widths[usize::from(!shared.words)];
                let tools = tools.row(shared.words);
                // Without tools the row is the headline's alone.
                if shared.below && widths[0] > 0. {
                    let line = headline.line(width - INSET, style, room, window);
                    (row(None, tools), Some(line))
                } else {
                    (
                        row(Some(headline.line(left, style, room, window)), tools),
                        None,
                    )
                }
            }
            Head::State(state) => {
                let heading = text::heading().0;
                let words = words_width(state.words.clone(), text::heading(), window);
                let clock = clock_width(&state.clock, window);
                let alert = match state.tone {
                    Tone::Warning | Tone::Danger => 16. * room.scale + space::S,
                    _ => 0.,
                };
                let natural = alert + words + space::M + clock;
                let left = width - WORDS_GAP;
                let mut timed = true;
                let widths = tools.widths(room.scale, window);
                let mut shared = share_row(natural, heading, heading, left, widths);
                let mut taken = widths[usize::from(!shared.words)];
                if shared.below {
                    // The state is worth more than a second way to hide the
                    // panel, which Actions offers too, and then than the clock.
                    tools.hide = None;
                    shared.words = false;
                    let [_, icons] = tools.widths(room.scale, window);
                    timed = natural <= left - icons;
                    taken = icons;
                }
                // The mark only takes what the words, the clock and the
                // tools leave.
                let said = if timed { natural } else { alert + words };
                let mark = MARK * 16. * room.scale + space::S + space::XXS;
                let marked = said + mark <= left - taken;
                let row = row(
                    Some(state.line(marked, timed, style, window)),
                    tools.row(shared.words),
                );
                (row, None)
            }
        }
    }
}

impl Headline {
    /// The largest and the smallest size of a headline, in rems.
    fn sizes(&self, room: Room) -> [f32; 2] {
        let largest = match (room.tight(), self.display) {
            (true, _) => text::title(),
            (false, false) => text::headline(),
            (false, true) => text::display(),
        };
        // In the smallest room a second line would take half of the page.
        let smallest = if room.narrow() { text::body().0 } else { 1.125 };
        [largest.0, smallest]
    }

    /// What stands in the headline's line beside its words, in points on
    /// screen.
    fn beside(&self, room: Room) -> f32 {
        let Some(dismiss) = &self.trouble else {
            return 0.;
        };
        let close = match dismiss {
            Some(_) => TOOL * 16. * room.scale + space::S,
            None => 0.,
        };
        Self::alert(room) * 16. * room.scale + space::M + close
    }

    fn alert(room: Room) -> f32 {
        if room.tight() {
            1.125
        } else {
            1.5
        }
    }

    /// The headline in a line `width` points wide.
    fn line(self, width: f32, style: Style, room: Room, window: &mut Window) -> Div {
        let [largest, smallest] = self.sizes(room);
        let left = width - self.beside(room);
        let title = one_line(self.label, largest, smallest, left, window);
        let trouble = self.trouble.is_some();
        div()
            .flex()
            .items_center()
            .gap(px(space::M))
            .when(trouble, |line| {
                line.child(
                    icon_sized(Icon::Error, rems(Self::alert(room)))
                        .flex_none()
                        .text_color(rgb(style.theme.palette.danger)),
                )
            })
            .child(
                stack()
                    .relative()
                    .min_w_0()
                    .when(!trouble, |words| words.flex_1())
                    .children(self.marker)
                    .child(title),
            )
            .children(self.trouble.flatten())
    }
}

/// The width of the mark, in rems.
pub(super) const MARK: f32 = 1.3;

/// The mark for a state: its bars stand while Freely listens and lie down as
/// dots while it does not. A problem has its icon there.
pub(super) fn mark(theme: Theme, tone: Tone) -> Option<Div> {
    let pulse = match tone {
        Tone::Danger | Tone::Warning => return None,
        Tone::Accent => kit::Pulse::Alive,
        _ => kit::Pulse::Still,
    };
    Some(kit::mark(theme, pulse))
}

impl State {
    /// The state's words, the mark when it is `marked` and the clock when it
    /// is `timed`.
    fn line(self, marked: bool, timed: bool, style: Style, window: &Window) -> Div {
        let p = style.theme.palette;
        let glyph = match self.tone {
            Tone::Danger => Some(Icon::Error),
            Tone::Warning => Some(Icon::Warning),
            _ => None,
        };
        let ink = if glyph.is_some() {
            p.tone(self.tone)
        } else {
            p.ink
        };
        div()
            .flex()
            .items_center()
            .gap(px(space::M))
            .child(
                div()
                    .flex()
                    .relative()
                    .min_w_0()
                    .items_center()
                    .gap(px(space::S))
                    .children(self.marker)
                    .children(
                        marked
                            .then(|| mark(style.theme, self.tone))
                            .flatten()
                            .map(|mark| mark.mr(px(space::XXS))),
                    )
                    .children(glyph.map(|glyph| icon_sized(glyph, rems(1.)).text_color(rgb(ink))))
                    .child(
                        text_lines::cut(1, move || self.words.clone())
                            .text_size(text::heading())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(ink)),
                    ),
            )
            .children(timed.then(|| {
                div()
                    .relative()
                    .flex_none()
                    .text_size(text::heading())
                    .font(tabular_figures(window))
                    .text_color(rgb(p.muted))
                    .children(self.clock_marker)
                    .child(self.clock)
            }))
    }
}

/// Whether `copy` takes more than the two lines the water holds, or leaves
/// its last line to a mark such as the ellipsis, which GPUI wraps by itself.
/// A button that cannot run is a little narrower than its label says, so a
/// few more points of `width` are tried as well.
fn fills_the_water(copy: SharedString, width: f32, window: &mut Window) -> bool {
    let run = window.text_style().to_run(copy.len());
    let size = window.rem_size() * text::body().0;
    [0., 4., 8.].into_iter().any(|more| {
        let width = Some(px((width + more).max(1.)));
        let shaped = window.text_system().shape_text(
            copy.clone(),
            size,
            std::slice::from_ref(&run),
            width,
            None,
        );
        shaped.is_ok_and(|lines| {
            lines.first().is_some_and(|line| {
                let starts = line
                    .wrap_boundaries()
                    .iter()
                    .map(|end| line.runs()[end.run_ix].glyphs[end.glyph_ix].index);
                breaks_up(&copy, starts)
            })
        })
    })
}

/// `starts` is where every line after the first begins.
fn breaks_up(copy: &str, starts: impl ExactSizeIterator<Item = usize>) -> bool {
    starts.len() > 1
        || starts
            .last()
            .is_some_and(|last| !copy[last..].contains(char::is_alphanumeric))
}

/// The window's font with figures of one width, so a running clock never
/// moves what stands beside it.
fn tabular_figures(window: &Window) -> Font {
    Font {
        features: FontFeatures(Arc::new(vec![("tnum".into(), 1)])),
        ..window.text_style().font()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_water_gives_up_the_words_of_the_way_back_before_a_button() {
        let lead = [80., 26.];
        let primary = [170., 119.];
        let other = [140., 98.];
        let share = |room, other| share_water(room, lead, primary, other);
        // Everything on one line, and the rest is for words.
        let wide = share(600., other);
        assert_eq!((wide.arrow, wide.moved, wide.free), (false, false, 210.));
        assert_eq!(
            (share(389., other).arrow, share(389., other).moved),
            (true, false)
        );
        assert!(!share(336., other).moved);
        // The primary stays, and the way back may have its words again.
        assert_eq!(
            (share(335., other).arrow, share(335., other).moved),
            (false, true)
        );
        assert!(share(242., other).arrow);
        let one = share(250., [0.; 2]);
        assert_eq!((one.arrow, one.moved, one.free), (false, false, 0.));
        assert!(!share(100., [0.; 2]).moved);
    }

    #[test]
    fn words_get_smaller_before_they_fill_the_water_or_lose_their_ellipsis() {
        let copy = "Checking the speech model…";
        let ellipsis = copy.find('…').unwrap();
        assert!(!breaks_up(copy, [].into_iter()));
        assert!(!breaks_up(copy, [13].into_iter()));
        assert!(breaks_up(copy, [ellipsis].into_iter()));
        assert!(breaks_up(copy, [9, 20].into_iter()));
    }
}
