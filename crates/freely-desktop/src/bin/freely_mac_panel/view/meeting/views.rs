//! The row under the composer: Answer and Transcript, and the quick asks.
use super::measure::{text_width, HEADING, SEMIBOLD};
use super::PanelView;
use crate::appearance::{theme, PANEL_INSET};
use crate::native::meeting_accessibility::{
    ControlState, Frame as AccessibilityFrame, MeetingPanelControl, Target,
};
use crate::view::{meant, text};
use crate::Message;
use freely_desktop::icons::Icon;
use freely_desktop::kit::{self, Role, Size};
use freely_desktop::quick_actions;
use freely_desktop::theme::{space, text as type_scale, Tone};
use freely_mac_host::protocol::{MeetingLanguage, MeetingQuickAction, Route, ShellAction};
use gpui::{div, prelude::*, px, Context, Div, FontWeight, Pixels, Stateful};

const ASKS: [MeetingQuickAction; 3] = [
    MeetingQuickAction::Say,
    MeetingQuickAction::Clarify,
    MeetingQuickAction::Summary,
];
const ASK_SCREEN: (&str, &str) = ("Ask about screen", "Спросить про экран");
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

/// The visible words of an ask: the full name, and one word for Summary.
fn ask_words(action: MeetingQuickAction, language: MeetingLanguage) -> &'static str {
    let item = quick_actions::control(action);
    let (en, ru) = if action == MeetingQuickAction::Summary {
        item.short
    } else {
        item.label
    };
    text(language, en, ru)
}

fn tabs_width(rem: f32, language: MeetingLanguage) -> f32 {
    let tab = |(en, ru): (&'static str, &'static str)| {
        SEMIBOLD * HEADING * text_width(text(language, en, ru), rem) + 2. * space::XS
    };
    // The widest words of the Answer tab, so a new answer moves nothing.
    tab(NEW_ANSWER) + 0.375 * rem + space::S + TABS + tab(TRANSCRIPT)
}

/// A button with an icon alone, and the gap before it.
fn tool_width(rem: f32) -> f32 {
    space::M + Size::Small.height().0 * rem
}

fn fit_views(room: f32, rem: f32, language: MeetingLanguage, screen: bool) -> ViewFit {
    let tabs = tabs_width(rem, language);
    let icon = Size::Small.height().0 * rem;
    // Padding, the icon, its gap, the border and the word.
    let pill = |word: &str| 2.125 * rem + space::S + 2. + text_width(word, rem);
    let width = |fit: ViewFit| {
        let asks: f32 = ASKS[..fit.asks]
            .iter()
            .map(|ask| {
                space::M
                    + if fit.words {
                        pill(ask_words(*ask, language))
                    } else {
                        icon
                    }
            })
            .sum();
        let screen = match fit.screen {
            Screen::Hidden => 0.,
            Screen::Icon => space::M + icon,
            Screen::Words => space::M + pill(text(language, ASK_SCREEN.0, ASK_SCREEN.1)),
        };
        tabs + asks + screen
    };
    let shapes = [
        (true, 3, Screen::Words),
        (true, 3, Screen::Icon),
        (false, 3, Screen::Icon),
        (false, 3, Screen::Hidden),
        (false, 2, Screen::Hidden),
        (false, 1, Screen::Hidden),
    ];
    shapes
        .into_iter()
        .map(|(words, asks, shown)| ViewFit {
            words,
            asks,
            screen: if screen { shown } else { Screen::Hidden },
        })
        .find(|fit| width(*fit) <= room)
        .unwrap_or(ViewFit {
            words: false,
            asks: 0,
            screen: Screen::Hidden,
        })
}

const ANSWER: (&str, &str) = ("Answer", "Ответ");
const NEW_ANSWER: (&str, &str) = ("New answer", "Новый ответ");
const TRANSCRIPT: (&str, &str) = ("Transcript", "Транскрипт");

