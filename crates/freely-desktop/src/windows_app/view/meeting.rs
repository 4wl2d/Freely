//! The running meeting. The question comes first, then the two views, then
//! what is read, straight on the sky. Who Freely hears and the way out stand
//! in the water.
pub(super) mod bind;
mod compact;
pub(super) mod composer;
mod ending;
mod fill;
mod footer;
mod messages;
mod notice;
mod preferences;
pub(super) mod reading;
mod sheet;
pub(super) mod state;
mod stopped;
pub(super) mod transcript;
mod views;
mod words;

use super::meeting_answer::ReadOn;
use super::page::Screen;
use super::style::Style;
use crate::windows_app::accessibility::{Frame, Target};
use crate::windows_app::meeting_layout::Tab;
use crate::windows_app::{LiveMeeting, SetupWindow};
use fill::{fill, height, late, Parts};
use freely_desktop::icons::Icon;
use freely_desktop::kit::{self, Size};
use freely_desktop::page::text_lines::whole_lines;
use freely_desktop::page::{Room, PANEL_INSET};
use freely_desktop::theme::{space, text};
use gpui::{
    div, prelude::*, px, AnyElement, App, Context, Div, Pixels, ScrollHandle, Stateful, Window,
};
use std::cell::Cell;

pub(super) use compact::{compact, render_compact_meeting};
pub(super) use messages::rows as text_rows;
pub(super) use state::source_meter;

/// Between the page's edge and words that lie straight on the sky.
pub(super) const TEXT: f32 = space::XS;
/// The least height that still reads as a page: three lines and a bit.
const READING: f32 = 88.;
/// The transcript follows its last lines, so its tabs would leave with the
/// first ones. It keeps them over a shorter page.
const FOLLOWING: f32 = 60.;
/// The height of a line of an answer, with a little room under it.
const ONE_LINE: f32 = 28.;
/// Below this height a question and its buttons need all of the page.
const ASKING: f32 = 225.;
/// The least height that keeps a line for the newest words of the call.
const LIVE_LINE: f32 = 180.;

/// One look at the meeting: what every part of the page is built from.
#[derive(Clone, Copy)]
pub(super) struct Page<'a> {
    pub(super) live: &'a LiveMeeting,
    pub(super) view: &'a SetupWindow,
    pub(super) frame: Option<&'a Frame>,
    pub(super) style: Style,
    pub(super) room: Room,
    pub(super) cx: &'a Context<'a, SetupWindow>,
}

/// The page of the running meeting, among those that open over it.
pub(super) const PAGE: &str = "meeting-panel";

/// What fills the page under the view row.
pub(super) struct Reading {
    /// Stays in place over the scrolling text.
    pub(super) head: Option<AnyElement>,
    pub(super) body: AnyElement,
    /// The body fills the page itself and does not scroll with it.
    pub(super) still: bool,
    /// Follows the text, and stays in sight under a long one.
    pub(super) foot: Option<AnyElement>,
}

/// Heights that are known before the page is built, in points on screen.
#[derive(Clone, Copy, Default)]
struct Heights {
    messages: f32,
    feet: super::meeting_answer::Feet,
}

/// The meeting's page.
pub(super) fn render_meeting(
    live: &LiveMeeting,
    view: &SetupWindow,
    frame: Option<&Frame>,
    style: Style,
    window: &mut Window,
    cx: &Context<SetupWindow>,
) -> Screen {
    let page = Page {
        live,
        view,
        frame,
        style,
        room: Room {
            // The parts that depend on the height are built later.
            height: f32::MAX,
            ..Room::of(window)
        },
        cx,
    };
    let parts = Parts {
        view: cx.entity(),
        frame: frame.cloned(),
        style,
    };
    if live.confirm_end {
        return page.ending(&parts);
    }
    let composer = live.question.is_some().then(|| {
        late(parts.clone(), |page, window| {
            // Nothing goes on before the question about cloud audio is
            // answered, and its buttons need the room of the field here.
            page.composer(window)
                .filter(|_| !page.asks_in_small())
                .unwrap_or_else(div)
        })
    });
    // Both can be opened over the preferences, from Actions.
    let (sheet, composer) = page.sheet(composer, &parts, window);
    if let Some(sheet) = sheet {
        return sheet;
    }
    if live.preferences_open {
        return page.preferences();
    }
    let (audio, end) = footer::controls(&parts);
    let reading = div().child(fill(parts, page_between));
    let told = !live.view.message_away.get() && page.tells_of_a_stopped_side(window);
    Screen::meeting(PAGE, page.header(told), reading)
        .held(composer)
        .controls(audio, end)
}

