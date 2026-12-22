//! The row under the composer: Answer and Transcript, and the quick asks.
use super::Page;
use crate::windows_app::meeting_layout::{Step, Tab};
use crate::windows_app::screen_context;
use crate::windows_app::view::meeting_answer::ReadOn;
use freely_app::QuickAction;
use freely_desktop::answer_actions::AnswerAction;
use freely_desktop::icons::Icon;
use freely_desktop::kit::{self, Role, Size};
use freely_desktop::page::{words_width, PANEL_INSET};
use freely_desktop::quick_actions;
use freely_desktop::theme::{space, text, Tone};
use gpui::{div, prelude::*, px, rems, Div, FontWeight, Stateful, Window};

const ASKS: [QuickAction; 3] = [QuickAction::Say, QuickAction::Clarify, QuickAction::Summary];
const ASK_SCREEN: (&str, &str) = ("Ask about screen", "Спросить про экран");
const ANSWER: (&str, &str) = ("Answer", "Ответ");
const NEW_ANSWER: (&str, &str) = ("New answer", "Новый ответ");
const TRANSCRIPT: (&str, &str) = ("Transcript", "Транскрипт");
/// Between the words of the two tabs.
const TABS: f32 = 14.;

/// How the screen question shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Screen {
    Hidden,
    Icon,
    Words,
}

/// What the row has room for. It gives up words first, the screen question
/// before the others, and then whole asks from the right. Actions offers
/// all of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ViewFit {
    words: bool,
    /// How many asks stay, from the left.
    asks: usize,
    screen: Screen,
}

/// The widths of what may stand in the row, in points on screen.
#[derive(Clone, Copy, Debug)]
pub(super) struct Widths {
    tabs: f32,
    /// An ask that is only its icon.
    icon: f32,
    /// The asks with their words, from the left.
    asks: [f32; 3],
    /// The screen question with its words, when it is offered.
    screen: Option<f32>,
}

fn fit_views(room: f32, widths: Widths) -> ViewFit {
    let width = |fit: ViewFit| {
        let ask = |at: usize| {
            space::M
                + if fit.words {
                    widths.asks[at]
                } else {
                    widths.icon
                }
        };
        let asks: f32 = (0..fit.asks).map(ask).sum();
        let screen = match fit.screen {
            Screen::Hidden => 0.,
            Screen::Icon => space::M + widths.icon,
            Screen::Words => space::M + widths.screen.unwrap_or_default(),
        };
        widths.tabs + asks + screen
    };
    [
        (true, 3, Screen::Words),
        (true, 3, Screen::Icon),
        (false, 3, Screen::Icon),
        (false, 3, Screen::Hidden),
        (false, 2, Screen::Hidden),
        (false, 1, Screen::Hidden),
    ]
    .into_iter()
    .map(|(words, asks, shown)| ViewFit {
        words,
        asks,
        screen: match widths.screen {
            Some(_) => shown,
            None => Screen::Hidden,
        },
    })
    .find(|fit| width(*fit) <= room)
    .unwrap_or(ViewFit {
        words: false,
        asks: 0,
        screen: Screen::Hidden,
    })
}

/// The row where it also has the tools of an answer. That a text goes on
/// matters more than any ask, and Copy only takes what the asks leave.
fn fit_tools(room: f32, widths: Widths, read_on: bool, copy: bool) -> (ViewFit, bool) {
    let tool = space::M + widths.icon;
    let room = if read_on { room - tool } else { room };
    let fit = fit_views(room, widths);
    let with_copy = fit_views(room - tool, widths);
    if copy && with_copy.asks == fit.asks && fit.asks > 0 {
        (with_copy, true)
    } else {
        (fit, false)
    }
}

impl Widths {
    /// Whether a row `room` points wide holds a tool beside the tabs.
    pub(super) fn hold_a_tool(self, room: f32) -> bool {
        self.tabs + space::M + self.icon <= room
    }
}