impl PanelView {
    pub(super) fn views(
        &self,
        language: MeetingLanguage,
        width: Pixels,
        read_on: Option<Stateful<Div>>,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        // The preview fixture has no quick asks.
        let asks = self.preparation.is_some();
        let screen = asks && self.offers_screen_question();
        let rem = 16. * self.text_scale();
        // That a text goes on matters more than any ask.
        let tool = read_on.as_ref().map_or(0., |_| tool_width(rem));
        let fit = fit_views(
            f32::from(width) - 2. * PANEL_INSET - tool,
            rem,
            language,
            screen,
        );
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
                    .child(self.view_tab(Route::Answer, language, frame, cx))
                    .child(self.view_tab(Route::Transcript, language, frame, cx)),
            )
            .child(div().flex_1())
            .when(asks, |row| {
                row.children(
                    ASKS[..fit.asks]
                        .iter()
                        .map(|action| self.quick_ask(*action, fit.words, language, frame, cx)),
                )
            })
            .when(fit.screen != Screen::Hidden, |row| {
                row.child(self.screen_ask(fit.screen == Screen::Words, language, frame, cx))
            })
            .children(read_on)
    }

    /// Whether the row has room for a button beside the tabs.
    pub(super) fn tabs_hold_a_tool(&self, width: Pixels) -> bool {
        let rem = 16. * self.text_scale();
        let language = self.settings_language();
        tabs_width(rem, language) + tool_width(rem) <= f32::from(width) - 2. * PANEL_INSET
    }

    fn view_tab(
        &self,
        route: Route,
        language: MeetingLanguage,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let theme = theme();
        let answer = route == Route::Answer;
        let selected = if answer {
            self.answer_tab_selected()
        } else {
            matches!(self.route, Route::Transcript) && !self.screen_picker.is_open()
        };
        // An answer that comes while the transcript or a sheet is open waits
        // here instead of taking the view.
        let waits = answer && self.meeting_ui.unseen_answer && !selected;
        let (en, ru) = match (answer, waits) {
            (true, true) => NEW_ANSWER,
            (true, false) => ANSWER,
            (false, _) => TRANSCRIPT,
        };
        let label = text(language, en, ru);
        let control = MeetingPanelControl::SelectRoute(route);
        let tab = kit::tab(
            theme,
            if answer {
                "answer-tab"
            } else {
                "transcript-tab"
            },
            label,
            selected,
            if answer { Tone::Insight } else { Tone::Accent },
        )
        .when(waits, |tab| {
            tab.child(kit::dot(theme, Tone::Insight).size(gpui::rems(0.375)))
        })
        .on_click(cx.listener(move |view, _, _, _| {
            let _ = view.send.send(control.message());
        }))
        .when_some(frame, |tab, frame| {
            tab.child(frame.meeting_panel_marker_with_state(
                label.to_owned(),
                control,
                None,
                ControlState::radio(selected),
            ))
        });
        // The chosen tab is bolder. Its room is kept, so choosing one does
        // not move the other.
        let bold = div()
            .h_0()
            .overflow_hidden()
            .px(px(space::XS))
            .text_size(type_scale::heading())
            .font_weight(FontWeight::SEMIBOLD)
            .whitespace_nowrap()
            .child(label);
        div().flex().flex_col().flex_none().child(tab).child(bold)
    }

    /// Ask about the screen is offered while a screen can be chosen and
    /// automatic screen context is off.
    fn offers_screen_question(&self) -> bool {
        self.screen_context_route().is_some()
            && !self.screen_picker.has_automatic()
            && !self.screen_picker.is_disabling_automatic()
    }

    fn quick_ask(
        &self,
        action: MeetingQuickAction,
        words: bool,
        language: MeetingLanguage,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let item = quick_actions::control(action);
        let full = text(language, item.label.0, item.label.1);
        let reason = (!self.can_quick_actions()).then(|| {
            let (en, ru) = self.question_blocker();
            text(language, en, ru)
        });
        ask_pill(
            item.id,
            item.icon,
            words.then(|| ask_words(action, language)),
            full,
            reason,
        )
        .when(reason.is_none(), |pill| {
            pill.on_click(cx.listener(move |view, event: &gpui::ClickEvent, _, _| {
                // Each press is a request, and a double click means one.
                if meant(event) {
                    let _ = view
                        .send
                        .send(Message::Action(ShellAction::QuickAction { action }));
                }
            }))
        })
        .when_some(frame, |pill, frame| {
            // These targets carry their quick action themselves. The runtime
            // rechecks it when VoiceOver presses one.
            pill.child(frame.marker(Target::from(action), full.into(), reason.map(str::to_owned)))
        })
    }

    fn screen_ask(
        &self,
        words: bool,
        language: MeetingLanguage,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let label = text(language, ASK_SCREEN.0, ASK_SCREEN.1);
        let reason = (!self.can_quick_actions() || self.screen_picker.is_open()).then(|| {
            let (en, ru) = self.question_blocker();
            text(language, en, ru)
        });
        let pill = ask_pill(
            "ask-screen",
            Icon::Screen,
            words.then_some(label),
            label,
            reason,
        );
        self.bind_control(
            pill,
            label,
            match reason {
                None => Ok(MeetingPanelControl::AskScreen),
                Some(reason) => Err((Target::AskScreen, reason)),
            },
            frame,
            cx,
        )
    }
}

