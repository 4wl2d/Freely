//! The expanded meeting, top to bottom: the question composer, a slot for
//! messages, the Answer and Transcript tabs with the quick asks, what is
//! being read, and a footer in the water. The native editor sits at a fixed
//! offset under the header, so nothing variable is ever above the composer.
mod answer;
mod composer;
mod footer;
mod measure;
pub(in crate::view) mod messages;
pub(in crate::view) mod sheet;
mod transcript;
mod views;

pub(super) use measure::{keycap_width, labelled_width, text_width};
pub(crate) use transcript::HeardQuestion;

use super::reading::{answer_state, AnswerState};
use super::{presentation, screen_context, PanelView};
use crate::appearance::{theme, EDITOR_HEIGHT, HEADER_HEIGHT, PANEL_GAP, PANEL_INSET};
use crate::native::meeting_accessibility::{
    Choice, ControlState, Frame as AccessibilityFrame, MeetingPanelControl, Target,
};
use crate::view::{meant, text};
use freely_desktop::answer_actions::connection_failed;
use freely_desktop::horizon;
use freely_desktop::icons::Icon;
use freely_desktop::kit::{self, Role, Size as ControlSize};
use freely_desktop::macos_question_input::EditorState;
use freely_desktop::page::text_lines;
use freely_desktop::quick_actions;
use freely_desktop::theme::space;
use freely_mac_host::protocol::{
    AnswerControls, AnswerGenerationId, HintShortcutAvailability, MeetingAudioSource,
    MeetingLanguage, Route, SessionSnapshot,
};
use gpui::{
    div, prelude::*, px, AnyElement, App, Bounds, Context, Div, MouseButton, Pixels, Size,
    Stateful, Window,
};
use measure::keycap_glyphs;
use std::cell::Cell;
use std::rc::Rc;

/// How far the turn plates reach past the page on both sides, in points.
/// They stand as far around their words as the rows of every other list.
const OUTSET: f32 = crate::preparation::page::ROW_REACH - answer::TEXT;
/// The least height that still reads as a page: three lines and a bit.
const READING: f32 = 88.;
/// The transcript follows its last lines, so its tabs would leave with the
/// first ones. It keeps them over a shorter page.
const FOLLOWING: f32 = 60.;
/// The height of a line of an answer.
const READING_LINE: f32 = 24.;
/// How much of the last lines stays in sight after reading on.
const OVERLAP: f32 = 48.;

/// What the page knows besides the session: the native editor and the
/// window as they are now, and what was asked in this meeting. Like every
/// question here, that stays in this panel and goes when the meeting ends.
#[derive(Default)]
pub(crate) struct Page {
    pub(crate) editor: EditorState,
    /// The panel is the window that receives keys.
    active: bool,
    pub(super) height: f32,
    /// When recent answers were asked for, in seconds into the meeting.
    times: Vec<(AnswerGenerationId, u64)>,
    /// Questions from the other side that were asked with Answer this.
    heard: Vec<(HeardQuestion, String)>,
    /// Questions on their way, until the host takes or refuses them.
    sent: Vec<composer::Sent>,
    /// The lines of the text on screen.
    pub(super) lines: text_lines::Lines,
    /// The room that messages took last, to notice a new one.
    told: Cell<f32>,
    /// The failed answer whose reason was brought into sight.
    explained: Cell<Option<AnswerGenerationId>>,
    /// The answer that a low page follows, and where it left the page.
    followed: Rc<Cell<Option<Followed>>>,
}

/// An answer on a page that is too low for the tabs and the words. The page
/// stands at its first line until the person scrolls.
#[derive(Clone, Copy)]
struct Followed {
    answer: AnswerGenerationId,
    /// Where the page was brought to. The person has not scrolled while it
    /// is still there.
    left_at: Option<Pixels>,
}

impl Page {
    const REMEMBERED: usize = 6;