impl Page<'_> {
    /// The visible words of an ask: its full name, and one word for Summary.
    fn ask_words(self, action: QuickAction) -> &'static str {
        let item = quick_actions::control(action);
        let (en, ru) = if action == QuickAction::Summary {
            item.short
        } else {
            item.label
        };
        self.style.t(en, ru)
    }

    /// Ask about the screen is offered while a screen can be chosen and
    /// automatic screen context is off.
    fn offers_screen_question(self) -> bool {
        let live = self.live;
        screen_context::active(live.status.phase)
            && live.meeting.screen.recipient().is_some()
            && !live.screen_control.automatic()
            && !live.screen_blocks()
    }

    pub(super) fn view_widths(self, window: &mut Window) -> Widths {
        let scale = self.room.scale;
        let rem = 16. * scale;
        let mut tab = |(en, ru): (&'static str, &'static str)| {
            words_width(self.style.t(en, ru).into(), text::heading(), window) + 2. * space::XS
        };
        // The widest words of the Answer tab, so a new answer moves nothing.
        let tabs = tab(NEW_ANSWER) + 0.375 * rem + space::S + TABS + tab(TRANSCRIPT);
        // Padding, the icon, its gap, the border and the word.
        let mut pill = |word: &'static str| {
            2.125 * rem + space::S + 2. + words_width(word.into(), text::body(), window)
        };
        Widths {
            tabs,
            icon: Size::Small.height().0 * rem,
            asks: ASKS.map(|ask| pill(self.ask_words(ask))),
            screen: self
                .offers_screen_question()
                .then(|| pill(self.style.t(ASK_SCREEN.0, ASK_SCREEN.1))),
        }
    }

    pub(super) fn views(self, widths: Widths, read_on: ReadOn, window: &Window) -> Div {
        let room = f32::from(window.viewport_size().width) - 2. * PANEL_INSET;
        // A low window has no row for the tools of the answer.
        let here = read_on == ReadOn::Tabs && self.live.tab() == Tab::Answer;
        let read_on = here.then(|| self.read_on_control()).flatten();
        // The same place leads out of a part that stays as it is.
        let live = self.live;
        let jump = self.room.low()
            && live.tab() == Tab::Transcript
            && live.transcript_selection.is_some()
            && live.can_jump_to_latest()
            && widths.hold_a_tool(room);
        let read_on = read_on.or_else(|| jump.then(|| self.jump(false)));
        let (fit, copy) = fit_tools(
            room,
            widths,
            read_on.is_some(),
            here && self.live.answer_written(),
        );
        let copy = copy.then(|| self.answer_tool(AnswerAction::Copy));
        let ask_screen = self.style.t(ASK_SCREEN.0, ASK_SCREEN.1);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(space::M))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(TABS))
                    .child(self.view_tab(Tab::Answer))
                    .child(self.view_tab(Tab::Transcript)),
            )
            .child(div().flex_1())
            .children(ASKS[..fit.asks].iter().map(|action| {
                let item = quick_actions::control(*action);
                let words = fit.words.then(|| self.ask_words(*action));
                let name = self.style.t(item.label.0, item.label.1);
                self.quick(*action, pill(item.id, item.icon, words), name)
            }))
            .when(fit.screen != Screen::Hidden, |row| {
                let words = (fit.screen == Screen::Words).then_some(ask_screen);
                row.child(self.screen_question(pill("ask-screen", Icon::Screen, words), ask_screen))
            })
            .children(copy)
            .children(read_on)
    }

    fn view_tab(self, tab: Tab) -> Div {
        let theme = self.style.theme;
        let answer = tab == Tab::Answer;
        let selected = self.live.tab() == tab;
        // An answer that comes while the transcript is open waits here
        // instead of taking the view.
        let waits = answer && !selected && self.live.view.unseen_answer.is_some();
        let (en, ru) = match (answer, waits) {
            (true, true) => NEW_ANSWER,
            (true, false) => ANSWER,
            (false, _) => TRANSCRIPT,
        };
        let label = self.style.t(en, ru);
        let (id, tone) = if answer {
            ("answer-tab", Tone::Insight)
        } else {
            ("transcript-tab", Tone::Accent)
        };
        let control = kit::tab(theme, id, label, selected, tone).when(waits, |tab| {
            tab.child(kit::dot(theme, Tone::Insight).size(rems(0.375)))
        });
        let control = self.radio(control, label, Step::ShowTab(tab), selected);
        // The chosen tab is bolder. Its room is kept, so choosing one does
        // not move the other.
        let bold = div()
            .h_0()
            .overflow_hidden()
            .px(px(space::XS))
            .text_size(text::heading())
            .font_weight(FontWeight::SEMIBOLD)
            .whitespace_nowrap()
            .child(label);
        div()
            .flex()
            .flex_col()
            .flex_none()
            .child(control)
            .child(bold)
    }

    /// A step that is one of a few, such as a tab.
    pub(super) fn radio(
        self,
        control: Stateful<Div>,
        name: &'static str,
        step: Step,
        selected: bool,
    ) -> Stateful<Div> {
        let choice = crate::windows_app::accessibility::Choice::Meeting(step.clone());
        self.act(control, move |view, window, cx| {
            view.meeting_step(step.clone(), window, cx);
        })
        .relative()
        .when_some(self.frame, |control, frame| {
            control.child(frame.choice_row_marker(name.into(), choice, kit::Mark::Radio, selected))
        })
    }
}