/// An ask as a pill: its icon, its words when they fit, and a tooltip with
/// its full name and why it has to wait.
fn ask_pill(
    id: &'static str,
    icon: Icon,
    words: Option<&'static str>,
    full: &'static str,
    reason: Option<&'static str>,
) -> Stateful<Div> {
    let theme = theme();
    let button = match words {
        Some(words) => kit::button(id, words).icon(icon),
        None => kit::icon_button(id, icon),
    };
    let tip = match reason {
        Some(reason) => format!("{full}\n{reason}"),
        None => full.to_owned(),
    };
    button
        .role(Role::Insight)
        .size(Size::Small)
        .disabled(reason.is_some())
        .build(theme)
        .tooltip(kit::tooltip(theme, tip))
        .relative()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LANGUAGES: [MeetingLanguage; 2] = [MeetingLanguage::English, MeetingLanguage::Russian];

    fn fit(width: f32, percent: f32, language: MeetingLanguage) -> ViewFit {
        fit_views(width - 2. * PANEL_INSET, 0.16 * percent, language, true)
    }

    #[test]
    fn asks_lose_their_words_before_any_of_them_goes() {
        for language in LANGUAGES {
            // The default window names every ask and shows the screen as an
            // icon. The smallest one keeps all four as icons.
            let words = ViewFit {
                words: true,
                asks: 3,
                screen: Screen::Icon,
            };
            assert_eq!(fit(720., 100., language), words, "{language:?}");
            let icons = ViewFit {
                words: false,
                ..words
            };
            assert_eq!(fit(520., 100., language), icons, "{language:?}");
            assert_eq!(fit(1100., 100., language).screen, Screen::Words);
        }
        // Large text in the smallest window gives up the screen question
        // first and keeps What to say the longest.
        let large = fit(520., 200., MeetingLanguage::English);
        assert_eq!(large.screen, Screen::Hidden);
        assert!(large.asks >= 1 && !large.words);
    }

    #[test]
    fn more_room_never_takes_an_ask_away() {
        for language in LANGUAGES {
            for percent in [100., 125., 150., 175., 200.] {
                let mut last = fit(300., percent, language);
                for width in (320..1500).step_by(20) {
                    let next = fit(width as f32, percent, language);
                    assert!(next.asks >= last.asks, "{language:?} {percent}% {width}");
                    assert!(
                        next.screen >= last.screen,
                        "{language:?} {percent}% {width}"
                    );
                    assert!(next.words || !last.words, "{language:?} {percent}% {width}");
                    last = next;
                }
            }
        }
    }
}