/// The page between the composer and the voices of the call.
fn page_between(
    parts: &Parts,
    room: gpui::Size<Pixels>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let width = f32::from(room.width) - 2. * PANEL_INSET;
    // Copies for the ruler: a part that was measured cannot be drawn in
    // another place.
    let probe = parts.with(window, cx, |page, window| {
        let messages = message_column(page.messages(window), page.gap());
        (messages, page.answer_feet())
    });
    let Some((messages, [state, shared])) = probe else {
        return div().into_any_element();
    };
    let mut measure =
        |part: Option<AnyElement>| part.map_or(0., |part| height(part, width, window, cx));
    let heights = Heights {
        messages: measure(messages),
        feet: super::meeting_answer::Feet {
            state: measure(state),
            shared: measure(shared),
        },
    };
    parts
        .with(window, cx, |page, window| {
            page.between(room, heights, window).into_any_element()
        })
        .unwrap_or_else(|| div().into_any_element())
}

/// The header names a stopped side again once its message is out of sight.
/// It is drawn before the page, so it learns that on the next frame.
fn message_moved(away: &Cell<bool>, now: bool, window: &mut Window) {
    if away.replace(now) != now {
        window.on_next_frame(|window, _| window.refresh());
    }
}

fn message_column(items: Vec<AnyElement>, gap: f32) -> Option<AnyElement> {
    (!items.is_empty()).then(|| {
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(gap))
            .children(items)
            .into_any_element()
    })
}

/// A scroll area as wide as the panel, so the light around a button is not
/// cut. Its content keeps the page's own edges.
fn scroll_area(id: &'static str, scroll: &ScrollHandle) -> Stateful<Div> {
    div()
        .id(id)
        .mx(px(-PANEL_INSET))
        .px(px(PANEL_INSET))
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(scroll)
}