    pub(super) fn window(&mut self, size: Size<Pixels>, active: bool) {
        self.height = size.height.into();
        self.active = active;
    }

    /// Notes when an answer appeared. `before` is what the panel already
    /// showed; an answer that a new panel finds has no known time.
    fn note_answers(&mut self, before: Option<AnswerControls>, session: &SessionSnapshot) {
        let Some(before) = before else {
            return;
        };
        let now = session.answer_controls;
        for id in [now.stop, now.displayed].into_iter().flatten() {
            if ![before.stop, before.displayed].contains(&Some(id)) && self.time(id).is_none() {
                self.times.push((id, session.elapsed_seconds));
                if self.times.len() > Self::REMEMBERED {
                    self.times.remove(0);
                }
            }
        }
    }

    /// Whether `generation` has just failed. Its reason is shown once, and
    /// then the reader scrolls as before.
    fn fails_now(&self, generation: Option<AnswerGenerationId>) -> bool {
        generation.is_some() && self.explained.replace(generation) != generation
    }

    /// Follows an answer from the moment it is on screen.
    fn follow(&self, answer: Option<AnswerGenerationId>) {
        let Some(answer) = answer else {
            return self.followed.set(None);
        };
        if self.followed.get().is_none_or(|on| on.answer != answer) {
            self.followed.set(Some(Followed {
                answer,
                left_at: None,
            }));
        }
    }

    /// Brings the answer into sight once more, for what became of it.
    fn follow_again(&self) {
        let again = self.followed.get().map(|on| Followed {
            left_at: None,
            ..on
        });
        self.followed.set(again);
    }

    fn time(&self, generation: AnswerGenerationId) -> Option<u64> {
        self.times
            .iter()
            .find(|(id, _)| *id == generation)
            .map(|(_, at)| *at)
    }

    fn remember_heard(&mut self, asked: HeardQuestion, question: String) {
        self.heard.push((asked, question));
        if self.heard.len() > Self::REMEMBERED {
            self.heard.remove(0);
        }
    }
}

/// A page of System Settings that fixes what the meeting page reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MeetingFix {
    /// The network, after this answer lost its connection.
    Connection(AnswerGenerationId),
    /// The input device and its level.
    Microphone,
    /// Permission to record system audio.
    CallAudio,
}

impl MeetingFix {
    pub(crate) fn url(self) -> &'static str {
        match self {
            Self::Connection(_) => "x-apple.systempreferences:com.apple.Network-Settings.extension",
            Self::Microphone => "x-apple.systempreferences:com.apple.Sound-Settings.extension",
            Self::CallAudio => {
                crate::view::MeetingUiAction::privacy_url(MeetingAudioSource::SystemAudio)
            }
        }
    }
}

/// The points left for reading between the view row and the voices above the
/// waterline. `messages` is their height at 100% text size.
fn reading_room(height: f32, scale: f32, composer: bool, messages: f32) -> f32 {
    let gap = PANEL_GAP;
    let row = |points: f32| points + gap;
    let header = PANEL_INSET + row(HEADER_HEIGHT * scale);
    // A meeting that only transcribes has neither a composer nor tabs.
    let top = if composer {
        row(EDITOR_HEIGHT as f32) + row(30. * scale)
    } else {
        0.
    };
    height
        - header
        - top
        - messages * scale
        - horizon::clearance(scale)
        - horizon::footer_height(scale)
}

/// Where Read on stands: at the end of the text it scrolls, if there is a
/// place for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadOn {
    /// Beside the last line of the answer.
    Beside,
    /// At the end of the newest words of the call, right under the answer.
    LiveLine,
    /// With the answer's tools over it.
    Tools,
    /// In the row of the tabs, on a page that scrolls together with them.
    Tabs,
    /// At the foot of such a page once the tabs are out of sight.
    Foot,
}