/// An ask as a pill: its icon, and its words when they fit.
fn pill(id: &'static str, icon: Icon, words: Option<&'static str>) -> kit::Button {
    match words {
        Some(words) => kit::button(id, words).icon(icon),
        None => kit::icon_button(id, icon),
    }
    .role(Role::Insight)
    .size(Size::Small)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// About as wide as the words are at 100%, English and Russian.
    fn widths(russian: bool, scale: f32) -> Widths {
        let [tabs, icon, say, clarify, summary, screen] = if russian {
            [218., 26., 124., 105., 82., 172.]
        } else {
            [186., 26., 121., 86., 104., 158.]
        }
        .map(|width| width * scale);
        Widths {
            tabs,
            icon,
            asks: [say, clarify, summary],
            screen: Some(screen),
        }
    }

    #[test]
    fn asks_lose_their_words_before_any_of_them_goes() {
        for russian in [false, true] {
            let fit = |room, scale| fit_views(room, widths(russian, scale));
            let words = ViewFit {
                words: true,
                asks: 3,
                screen: Screen::Icon,
            };
            assert_eq!(fit(648., 1.), words);
            let icons = ViewFit {
                words: false,
                ..words
            };
            assert_eq!(fit(488., 1.), icons);
            assert_eq!(fit(1000., 1.).screen, Screen::Words);
        }
        // Large text in a small window gives up the screen question first
        // and keeps What to say the longest.
        let large = fit_views(460., widths(false, 2.));
        assert_eq!(large.screen, Screen::Hidden);
        assert!(large.asks >= 1 && !large.words);
        // Without a model that sees pictures there is no screen question.
        let blind = Widths {
            screen: None,
            ..widths(false, 1.)
        };
        assert_eq!(fit_views(1000., blind).screen, Screen::Hidden);
    }

    #[test]
    fn a_low_window_keeps_read_on_and_copy_when_the_asks_allow_it() {
        for russian in [false, true] {
            // The default window at 150% has room for both.
            let (fit, copy) = fit_tools(608., widths(russian, 1.5), true, true);
            assert!(copy && fit.asks == 3, "{russian} {fit:?}");
            // The smallest one shows that the text goes on, and an ask or
            // two. Actions has Copy.
            let small = widths(russian, 1.);
            let (fit, _) = fit_tools(328., small, true, true);
            assert!(fit.asks >= 1, "{russian} {fit:?}");
            // Without an answer nothing changes.
            assert_eq!(
                fit_tools(328., small, false, false),
                (fit_views(328., small), false)
            );
        }
    }

    #[test]
    fn more_room_never_takes_an_ask_away() {
        for russian in [false, true] {
            for scale in [1., 1.5, 2., 2.25] {
                let mut last = fit_views(100., widths(russian, scale));
                for room in (100..1600).step_by(10) {
                    let next = fit_views(room as f32, widths(russian, scale));
                    assert!(next.asks >= last.asks);
                    assert!(next.screen >= last.screen);
                    assert!(next.words || !last.words);
                    last = next;
                }
            }
        }
    }
}