impl Page<'_> {
    /// A part of the scrolling page that the edge shows whole or not at all.
    pub(super) fn whole(self, part: impl IntoElement) -> Div {
        let lines = self.live.view.lines.clone();
        div()
            .on_children_prepainted(move |bounds, _, _| lines.boxes(bounds))
            .child(freely_desktop::page::whole(part))
    }

    /// Whether the question about cloud audio has the page to itself.
    pub(super) fn asks_in_small(self) -> bool {
        self.live.view.confirm_stop_cloud && self.room.height < ASKING
    }

    /// Between the rows of the page.
    fn gap(self) -> f32 {
        if self.room.low() {
            space::S
        } else {
            space::M
        }
    }

    fn between(self, size: gpui::Size<Pixels>, heights: Heights, window: &mut Window) -> Div {
        let live = self.live;
        let scale = self.room.scale;
        let gap = if self.room.tight() {
            self.gap()
        } else {
            space::L
        };
        let tabs = live.answers();
        let own_width = size.width - px(2. * PANEL_INSET);
        let messages = message_column(self.messages(window), self.gap());
        let said = if messages.is_some() {
            heights.messages + gap
        } else {
            0.
        };
        let row = if tabs {
            Size::Small.height().0 * 16. * scale + gap
        } else {
            0.
        };
        let page = f32::from(size.height);
        let room = page - said - row;
        let follows = live.tab() == Tab::Transcript;
        let least = if follows { FOLLOWING } else { READING };
        // Without room for a few lines, the tabs and the page scroll
        // together, and the messages with them.
        // So do the tabs alone where not one line would stay under them.
        let together = room < least * scale
            && (messages.is_some() || !self.room.low() || room < ONE_LINE * scale);
        // A question that leaves no room for the row under it takes it all.
        let asks_alone = live.view.confirm_stop_cloud && room + gap < 0.;
        let news = heights.messages > live.view.told.replace(heights.messages);
        let live_line = (!together && room > LIVE_LINE * scale)
            .then(|| self.live_line(window))
            .flatten();
        let widths = self.view_widths(window);
        let in_tabs = tabs && widths.hold_a_tool(f32::from(own_width));
        let read_on = ReadOn::place(
            self.room.width,
            live_line.is_some(),
            !self.room.low(),
            in_tabs,
        );
        let views = tabs.then(|| self.views(widths, read_on, window));
        // Where not one line would stay under the tabs, the words of an
        // answer come first and the tabs follow them.
        let words_first = !follows && live.answer_written() && room < ONE_LINE * scale;
        let (views, views_last) = if words_first {
            (None, views)
        } else {
            (views, None)
        };
        // The transcript follows its last words, which would take a message
        // out of sight. A question that was just asked has to be seen too.
        let (told, above) = if follows || live.view.confirm_stop_cloud {
            (messages, None)
        } else {
            (None, messages)
        };
        let scroll = live.scroll();
        // Someone who has read on in an answer sees a new message as well.
        if together && news && above.is_some() {
            scroll.set_offset(gpui::Point::default());
        }
        if !(together && above.is_some()) {
            message_moved(&live.view.message_away, false, window);
        }
        let shown = live
            .answer
            .presentation
            .displayed()
            .map(|answer| answer.id())
            .or(live.answer.controls.stop);
        if !together && !follows {
            live.view.follow.leave(scroll);
        }
        live.view.follow.answer(
            shown.filter(|_| together && !follows),
            news && above.is_some(),
        );
        let lines = &live.view.lines;
        lines.clear();
        // A reader at the last words stays there when a message, a control
        // or a smaller window takes room from the page.
        if follows
            && live.view.selection.is_none()
            && scroll.offset().y + scroll.max_offset().height <= px(1.)
        {
            scroll.scroll_to_bottom();
        }
        let reading = if follows {
            self.transcript(room, in_tabs, window)
        } else {
            self.answer(room, heights.feet, read_on, window)
        };
        let column = |gap: f32| div().flex().flex_col().gap(px(gap));
        let page_column = div()
            .relative()
            .size_full()
            .px(px(PANEL_INSET))
            .flex()
            .flex_col()
            .gap(px(gap));
        let between = if self.room.tight() {
            space::XS
        } else {
            space::M
        };
        let page_column = if together {
            page_column
                .children(told.map(|told| {
                    // Nothing goes on before a question is answered.
                    let kept = if self.asks_in_small() {
                        -space::S
                    } else if live.view.confirm_stop_cloud {
                        0.
                    } else {
                        least * scale / 2.
                    };
                    div()
                        .id("meeting-messages")
                        .flex_none()
                        // In the place of the question field.
                        .when(self.asks_in_small(), |told| told.mt(px(-space::S)))
                        .max_h(px((page - kept).max(0.)))
                        .overflow_y_scroll()
                        .child(told)
                }))
                .children((!asks_alone).then(|| {
                    scroll_area("meeting-controls-and-content", scroll)
                        .flex_1()
                        .child(
                            whole_lines(
                                column(gap)
                                    .w(own_width)
                                    .children(above.map(|above| {
                                        let away = live.view.message_away.clone();
                                        let page = scroll.clone();
                                        div()
                                            .on_children_prepainted(move |parts, window, _| {
                                                let top = page.bounds().top() - px(1.);
                                                let cut = parts.iter().any(|part| part.top() < top);
                                                message_moved(&away, cut, window);
                                            })
                                            .child(self.whole(above))
                                    }))
                                    .children(views.map(|views| self.whole(views)))
                                    .child(
                                        column(between)
                                            .on_children_prepainted(live.view.follow.keep(
                                                lines.clone(),
                                                scroll.clone(),
                                                reading.head.is_some(),
                                                px(2. * 16. * text::reading_line().0 * scale),
                                            ))
                                            .children(reading.head.map(|head| self.whole(head)))
                                            .child(reading.body)
                                            .children(reading.foot.map(|foot| self.whole(foot))),
                                    )
                                    .children(views_last.map(|views| self.whole(views)))
                                    .into_any_element(),
                                lines.clone(),
                                scroll.clone(),
                            )
                            .thumb(),
                        )
                }))
        } else {
            let area = if reading.still {
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(reading.body)
                    .into_any_element()
            } else {
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .min_h_0()
                    .child(scroll_area("session-content", scroll).child({
                        let text = whole_lines(
                            div().w(own_width).child(reading.body).into_any_element(),
                            lines.clone(),
                            scroll.clone(),
                        );
                        if read_on == ReadOn::Thumb && !follows {
                            text.thumb()
                        } else {
                            text
                        }
                    }))
                    .children(
                        (read_on == ReadOn::Beside)
                            .then(|| self.read_on_control())
                            .flatten()
                            .map(|control| control.absolute().right(px(TEXT)).bottom_0()),
                    )
                    .into_any_element()
            };
            let live_line = live_line.map(|line| {
                let read_on = (read_on == ReadOn::LiveLine)
                    .then(|| self.read_on_control())
                    .flatten();
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(space::S))
                    .child(line.flex_1().min_w_0())
                    .children(read_on.map(|control| control.flex_none().mr(px(TEXT))))
            });
            page_column
                .children(told)
                .children(above)
                .children(views)
                .child(
                    column(between)
                        .flex_1()
                        .min_h_0()
                        .children(reading.head)
                        .child(area)
                        .children(reading.foot)
                        // Short text stays at the top and the newest words
                        // of the call at the foot of the page.
                        .when(!reading.still, |column| column.child(div().flex_1()))
                        .children(live_line),
                )
        };
        self.read_with_keys(
            page_column.children(
                self.reading_tools()
                    .map(|tools| tools.right(px(PANEL_INSET + TEXT)).bottom(px(0.))),
            ),
        )
    }
}

