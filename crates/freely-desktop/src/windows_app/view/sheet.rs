//! A page of the meeting that asks one thing: what the AI may see, or which
//! window others see. The composer stays above it. Under it come the page's
//! question, what scrolls, and the water with the way back and the page's
//! one action. Ask about screen and Presentation both build one.
use crate::windows_app::accessibility::{Choice, Frame};
use crate::windows_app::view::page::{self, Room, Screen, State, WayBack};
use crate::windows_app::view::Style;
use crate::windows_app::SetupWindow;
use freely_desktop::kit;
use freely_desktop::theme::{space, text, weight};
use gpui::{
    canvas, div, point, prelude::*, px, rems, rgb, AnyElement, Context, Div, HighlightStyle,
    ScrollHandle, SharedString, Stateful, StyledText, Window,
};
use std::cell::Cell;
use std::rc::Rc;

/// The smallest a page's question gets before it wraps, in rems.
const LINE: f32 = 1.;
/// The least width of the words in a [`line`], in rems. With less, the
/// buttons go under them.
const WORDS: f32 = 12.;

/// Applies a painted choice, with the guard every control of the panel has:
/// nothing runs under Actions or while another window owns input.
fn bind(button: Stateful<Div>, choice: Choice, cx: &Context<SetupWindow>) -> Stateful<Div> {
    button.on_click(cx.listener(move |view, _, window, cx| {
        if view.actions.is_none() && view.settings_accepts_control(window) {
            choice.clone().invoke(view, window, cx);
        }
    }))
}

/// What a page or a line of the meeting is drawn with.
#[derive(Clone, Copy)]
pub(in crate::windows_app) struct Paint<'a> {
    pub(in crate::windows_app) style: Style,
    pub(in crate::windows_app) frame: Option<&'a Frame>,
    pub(in crate::windows_app) cx: &'a Context<'a, SetupWindow>,
}

impl Paint<'_> {
    /// A control and the same choice for UI Automation. `name` begins with
    /// the words on it.
    pub(in crate::windows_app) fn control(
        self,
        button: Stateful<Div>,
        name: impl Into<String>,
        choice: Choice,
    ) -> Stateful<Div> {
        bind(button, choice.clone(), self.cx)
            .relative()
            .when_some(self.frame, |button, frame| {
                button.child(frame.choice_marker(name.into(), Some(choice)))
            })
    }

    /// The page's one action, or why it has to wait. `choice` is what it
    /// stands for while it waits, if there is something to stand for.
    pub(in crate::windows_app) fn primary(
        self,
        id: &'static str,
        label: &'static str,
        choice: Option<Choice>,
        wait: Option<Option<&'static str>>,
    ) -> Stateful<Div> {
        let button = page::primary(id, label)
            .disabled(wait.is_some() || choice.is_none())
            .build(self.style.theme);
        match (wait, choice) {
            (None, Some(choice)) => self.control(button, label, choice),
            (wait, choice) => {
                let name = match wait.flatten() {
                    Some(reason) => format!("{label} · {reason}"),
                    None => label.to_owned(),
                };
                button.relative().when_some(self.frame, |button, frame| {
                    button.child(match choice {
                        Some(choice) => frame
                            .disabled_choice_marker(name, choice)
                            .into_any_element(),
                        None => frame.choice_marker(name, None).into_any_element(),
                    })
                })
            }
        }
    }

    pub(in crate::windows_app) fn secondary(
        self,
        id: &'static str,
        label: &'static str,
        choice: Choice,
    ) -> Stateful<Div> {
        let button = page::secondary(id, label).build(self.style.theme);
        self.control(button, label, choice)
    }

    /// A small button at the end of a [`line`].
    pub(in crate::windows_app) fn small(
        self,
        button: kit::Button,
        name: &'static str,
        choice: Choice,
    ) -> Stateful<Div> {
        let button = button.size(kit::Size::Small).build(self.style.theme);
        self.control(button, name, choice)
    }

    pub(in crate::windows_app) fn back(self, id: &'static str, choice: Choice) -> WayBack {
        let label = self.style.t("Back", "Назад");
        page::way_back(id, label, false, |button| {
            self.control(button, label, choice.clone())
        })
    }

    /// Words that UI Automation reads in place.
    pub(in crate::windows_app) fn spoken(self, words: Div, says: impl Into<String>) -> Div {
        words.relative().when_some(self.frame, |words, frame| {
            words.child(frame.choice_marker(says.into(), None))
        })
    }

    pub(in crate::windows_app) fn sentence(self, words: impl Into<SharedString>) -> Div {
        let words = words.into();
        self.spoken(page::sentence(words.clone()), words)
    }

    /// What the words beside it are about, as their title.
    pub(in crate::windows_app) fn name(self, title: impl Into<SharedString>) -> Div {
        let title = title.into();
        let shown = title.clone();
        let words = page::text_lines::cut(2, move || shown.clone())
            .text_size(text::heading())
            .line_height(rems(1.25))
            .font_weight(weight::NAME)
            .text_color(rgb(self.style.theme.palette.ink));
        self.spoken(page::stack().child(words), title)
    }
}