impl ReadOn {
    /// `width` is that of the window at 100% text. `together` says that the
    /// tabs scroll with the page, and `tabs` that their row is in sight and
    /// has room for one more button.
    fn place(width: f32, together: bool, tabs: bool, live_line: bool) -> Self {
        /// Leaves room for a button beside the longest line of an answer.
        const BESIDE: f32 = 700.;
        match (together, tabs) {
            (true, true) => Self::Tabs,
            (true, false) => Self::Foot,
            _ if width >= BESIDE => Self::Beside,
            _ if live_line => Self::LiveLine,
            _ => Self::Tools,
        }
    }
}

/// What fills the page under the view row.
struct Reading {
    /// Stays in place over the scrolling text.
    head: Option<Div>,
    body: AnyElement,
    /// The body stands in the middle of the page and does not scroll.
    still: bool,
    /// Follows the text, and stays in sight under a long one.
    foot: Option<Div>,
}

impl PanelView {
    /// `crowded` says that large text, a small window or an error takes room
    /// from the page.
    pub(super) fn render_meeting(
        &self,
        panel: Div,
        crowded: bool,
        width: Pixels,
        notices: Option<Div>,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let language = self.settings_language();
        let scale = self.text_scale();
        let composer = !self.session.transcription_only;
        // Everything between the composer and the voices, for messages that
        // are taller.
        let most = reading_room(self.page.height, scale, composer, 0.)
            + if composer {
                30. * scale + PANEL_GAP
            } else {
                0.
            };
        let asked = self
            .stop_cloud_question(language)
            .filter(|asked| asked.height(width.into(), scale) * scale > most);
        let asks_here = asked.is_none();
        let messages = self.messages(notices, asks_here, language, width, accessibility, cx);
        let crowded = crowded || !messages.is_empty();
        let room = reading_room(self.page.height, scale, composer, messages.height);
        // Without room for a few lines, the tabs and the page scroll
        // together, and the messages with them.
        let least = match self.route {
            Route::Answer => READING,
            Route::Transcript => FOLLOWING,
        };
        let together = crowded && room < least * scale;
        let news = messages.height > self.page.told.replace(messages.height);
        let live_line = room > 180. * scale;

        let messages = (!messages.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .flex_none()
                .gap(px(space::M))
                .children(messages.items)
        });
        // Ask about screen and Presentation take the place of the views and
        // of the controls in the water.
        let low = room < READING * scale;
        // What stays in sight under the page's title while it rests.
        let shown = room + if low { space::S } else { -space::M };
        if let Some(asked) = asked {
            // What the person was about to stop comes before everything else.
            let page = self.stop_cloud_page(asked, width, accessibility, cx);
            return panel
                .when(composer, |panel| {
                    panel.child(self.composer(language, accessibility, cx))
                })
                .child(page.render(None, low, scale));
        }
        let sheet = screen_context::render(self, language, shown, accessibility, cx)
            .or_else(|| presentation::render(self, language, accessibility, cx));
        if let Some(sheet) = sheet {
            return panel
                .when(composer, |panel| {
                    panel.child(self.composer(language, accessibility, cx))
                })
                .child(sheet.render(messages, low, scale));
        }
        let live_line = (!together && live_line)
            .then(|| self.live_line(language, width, false, accessibility, cx))
            .flatten();
        let read_on = ReadOn::place(
            f32::from(width) / scale,
            together,
            composer && self.scroll.offset().y >= px(-1.) && self.tabs_hold_a_tool(width),
            live_line.is_some(),
        );
        let read_on_here = |place| {
            (place == read_on)
                .then(|| self.read_on_control(language, accessibility, cx))
                .flatten()
        };
        let views = composer.then(|| {
            let read_on = read_on_here(ReadOn::Tabs);
            self.views(language, width, read_on, accessibility, cx)
        });
        let follows = matches!(self.route, Route::Transcript);
        // The transcript follows its last words, which would take a message
        // out of sight. A question that was just asked has to be seen too.
        let (told, above) = if follows || self.meeting_ui.confirm_stop_cloud {
            (messages, None)
        } else {
            (None, messages)
        };
        let scroll = &self.scroll;
        // Someone who has read on in an answer sees a new message as well.
        if together && news && above.is_some() {
            scroll.set_offset(gpui::point(px(0.), px(0.)));
        }
        self.page.lines.clear();
        // A reader at the last words stays there when a message, a control or
        // a smaller window takes room from the page.
        if follows && self.selection.is_none() && self.at_latest() {
            scroll.scroll_to_bottom();
        }
        let answer = self.session.answer_controls;
        self.page.follow(
            answer
                .displayed
                .or(answer.stop)
                .filter(|_| together && matches!(self.route, Route::Answer)),
        );
        let reading = self.reading(language, width, read_on, room, accessibility, cx);
        let column = |gap: f32| div().flex().flex_col().gap(px(gap));
        // The scroll area is wider than the page, so its content names its
        // own width. Measured at another one first, text would keep the
        // height of its old lines or lose its ellipsis.
        let own_width = width - px(2. * PANEL_INSET);
        let page = div()
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| view.finish_selection(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| view.finish_selection(cx)),
            )
            .relative()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(PANEL_GAP))
            // The voices of the call rise into this strip.
            .mb(px(horizon::clearance(scale) - PANEL_GAP));
        let page = if together {
            page.children(told.map(|told| {
                let messages = div()
                    .id("meeting-messages")
                    .flex_none()
                    .max_h(px(most.max(0.)))
                    .child(told);
                freely_desktop::page::area("meeting-messages", messages)
            }))
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(
                        scroll_area("meeting-controls-and-content", scroll)
                            .flex_1()
                            .child(text_lines::whole_lines(
                                column(PANEL_GAP)
                                    .w(own_width)
                                    .on_children_prepainted({
                                        let lines = self.page.lines.clone();
                                        move |mut above, _, _| {
                                            above.pop();
                                            lines.boxes(above);
                                        }
                                    })
                                    .children(above)
                                    .children(views)
                                    .child(
                                        column(space::M)
                                            .on_children_prepainted(self.keep_followed(scale))
                                            .children(reading.head)
                                            .child(
                                                // Read on stands beside it
                                                // once the tabs are gone.
                                                div()
                                                    .flex()
                                                    .flex_col()
                                                    .when(!follows && !reading.still, |body| {
                                                        body.pr(ControlSize::Small.height())
                                                    })
                                                    .child(reading.body),
                                            )
                                            .children(reading.foot),
                                    )
                                    .into_any_element(),
                                self.page.lines.clone(),
                                scroll.clone(),
                            )),
                    )
                    .children(
                        read_on_here(ReadOn::Foot)
                            .map(|control| control.absolute().right_0().bottom_0()),
                    ),
            )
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
                    .child(
                        scroll_area("session-content", scroll).child(text_lines::whole_lines(
                            div().w(own_width).child(reading.body).into_any_element(),
                            self.page.lines.clone(),
                            scroll.clone(),
                        )),
                    )
                    .children(
                        read_on_here(ReadOn::Beside)
                            .map(|control| control.absolute().right(px(OUTSET)).bottom_0()),
                    )
                    .into_any_element()
            };
            let live_line = match read_on_here(ReadOn::LiveLine) {
                Some(control) => self
                    .live_line(language, width, true, accessibility, cx)
                    .map(|line| {
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(space::S))
                            .child(line.flex_1().min_w_0())
                            .child(control.flex_none().mr(px(OUTSET)))
                    }),
                None => live_line.map(|line| div().flex().flex_col().flex_none().child(line)),
            };
            page.children(told).children(above).children(views).child(
                column(space::M)
                    .flex_1()
                    .min_h_0()
                    .children(reading.head)
                    .child(area)
                    .children(reading.foot)
                    // Short text stays at the top and the newest words of
                    // the call at the foot of the page.
                    .when(!reading.still, |column| column.child(div().flex_1()))
                    .children(live_line),
            )
        };
        panel
            .when(composer, |panel| {
                panel.child(self.composer(language, accessibility, cx))
            })
            .child(page.children(self.reading_tools(language, accessibility, cx)))
            .child(self.footer(language, width, accessibility, cx))
    }

    /// Keeps the first line of a new answer in sight on a page that scrolls
    /// together with its tabs. A line of its own shows who asked where the
    /// page has the room.
    fn keep_followed(
        &self,
        scale: f32,
    ) -> impl Fn(Vec<Bounds<Pixels>>, &mut Window, &mut App) + 'static {
        let (lines, scroll) = (self.page.lines.clone(), self.scroll.clone());
        let followed = self.page.followed.clone();
        move |parts, window, _| {
            let Some(on) = followed.get() else {
                return;
            };
            let now = scroll.offset().y;
            let moved = on.left_at.is_some_and(|left| (left - now).abs() >= px(1.));
            let (Some(head), Some(body)) = (parts.first(), parts.get(1)) else {
                return;
            };
            if moved {
                return;
            }
            let room = scroll.bounds().size.height - (body.top() - head.top());
            let top = if room >= px(2. * READING_LINE * scale) {
                head.top()
            } else {
                body.top()
            };
            let next = lines.bring(&scroll, top);
            followed.set(Some(Followed {
                left_at: Some(next),
                ..on
            }));
            if next != now {
                window.on_next_frame(|window, _| window.refresh());
            }
        }
    }

    fn reading(
        &self,
        language: MeetingLanguage,
        width: Pixels,
        read_on: ReadOn,
        room: f32,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Reading {
        if matches!(self.route, Route::Transcript) {
            return self.transcript(language, room, frame, cx);
        }
        self.answer(language, width, read_on, room, frame, cx)
    }

    /// Scrolls an answer, or the reason why there is none, that goes on
    /// under the page.
    fn read_on_control(
        &self,
        language: MeetingLanguage,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        if !self.page.lines.go_on() || !self.answer_tab_selected() {
            return None;
        }
        let label = text(language, "Read on", "Читать дальше");
        Some(
            self.bind_control(
                kit::icon_button("answer-read-on", Icon::ChevronDown)
                    .role(Role::Secondary)
                    .size(ControlSize::Small)
                    .build(theme())
                    .rounded_full()
                    .tooltip(kit::tooltip(theme(), label)),
                label,
                Ok(MeetingPanelControl::ReadOn),
                frame,
                cx,
            ),
        )
    }

    pub(crate) fn read_on(&self) {
        self.page
            .lines
            .turn(&self.scroll, OVERLAP * self.text_scale());
    }

    /// Nothing to read yet, so the page says in its middle what happens.
    fn page_is_quiet(&self) -> bool {
        !self.screen_picker.is_open()
            && !self.presentation_picker.is_open()
            && match self.route {
                Route::Transcript => self.session.transcript.is_empty(),
                Route::Answer => {
                    self.session.answer.trim().is_empty()
                        && self.session.answer_controls.stop.is_none()
                        && answer_state(&self.session, self.settings_language()).is_none()
                        && self.session.transcript.is_empty()
                }
            }
    }

    /// The answer that lost its connection, if one is on screen.
    fn lost_connection(&self) -> Option<AnswerGenerationId> {
        match answer_state(&self.session, MeetingLanguage::English) {
            Some(AnswerState::Failed(error)) if connection_failed(&error) => {
                self.session.answer_controls.displayed
            }
            _ => None,
        }
    }

    /// Whether the page still reports what `fix` is for.
    pub(crate) fn offers_fix(&self, fix: MeetingFix) -> bool {
        match fix {
            MeetingFix::Connection(generation) => {
                self.can_control_answer() && self.lost_connection() == Some(generation)
            }
            MeetingFix::Microphone => self.silent_microphone(),
            MeetingFix::CallAudio => self.offers_privacy_settings(MeetingAudioSource::SystemAudio),
        }
    }

    /// Follows the session in what only this page keeps. `before` is the
    /// answer state the panel showed until now, if a meeting was running.
    pub(crate) fn note_page(&mut self, before: Option<AnswerControls>) {
        if self.session_running {
            self.page.note_answers(before, &self.session);
        } else {
            self.page.times.clear();
            self.page.heard.clear();
            self.page.sent.clear();
        }
    }

    pub(super) fn hint_keys(&self) -> Option<String> {
        let chord = self
            .hint_shortcut
            .state
            .filter(|state| state.availability == HintShortcutAvailability::Available)
            .and_then(|state| state.chord)?;
        Some(keycap_glyphs(&chord.label()))
    }

    /// The Hint name VoiceOver reads, with the spoken form of its shortcut.
    pub(super) fn hint_accessible_label(&self, language: MeetingLanguage) -> String {
        let (en, ru) = quick_actions::HINT.label;
        let title = text(language, en, ru);
        self.hint_shortcut
            .state
            .filter(|state| state.availability == HintShortcutAvailability::Available)
            .and_then(|state| state.chord)
            .map_or_else(
                || title.to_owned(),
                |chord| format!("{title} · {}", chord.label()),
            )
    }

    fn ask_blocker(&self) -> (&'static str, &'static str) {
        if self.session.is_paused() {
            (
                "Resume the meeting to ask",
                "Продолжите встречу, чтобы спросить",
            )
        } else {
            self.question_blocker()
        }
    }

    pub(super) fn question_blocker(&self) -> (&'static str, &'static str) {
        if self.session.is_paused() {
            ("Resume the meeting first", "Сначала продолжите встречу")
        } else if self.screen_picker.is_open() {
            (
                "Finish with the picture of the screen first",
                "Сначала закончите с кадром экрана",
            )
        } else if let Some(state) = self
            .screen_picker
            .automatic_state()
            .filter(|_| self.screen_picker.blocks_questions())
        {
            match state {
                screen_context::AutomaticState::Failed => (
                    "Turn screen context off first",
                    "Сначала отключите контекст экрана",
                ),
                _ => (
                    "Wait until screen context is off",
                    "Дождитесь отключения контекста экрана",
                ),
            }
        } else {
            (
                "Available while the meeting is listening",
                "Доступно, пока идёт встреча",
            )
        }
    }

    /// Hint in the place where Stop was. A press meant for Stop comes too late
    /// when the answer has just ended, and must not ask for a new one.
    pub(super) fn bind_hint(
        &self,
        button: Stateful<Div>,
        label: String,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        button
            .relative()
            .on_click(cx.listener(|view, event: &gpui::ClickEvent, _, _| {
                // The button changes what it does as soon as it is pressed,
                // so a double click counts once.
                if meant(event) && !view.meeting_ui.stop_just_left() {
                    let _ = view.send.send(MeetingPanelControl::Hint.message());
                }
            }))
            .when_some(frame, |button, frame| {
                button.child(frame.meeting_panel_marker_with_state(
                    label,
                    MeetingPanelControl::Hint,
                    None,
                    ControlState::button(),
                ))
            })
    }

    /// Attach the click handler and accessibility node of a meeting control.
    /// A disabled control keeps its node, without an action, and gives the
    /// reason as its value.
    pub(super) fn bind_control(
        &self,
        element: Stateful<Div>,
        label: &'static str,
        action: Result<MeetingPanelControl, (Target, &'static str)>,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let element = element.relative();
        match action {
            Ok(control) => element
                .on_click(cx.listener(move |view, _, _, _| {
                    let _ = view.send.send(control.message());
                }))
                .when_some(frame, |element, frame| {
                    element.child(frame.meeting_panel_marker(label, control, None))
                }),
            Err((target, reason)) => element.when_some(frame, |element, frame| {
                element.child(frame.marker(target, label.into(), Some(reason.into())))
            }),
        }
    }

    /// A button for a panel-only command. Its accessibility node keeps the
    /// exact action it was painted with.
    pub(super) fn bind_choice(
        &self,
        element: Stateful<Div>,
        id: &'static str,
        label: &str,
        choice: impl Into<Choice>,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let choice = choice.into();
        element
            .relative()
            .when_some(frame, |element, frame| {
                element.child(frame.choice_marker(id.into(), label.into(), choice.clone()))
            })
            .on_click(cx.listener(move |view, _, _, _| {
                let _ = view.send.send(choice.clone().message());
            }))
    }
}

/// A scroll area as wide as the panel, so the light around a button is not
/// cut. Its content keeps the page's own edges.
fn scroll_area(id: &'static str, scroll: &gpui::ScrollHandle) -> Stateful<Div> {
    div()
        .id(id)
        .mx(px(-PANEL_INSET))
        .px(px(PANEL_INSET))
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(scroll)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reading_keeps_its_room_and_messages_take_theirs() {
        // The default window leaves about 260 points for an answer, and the
        // smallest one a few lines.
        let room = |height, scale, messages| reading_room(height, scale, true, messages);
        assert!((250.0..280.0).contains(&room(520.0, 1.0, 0.0)));
        assert!(room(360.0, 1.0, 0.0) > READING);
        // One message still leaves a page beside it, two do not.
        assert!(room(520.0, 1.0, 104.0) > READING);
        assert!(room(520.0, 1.0, 208.0) < READING);
        assert!(room(360.0, 2.0, 0.0) < 2.0 * READING);
        // Without a composer the transcript gets its place.
        assert!(reading_room(520.0, 1.0, false, 0.0) > room(520.0, 1.0, 0.0) + 100.0);
    }

    #[test]
    fn read_on_stands_at_the_end_of_the_text_where_it_can() {
        assert_eq!(ReadOn::place(1000., false, true, true), ReadOn::Beside);
        // The panel a meeting opens in has no room beside the text at 125%.
        assert_eq!(ReadOn::place(576., false, true, true), ReadOn::LiveLine);
        assert_eq!(ReadOn::place(576., false, true, false), ReadOn::Tools);
        // The answer's tools scroll away with a low page, so there it stands
        // in the row of the tabs first and then at the page's foot.
        assert_eq!(ReadOn::place(1000., true, true, false), ReadOn::Tabs);
        assert_eq!(ReadOn::place(1000., true, false, false), ReadOn::Foot);
    }

    #[test]
    fn a_failure_is_brought_into_sight_once() {
        let page = Page::default();
        assert!(!page.fails_now(None));
        assert!(page.fails_now(Some([1; 16])));
        assert!(!page.fails_now(Some([1; 16])));
        // The new try failed as well.
        assert!(page.fails_now(Some([2; 16])));
    }

    #[test]
    fn only_answers_that_appear_while_watching_get_a_time() {
        let mut page = Page::default();
        let snapshot = |displayed, elapsed_seconds| SessionSnapshot {
            answer_controls: AnswerControls {
                displayed: Some([displayed; 16]),
                ..Default::default()
            },
            elapsed_seconds,
            ..Default::default()
        };
        // A panel that opens on an answer cannot know when it was asked.
        page.note_answers(None, &snapshot(1, 40));
        assert_eq!(page.time([1; 16]), None);
        let mut before = snapshot(1, 40).answer_controls;
        for id in 2..=9 {
            let session = snapshot(id, u64::from(id));
            page.note_answers(Some(before), &session);
            page.note_answers(Some(before), &snapshot(id, 99));
            assert_eq!(page.time([id; 16]), Some(u64::from(id)));
            before = session.answer_controls;
        }
        assert_eq!(page.times.len(), Page::REMEMBERED);
        assert_eq!(page.time([2; 16]), None);
    }
}