/// A tool among those of the window in the header.
fn header_tool(
    frame: Option<&Frame>,
    style: Style,
    cx: &Context<SetupWindow>,
    target: Target,
    (id, icon): (&'static str, Icon),
    name: &'static str,
) -> Stateful<Div> {
    let button = kit::icon_button(id, icon).size(Size::Small);
    super::controls::activate(
        button.build(style.theme),
        true,
        cx,
        move |view, window, cx| view.invoke_meeting_panel_button(target, window, cx),
    )
    .tooltip(kit::tooltip(style.theme, name))
    .relative()
    .when_some(frame, |button, frame| {
        button.child(frame.marker(target, name.into(), None))
    })
}

/// Actions, among the header's tools.
pub(super) fn actions(
    frame: Option<&Frame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Stateful<Div> {
    let name = style.t("Actions · Ctrl+K", "Действия · Ctrl+K");
    let look = ("open-actions", Icon::Search);
    header_tool(frame, style, cx, Target::OpenActions, look, name)
}

/// Collapse, among the header's tools.
pub(super) fn collapse(
    frame: Option<&Frame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Stateful<Div> {
    let name = style.t("Collapse", "Свернуть");
    let look = ("collapse-meeting", Icon::Collapse);
    header_tool(frame, style, cx, Target::CollapseMeeting, look, name)
}