/// Where a page is scrolled to. Each page starts at its question.
#[derive(Clone, Default)]
pub(in crate::windows_app) struct Place {
    pub(in crate::windows_app) scroll: ScrollHandle,
    /// The page was turned and is not drawn yet.
    turned: Rc<Cell<bool>>,
}

impl Place {
    pub(in crate::windows_app) fn turn(&self) {
        self.scroll.set_offset(point(px(0.), px(0.)));
        self.turned.set(true);
    }

    /// Goes at the top of the question. In a low window the composer scrolls
    /// with the page and would leave nothing of the page in sight.
    fn start(&self) -> Div {
        let place = self.clone();
        let start = canvas(
            move |at, window, _| {
                // Elsewhere the question stands above what scrolls.
                if !place.turned.take() || !Room::of(window).low() {
                    return;
                }
                let above = at.top() - place.scroll.bounds().top() - px(page::MARGIN);
                if above > px(0.) {
                    let mut offset = place.scroll.offset();
                    offset.y -= above;
                    place.scroll.set_offset(offset);
                    window.request_animation_frame();
                }
            },
            |_, (), _, _| {},
        );
        div().absolute().top_0().size_0().child(start)
    }
}

/// A button of the water with its words.
type Button = (&'static str, Stateful<Div>);

pub(in crate::windows_app) struct Sheet {
    pub(in crate::windows_app) id: &'static str,
    /// The question.
    pub(in crate::windows_app) title: SharedString,
    pub(in crate::windows_app) place: Place,
    pub(in crate::windows_app) body: Div,
    pub(in crate::windows_app) back: WayBack,
    /// Why the primary has to wait, or what went wrong with it.
    pub(in crate::windows_app) reason: Option<SharedString>,
    pub(in crate::windows_app) other: Option<Button>,
    pub(in crate::windows_app) primary: Option<Button>,
    /// The primary's choice, for Enter. A page that sends or allows something
    /// leaves it out.
    pub(in crate::windows_app) enter: Option<Choice>,
}

impl Sheet {
    /// The page under the meeting's `state`. `above` stays in sight over the
    /// question: the composer, and a message of the meeting.
    pub(in crate::windows_app) fn screen(
        self,
        state: State,
        above: impl IntoIterator<Item = AnyElement>,
        paint: Paint,
    ) -> Screen {
        let title = self.title;
        let question = paint
            .spoken(page::stack().child(self.place.start()), title.to_string())
            .px(px(page::INSET))
            .child(page::adaptive(move |room, window| {
                let width = f32::from(window.viewport_size().width)
                    - 2. * (page::PANEL_INSET + page::INSET);
                // Apart from the question field over it, which has its own.
                let above = if room.low() { 0. } else { space::S };
                page::stack().pt(px(above)).child(page::one_line(
                    title,
                    text::title().0,
                    LINE,
                    width,
                    window,
                ))
            }));
        let mut screen = Screen::meeting(self.id, state, self.body)
            .scroll(&self.place.scroll)
            .back(Some(self.back));
        for held in above {
            screen = screen.held(Some(held));
        }
        screen = screen.held(Some(question));
        if let Some(reason) = self.reason {
            let marker = paint
                .frame
                .map(|frame| frame.choice_marker(reason.to_string(), None));
            screen = screen.reason(reason, marker);
        }
        if let Some((label, button)) = self.other {
            screen = screen.other(label, button);
        }
        if let Some((label, button)) = self.primary {
            screen = screen.primary(label, button);
        }
        screen.enter(self.enter.map(|choice| {
            move |view: &mut SetupWindow, window: &mut Window, cx: &mut Context<SetupWindow>| {
                choice.clone().invoke(view, window, cx);
            }
        }))
    }
}

/// How much of a page shows at once, in points on screen, and what has to be
/// in that page so that it is drawn again once that has changed. The list
/// gets what the header, the composer and the water leave it, so its size is
/// known only after it was laid out once.
pub(in crate::windows_app) fn in_sight(scroll: &ScrollHandle, window: &Window) -> (f32, Div) {
    let last = f32::from(scroll.bounds().size.height);
    let high = if last > 0. {
        last
    } else {
        0.3 * f32::from(window.viewport_size().height)
    };
    let scroll = scroll.clone();
    let watch = canvas(
        move |_, window, _| {
            if (f32::from(scroll.bounds().size.height) - high).abs() > 0.5 {
                window.request_animation_frame();
            }
        },
        |_, (), _, _| {},
    );
    // The room above the first line, and for the fade under the last.
    let room = high - 2. * page::MARGIN - space::XS;
    (room.max(0.), div().absolute().size_0().child(watch))
}

/// The height of a line of its words, in rems.
const SAID: f32 = 1.25;

/// One line of the meeting about something that goes on: its glyph, the words
/// and the buttons, which go under the words where the panel is narrow.
pub(in crate::windows_app) fn line(
    glyph: impl IntoElement,
    words: Div,
    buttons: impl IntoIterator<Item = Stateful<Div>>,
) -> Div {
    let row = || {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(px(space::M))
            .gap_y(px(space::XS))
    };
    row()
        .child(
            div()
                .flex()
                .flex_1()
                .min_w(rems(WORDS))
                .items_start()
                .gap(px(space::M))
                // Beside the first line of the words.
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .h(rems(SAID))
                        .child(glyph),
                )
                .child(words.flex_1().min_w_0()),
        )
        .child(row().max_w_full().children(buttons))
}

/// The words of a [`line`]: what goes on, and then what that means.
pub(in crate::windows_app) fn line_says(style: Style, title: &str, means: &str) -> Div {
    let p = style.theme.palette;
    let look = HighlightStyle {
        color: Some(rgb(p.ink).into()),
        font_weight: Some(weight::NAME),
        ..HighlightStyle::default()
    };
    let words =
        StyledText::new(format!("{title}. {means}")).with_highlights([(0..title.len() + 1, look)]);
    page::stack().child(
        div()
            .text_size(text::body())
            .line_height(rems(SAID))
            .text_color(rgb(p.muted))
            .child(words),
    )
}

/// The words of a [`line`], in one row that ends with an ellipsis.
pub(in crate::windows_app) fn line_words(style: Style, words: impl Into<SharedString>) -> Div {
    let words = words.into();
    page::text_lines::cut(1, move || words.clone())
        .text_size(text::body())
        .line_height(rems(SAID))
        .font_weight(weight::CONTROL)
        .text_color(rgb(style.theme.palette.ink))
}
