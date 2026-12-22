//! The answer, straight on the sky: who asked what, the words, and under
//! them what a person can do next.
use super::meeting::composer::{Deed, STOP};
use super::meeting::reading::{answer_state, failure_title, AnswerState, Asked, Behind};
use super::meeting::state::Side;
use super::meeting::transcript::tabular;
use super::meeting::{text_rows, Page, Reading, TEXT};
use super::style::transcription_status;
use crate::windows_app::accessibility::{readable_answer_text, Target};
use crate::windows_app::meeting_layout::{AnswerRequest, CallAudio, Copied, Fix, Step, Tab};
use crate::windows_app::LiveMeeting;
use freely_app::AnswerRetry;
use freely_core::{
    AnswerLifecycle, AnswerState as Answer, AudioSource, GenerationId, SessionPhase,
};
use freely_desktop::answer_actions::{self, AnswerAction};
use freely_desktop::answer_text::{pieces, strong_looks, Part};
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, Role, Size};
use freely_desktop::page::text_lines::cut;
use freely_desktop::page::{self, PANEL_INSET};
use freely_desktop::prose::prose;
use freely_desktop::scene_trace::{self, TextScene};
use freely_desktop::theme::{radius, space, text, Tone};
use gpui::{
    div, prelude::*, px, rems, rgb, AnyElement, Bounds, Div, FontWeight, Pixels, Stateful, Window,
};
use std::ops::Range;

/// What an edge may cut off a line of text.
const RIM: f32 = 3.;
/// The longest line of an answer: about 68 characters of the reading size.
const MEASURE: f32 = 38.75;
/// The lead's line height, in its own size.
const LEAD_LINE: f32 = 1.4;
/// The height of an empty page with its icon, title and one line.
const QUIET: f32 = 88.;
/// The longest line on it.
const QUIET_LINE: f32 = 480.;
/// The height of a line of it.
const QUIET_ROW: f32 = 21.;
/// The longest question in a line about another answer, in characters.
const QUOTE: usize = 48;

const MORE_DETAIL: (&str, &str) = ("More detail", "Подробнее");
const PINNED: (&str, &str) = ("Pinned", "Закреплён");
const SHOW_NEW: (&str, &str) = ("Show the new answer", "Показать новый ответ");
const UPDATE: (&str, &str) = ("Request updated answer", "Запросить новый ответ");
const ASK_AGAIN: (&str, &str) = ("Ask again", "Спросить ещё раз");
const TRY_AGAIN: (&str, &str) = ("Try again", "Повторить");

/// What the row under a finished answer offers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Next {
    detail: bool,
    follow_up: bool,
}

fn next(state: Option<&AnswerState>, can_detail: bool, can_ask: bool) -> Next {
    let settled = matches!(
        state,
        None | Some(AnswerState::Note(..) | AnswerState::Pinned(..))
    );
    Next {
        detail: settled && can_detail,
        follow_up: settled && can_ask,
    }
}

/// Whether what stands under the answer fits under a line or two of the words
/// and the `question` over them, in points at 100% text size.
fn foot_stays(foot: f32, question: bool, room: f32) -> bool {
    const QUESTION: f32 = 26. + space::M;
    room >= foot + 32. + if question { QUESTION } else { 0. }
}

/// Where Read on stands: at the end of the text it scrolls, if there is a
/// place for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReadOn {
    /// Beside the last line of the answer.
    Beside,
    /// At the end of the newest words of the call, right under the answer.
    LiveLine,
    /// With the answer's tools over it.
    Tools,
    /// In the row of the tabs, where a low window has the tools.
    Tabs,
    /// Nowhere. A thumb at the edge says that the text goes on.
    Thumb,
}

impl ReadOn {
    /// `width` is that of the window at 100% text. `tabs` says whether their
    /// row has room for one more button.
    pub(super) fn place(width: f32, live_line: bool, tools: bool, tabs: bool) -> Self {
        /// Leaves room for a button beside the longest line of an answer.
        const BESIDE: f32 = 700.;
        if width >= BESIDE && tools {
            Self::Beside
        } else if live_line {
            Self::LiveLine
        } else if tools {
            Self::Tools
        } else if tabs {
            Self::Tabs
        } else {
            Self::Thumb
        }
    }
}

/// The heights of what may stay under an answer, in points on screen.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Feet {
    /// What became of the answer, and the way on.
    pub(super) state: f32,
    /// What others see in Freely Presentation.
    pub(super) shared: f32,
}

/// Buttons with the air at their rims. The edge of the page may cut a line of
/// text by a little of its own margin, and a button has none.
fn rimmed(mut buttons: Vec<Bounds<Pixels>>) -> Vec<Bounds<Pixels>> {
    for button in &mut buttons {
        button.origin.y -= px(RIM);
        button.size.height += px(2. * RIM);
    }
    buttons
}

fn row() -> Div {
    div().flex().flex_wrap().items_center().gap(px(space::M))
}

fn column() -> Div {
    div()
        .flex()
        .flex_col()
        .flex_none()
        .px(px(TEXT))
        .gap(px(space::M))
}

impl LiveMeeting {
    fn displayed_answer(&self) -> Option<&Answer> {
        self.answer.presentation.displayed()
    }

    /// Whether the answer on screen has words.
    pub(super) fn answer_written(&self) -> bool {
        self.displayed_answer()
            .is_some_and(|answer| !answer.text.trim().is_empty())
    }

    /// Why a tool of the answer cannot run now.
    fn tool_reason(&self, action: AnswerAction) -> (&'static str, &'static str) {
        let detail = action == AnswerAction::Detailed;
        if detail && self.answer.presentation.is_pinned() {
            ("Unpin the answer first", "Сначала открепите ответ")
        } else if self.waits_for_resume() {
            ("Resume the meeting first", "Сначала продолжите встречу")
        } else if detail && self.answer.controls.stop.is_some() {
            (
                "Wait until the answer is finished",
                "Дождитесь конца ответа",
            )
        } else if detail && self.can_request_answer() {
            answer_actions::DETAIL_REASON
        } else {
            ("Not available right now", "Сейчас недоступно")
        }
    }

    /// Nothing to read yet, so the page says in its middle what happens.
    pub(super) fn page_is_quiet(&self) -> bool {
        self.nothing_heard()
            && self.transcript_selection.is_none()
            && !self.setup_sheet_open()
            && (self.tab() == Tab::Transcript
                || (!self.answer_written() && answer_state(self, false).is_none()))
    }

    /// What to ask to get an answer like `generation` again: one that was
    /// stopped or no longer holds, or a newer one that failed behind a pinned
    /// answer. A failed answer on screen has Retry of its own.
    pub(in crate::windows_app) fn same_request(
        &self,
        generation: GenerationId,
    ) -> Option<AnswerRequest> {
        if !self.can_request_answer() || self.answer.controls.stop.is_some() {
            return None;
        }
        let presentation = &self.answer.presentation;
        let (answer, only_known) = if presentation.is_pinned() {
            let newer = presentation
                .latest_replacement()
                .filter(|_| presentation.new_answer_available())
                .filter(|newer| newer.lifecycle == AnswerLifecycle::Failed)?;
            (newer, true)
        } else {
            let shown = presentation
                .displayed()
                .filter(|shown| !shown.text.trim().is_empty())?;
            let ended = matches!(
                answer_state(self, false),
                Some(AnswerState::Stale(_) | AnswerState::Stopped(_))
            );
            (ended.then_some(shown)?, false)
        };
        if answer.id() != generation {
            return None;
        }
        match self.view.request_for(generation) {
            Some(request @ (AnswerRequest::Quick(_) | AnswerRequest::Question(_))) => {
                Some(request.clone())
            }
            Some(_) => None,
            // Asked outside this window: the meeting heard the question.
            None => (!only_known && !answer.question.text.trim().is_empty())
                .then(|| AnswerRequest::Question(answer.question.text.clone())),
        }
    }
}

impl Page<'_> {
    fn state_of_answer(self) -> Option<AnswerState> {
        answer_state(self.live, self.style.russian())
    }

    /// A failed answer on screen can be tried again, and that is the one
    /// filled action of the page.
    pub(super) fn offers_another_try(self) -> bool {
        self.live.tab() == Tab::Answer
            && self.live.answer_controls().retry.is_some()
            && matches!(self.state_of_answer(), Some(AnswerState::Failed(_)))
    }

    /// The names of the request behind an answer.
    fn asked(self, answer: Option<&Answer>) -> Asked {
        let live = self.live;
        let russian = self.style.russian();
        let request = match answer {
            Some(answer) => live.view.request_for(answer.id()),
            None => live.view.pending(),
        };
        match (request, answer) {
            (Some(request), _) => {
                let heard = matches!(request, AnswerRequest::Question(question)
                    if live.view.heard_words(question));
                Asked::new(request, heard, russian)
            }
            (None, Some(answer)) => Asked::heard(&answer.question, russian),
            (None, None) => Asked::suggested(russian),
        }
    }

    /// What stays under a written answer, for measuring how high it is.
    pub(super) fn answer_feet(self) -> [Option<AnyElement>; 2] {
        let state = self.state_of_answer();
        let foot = if self.live.answer_written() {
            self.answer_foot(state.as_ref(), None)
        } else {
            match &state {
                Some(AnswerState::Failed(words)) => Some(self.failure(words, None)),
                _ => None,
            }
        };
        let placed = |part: Div| column().child(part).into_any_element();
        [foot.map(placed), self.shared().map(placed)]
    }

    /// `room` is the height of the page under the view row.
    pub(super) fn answer(
        self,
        room: f32,
        feet: Feet,
        read_on: ReadOn,
        window: &mut Window,
    ) -> Reading {
        let live = self.live;
        let scale = self.room.scale;
        let state = self.state_of_answer();
        let written = live.answer_written();
        let shared = self.shared();
        let gap = |high: f32| if high > 0. { high + space::M } else { 0. };
        if !written && state.is_none() {
            let shared = shared.map(|shared| div().px(px(TEXT)).child(shared));
            // What others see comes before an invitation to ask, where the
            // page has no room for both.
            let alone = shared.is_some()
                && live.call_audio().is_none()
                && room < QUIET * scale + gap(feet.shared);
            let (body, foot) = match shared {
                Some(shared) if alone => (shared, None),
                shared => (
                    self.nothing_yet(room - gap(feet.shared), window),
                    shared.map(IntoElement::into_any_element),
                ),
            };
            return Reading {
                head: None,
                body: body.into_any_element(),
                still: true,
                foot,
            };
        }
        // The line of a presentation takes its room first, unless that would
        // leave less than a line of the answer.
        let left = (room - gap(feet.shared)) / scale;
        // A low window keeps its few lines for the words, or for why there
        // are none. The row of the tabs has Copy and Read on then.
        let head = !self.room.low();
        let shared_stays = foot_stays(0., head, left);
        let stays = foot_stays(feet.state / scale, head, left);
        let low = (!stays).then_some(room / scale);
        let body = if written {
            self.answer_words(window)
        } else {
            // The first words will appear exactly here.
            match &state {
                Some(AnswerState::Working(words)) => self.whole(
                    self.answer_note(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(space::M))
                            .text_size(text::reading())
                            .line_height(text::reading_line())
                            .text_color(rgb(self.style.theme.palette.muted))
                            .child(kit::spinner(self.style.theme, "answer-working"))
                            .child(div().min_w_0().child(words.clone())),
                        words,
                    ),
                ),
                Some(AnswerState::Failed(words)) => self.failure(words, low),
                Some(state) => self.whole(self.answer_note(self.status_line(state), state.label())),
                None => div(),
            }
        };
        let (foot, next) = if written {
            (
                self.answer_foot(state.as_ref(), low),
                self.answer_next(state.as_ref()),
            )
        } else {
            (None, None)
        };
        // A low page has no place for both. What happened comes first then,
        // and the words scroll under it. Someone who has read on would miss
        // why the answer ended and the way to try again.
        if !stays
            && matches!(state, Some(AnswerState::Failed(_)))
            && live
                .view
                .fails_now(live.displayed_answer().map(|answer| answer.id()))
        {
            live.view.answer_scroll.set_offset(gpui::Point::default());
            live.view.follow.again();
        }
        // What went wrong notes its own lines.
        let failed = matches!(state, Some(AnswerState::Failed(_)));
        let pinned = matches!(state, Some(AnswerState::Pinned(..)));
        let (first, under, foot) = match foot {
            foot if stays => (None, None, foot),
            // A pinned answer was kept to be read.
            Some(foot) if pinned => (None, Some(self.whole(foot).pt(px(space::S))), None),
            Some(foot) if !failed => (Some(self.whole(foot)), None, None),
            foot => (foot, None, None),
        };
        let (last, shared) = if shared_stays {
            (None, shared)
        } else {
            (shared, None)
        };
        let foot = (foot.is_some() || shared.is_some())
            .then(|| column().children(foot).children(shared).into_any_element());
        Reading {
            head: head.then(|| {
                self.question_line(state.as_ref(), read_on, window)
                    .into_any_element()
            }),
            body: column()
                .children(first)
                .child(body)
                .children(under)
                .children(next.map(|next| {
                    // Tab brings it into sight. It is no reason to read on.
                    page::whole(next.pt(px(space::XS)).pb(px(space::S)))
                }))
                .children(last)
                .into_any_element(),
            still: false,
            foot,
        }
    }

    /// Before any answer: whether the call is heard, or what Hint does.
    /// `room` is the height for it, in points on screen.
    fn nothing_yet(self, room: f32, window: &mut Window) -> Div {
        let live = self.live;
        let style = self.style;
        if live.page_is_quiet() {
            return self.waiting_for_words(room, window);
        }
        if live.waits_for_resume() {
            return self.quiet(
                None,
                style.t("The meeting is paused", "Встреча на паузе"),
                Some(style.t("The transcript stays here.", "Транскрипт остаётся здесь.")),
                None,
            );
        }
        if live.broke_off() {
            return self.quiet(
                None,
                style.t("There is no answer", "Ответа нет"),
                Some(style.t(
                    "What was said is in the transcript.",
                    "Всё сказанное есть в транскрипте.",
                )),
                None,
            );
        }
        // The composer's button asks what is typed, and only then hints.
        let words = if self.typed() {
            [("Enter sends your question.", "Enter отправит ваш вопрос."); 2]
        } else {
            [
                (
                    "Hint suggests what to say next. Or ask anything.",
                    "«Подсказать» предложит, что сказать. Или спросите о чём угодно.",
                ),
                (
                    "Hint suggests what to say next.",
                    "«Подсказать» предложит, что сказать.",
                ),
            ]
        }
        .map(|(en, ru)| style.t(en, ru));
        // The words matter more than the icon where they take two lines.
        let needed = QUIET + self.quiet_lines(words[0], window) - QUIET_ROW;
        self.quiet(
            (room >= needed * self.room.scale).then_some(Icon::Hint),
            style.t("Ready to help", "Готов помочь"),
            words
                .into_iter()
                .find(|words| self.quiet_fits(words, room, window)),
            None,
        )
    }

    /// The height of `words` in the middle of an empty page, at 100% text.
    fn quiet_lines(self, words: &'static str, window: &mut Window) -> f32 {
        let line = f32::from(window.viewport_size().width) - 2. * (PANEL_INSET + space::XL);
        let line = line.min(QUIET_LINE * self.room.scale);
        text_rows(words, 0, line, window) as f32 * QUIET_ROW
    }

    /// The lowest page does not scroll while it is empty, so words that
    /// would not be whole there stay away.
    fn quiet_fits(self, words: &'static str, room: f32, window: &mut Window) -> bool {
        const TITLE: f32 = 18. * LEAD_LINE + space::S;
        !self.room.low() || (TITLE + self.quiet_lines(words, window)) * self.room.scale <= room + 1.
    }

    /// Nothing was said yet, in either view. `room` is the height for it.
    pub(super) fn waiting_for_words(self, room: f32, window: &mut Window) -> Div {
        let live = self.live;
        let [title, words] = self.waiting_words();
        let fix = live.call_audio().map(|sound| {
            let role = match sound {
                CallAudio::Missing => Role::Secondary,
                CallAudio::Silent | CallAudio::Gone => Role::Quiet,
            };
            self.open_windows(Fix::Sound, self.windows_button().role(role))
        });
        // Whoever chose a meeting without answers knows it.
        let offer = (!live.has_answers
            && !live.transcription_only
            && live.status.phase != SessionPhase::Preparing)
            .then(|| {
                transcription_status(
                    self.style.t(
                        "Connect AI before the next meeting to get answers.",
                        "Подключите ИИ перед следующей встречей, чтобы получать ответы.",
                    ),
                    self.frame,
                    self.style,
                )
            });
        let words = self.quiet_fits(words, room, window).then_some(words);
        self.quiet(None, title, words, fix)
            .children(offer.map(|offer| offer.pt(px(space::M))))
    }

    /// The words of [`Self::waiting_for_words`].
    pub(super) fn waiting_words(self) -> [&'static str; 2] {
        let live = self.live;
        let style = self.style;
        let tr = |words: [(&'static str, &'static str); 2]| words.map(|(en, ru)| style.t(en, ru));
        if let Some(sound) = live.call_audio() {
            return tr(sound.words());
        }
        if live.broke_off() {
            return tr([
                ("Nothing was transcribed", "Расшифровки нет"),
                (
                    "The meeting stopped before the first words.",
                    "Встреча прервалась до первых слов.",
                ),
            ]);
        }
        if live.waits_for_resume() {
            return tr([
                ("The meeting is paused", "Встреча на паузе"),
                (
                    "Nothing is heard until you resume.",
                    "Пока вы не продолжите, Freely ничего не слышит.",
                ),
            ]);
        }
        if live.cloud_revoked() {
            return tr([
                ("Nothing was transcribed", "Расшифровки нет"),
                (
                    "Cloud audio stopped before the first words.",
                    "Отправка звука остановлена до первых слов.",
                ),
            ]);
        }
        let off = |source| live.side(source) == Side::Off;
        let sides = [AudioSource::SystemAudio, AudioSource::LocalUser].map(off);
        if live.status.phase == SessionPhase::Preparing || sides == [true, true] {
            return tr([
                ("Getting ready to listen", "Готовимся слушать"),
                live.slow_start()
                    .unwrap_or(("This takes a moment.", "Это займёт мгновение.")),
            ]);
        }
        // The picture as it can be now: a side that is off draws nothing.
        let picture = match sides {
            [true, false] => (
                "Your voice ripples below the line.",
                "Ваш голос виден как рябь под линией.",
            ),
            [false, true] => (
                "Others rise above the line.",
                "Собеседники поднимаются над линией.",
            ),
            _ => (
                "Others rise above the line. You ripple below it.",
                "Собеседники поднимаются над линией. Вы — рябь под ней.",
            ),
        };
        tr([
            ("Listening for the first words", "Ждём первых слов"),
            picture,
        ])
    }

    /// Words in the middle of an empty page.
    fn quiet(
        self,
        icon: Option<Icon>,
        title: &'static str,
        words: Option<&'static str>,
        fix: Option<Stateful<Div>>,
    ) -> Div {
        let p = self.style.theme.palette;
        let lines = self.live.view.lines.clone();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .items_center()
            .justify_center()
            .gap(px(space::S))
            .px(px(space::XL))
            .text_center()
            // A low page shows each of them whole or not at all.
            .on_children_prepainted(move |bounds, _, _| lines.boxes(bounds))
            .children(icon.map(|icon| {
                icon_sized(icon, rems(1.5))
                    .text_color(rgb(p.insight))
                    .mb(px(space::XS))
            }))
            .child(
                div()
                    .text_size(text::lead())
                    .line_height(rems(1.125 * LEAD_LINE))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(p.ink))
                    .child(title),
            )
            .children(words.map(|words| {
                div()
                    .max_w(rems(QUIET_LINE / 16.))
                    .text_size(text::body())
                    .line_height(rems(QUIET_ROW / 16.))
                    .text_color(rgb(p.muted))
                    .child(words)
            }))
            .children(fix.map(|fix| div().pt(px(space::S)).child(fix)))
    }

    /// Who asked what and when, with the tools for the answer.
    fn question_line(self, state: Option<&AnswerState>, read_on: ReadOn, window: &Window) -> Div {
        let live = self.live;
        let style = self.style;
        let theme = style.theme;
        let p = theme.palette;
        let written = live.answer_written();
        let asked = self.asked(live.displayed_answer());
        let spoken = asked.spoken();
        let question = div()
            .relative()
            .flex()
            .items_center()
            .flex_1()
            .min_w_0()
            .gap(px(space::M))
            .text_size(text::body())
            .child(icon_sized(Icon::Hint, rems(1.)).text_color(rgb(p.insight)))
            // The sunrise is the assistant's. The name of a request may wear
            // it, and the words of a person never do.
            .map(|line| match asked.who {
                Some(who) => line.text_color(rgb(p.muted)).child(
                    div()
                        .flex_none()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.ink))
                        .child(who),
                ),
                None => line
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(p.insight)),
            })
            .child(cut(1, move || asked.what.clone()).flex_1())
            .when_some(self.frame, |line, frame| {
                let question = style.t("Question", "Вопрос");
                line.child(frame.choice_marker(format!("{question} · {spoken}"), None))
            });
        // The narrow page keeps the question and the tools.
        let roomy = self.room.width >= 600.;
        let aside = |words: String| {
            div()
                .flex_none()
                .text_size(text::caption())
                .text_color(rgb(p.muted))
                .font(tabular(window))
                .child(words)
        };
        let aside = match state {
            // While words come, this is the only sign of work. Before them
            // the waiting line under the question says it.
            Some(AnswerState::Working(words)) if written => Some(
                self.answer_note(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(space::S))
                        .child(kit::spinner(theme, "answer-working"))
                        .when(roomy, |note| note.child(aside(words.clone()))),
                    words,
                )
                .flex_none(),
            ),
            Some(AnswerState::Pinned(Behind::Nothing, words)) => Some(
                self.answer_note(aside(style.t(PINNED.0, PINNED.1).to_owned()), words)
                    .flex_none(),
            ),
            _ => live
                .displayed_answer()
                .filter(|_| roomy && written)
                .and_then(|answer| live.view.asked_at(answer.id()))
                .map(|time| aside(super::meeting::reading::clock(time))),
        };
        // Words that wait in the field took the place of the large Stop.
        let stop = live
            .answer_controls()
            .stop
            .filter(|_| self.deed() == Deed::Ask);
        let pin = if live.answer.presentation.is_pinned() {
            AnswerAction::Unfreeze
        } else {
            AnswerAction::Freeze
        };
        let read_on = (read_on == ReadOn::Tools)
            .then(|| self.read_on_control())
            .flatten();
        div()
            .flex()
            .flex_none()
            .items_center()
            .min_h(Size::Small.height())
            .pl(px(TEXT))
            .gap(px(space::L))
            .child(question)
            .children(aside)
            .when(written || stop.is_some() || read_on.is_some(), |line| {
                line.child(
                    kit::tools(theme)
                        .children(stop.map(|generation| self.small_stop(generation)))
                        .when(written, |tools| {
                            tools
                                .child(self.answer_tool(AnswerAction::Copy))
                                .child(self.answer_tool(pin))
                                .when(roomy, |tools| {
                                    // The same command as the words under
                                    // the answer, in reach while a long
                                    // answer hides them.
                                    tools.child(self.answer_tool(AnswerAction::Detailed))
                                })
                        })
                        .children(read_on),
                )
            })
    }

    fn small_stop(self, generation: GenerationId) -> Stateful<Div> {
        let theme = self.style.theme;
        let label = self.style.t(STOP.0, STOP.1);
        let button = kit::icon_button("answer-stop-small", Icon::Stop)
            .size(Size::Small)
            .build(theme)
            .tooltip(kit::tooltip(theme, label));
        let button = self.act_once(button, move |view, _, cx| view.stop_answer(generation, cx));
        self.named(button, Target::StopAnswer, label)
    }

    /// An answer tool in its fixed place. When it cannot run it stays,
    /// dimmed, and gives the reason.
    pub(super) fn answer_tool(self, action: AnswerAction) -> Stateful<Div> {
        let style = self.style;
        let copied = action == AnswerAction::Copy && self.live.view.just_copied(Copied::Answer);
        let (icon, (en, ru)) = if copied {
            (Icon::Check, Copied::WORD)
        } else {
            (action.icon(), action.name())
        };
        let name = style.t(en, ru);
        let button = kit::icon_button(action.id(), icon)
            .size(Size::Small)
            .pressed(action == AnswerAction::Unfreeze);
        let target = Target::from(action);
        let Some(generation) = self.live.answer_action(action) else {
            let (en, ru) = self.live.tool_reason(action);
            return self.waiting(button, target, name, style.t(en, ru));
        };
        self.edit(button, action, generation, name)
            .tooltip(kit::tooltip(style.theme, name))
    }

    fn edit(
        self,
        button: kit::Button,
        action: AnswerAction,
        generation: GenerationId,
        name: &'static str,
    ) -> Stateful<Div> {
        let button = self.act(button.build(self.style.theme), move |view, _, cx| {
            view.perform_answer_action(action, generation, cx);
        });
        self.named(button, Target::from(action), name)
    }

    /// The words of the answer. Every piece keeps its place in the answer's
    /// bytes, so a selection copies exactly what the model wrote.
    fn answer_words(self, window: &Window) -> Div {
        let Some(shown) = self.live.displayed_answer() else {
            return div();
        };
        let theme = self.style.theme;
        let p = theme.palette;
        let lines = &self.live.view.lines;
        let answer = &shown.text;
        let words = |range: &Range<usize>| {
            let words = answer[range.clone()].to_owned();
            let looks = strong_looks(theme, &words);
            self.selectable(words, range.start, None, looks)
        };
        let drawn = pieces(answer).into_iter().enumerate().map(|(at, piece)| {
            let above = match (at, piece.part, piece.apart) {
                (0, ..) => 0.,
                (_, _, true) => space::M + 2.,
                (_, Part::Item, false) => space::S,
                _ => 0.,
            };
            let element = match piece.part {
                Part::Lead => div()
                    .text_size(text::lead())
                    .line_height(rems(1.125 * LEAD_LINE))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(words(&piece.range)),
                Part::Body => div().child(words(&piece.range)),
                Part::Item => {
                    let marker = &answer[piece.marker.clone()];
                    let numbered = marker.starts_with(|first: char| first.is_ascii_digit());
                    let point = if numbered {
                        div()
                            .flex_none()
                            .min_w(rems(1.25))
                            .text_color(rgb(p.insight))
                            .font_weight(FontWeight::SEMIBOLD)
                            .font(tabular(window))
                            .child(marker.trim_end().to_owned())
                    } else {
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .w(rems(1.0625))
                            .h(text::reading_line())
                            .child(kit::dot(theme, Tone::Insight).size(rems(0.375)))
                    };
                    div().flex().child(point).child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(words(&(piece.marker.end..piece.range.end))),
                    )
                }
                // Opaque, because the light behind it changes.
                Part::Code => div().on_children_prepainted(lines.plates()).child(
                    div()
                        .px(px(space::L))
                        .py(px(space::M))
                        .rounded(px(radius::CONTROL))
                        .bg(theme.control_fill())
                        .when(theme.contrast, |code| {
                            code.border_1().border_color(rgb(p.outline_strong))
                        })
                        .font_family("Consolas")
                        .text_size(text::body())
                        .line_height(rems(1.3125))
                        .child(self.selectable(
                            answer[piece.range.clone()].to_owned(),
                            piece.range.start,
                            None,
                            Vec::new(),
                        )),
                ),
            };
            element.mt(px(above))
        });
        let words = div()
            .flex()
            .flex_col()
            .text_size(text::reading())
            .line_height(text::reading_line())
            .text_color(rgb(p.ink))
            .children(drawn);
        let scene = TextScene::Answer {
            generation_id: shown.identity.generation_id.raw_value(),
            completed: shown.lifecycle == AnswerLifecycle::Completed,
        };
        div()
            .relative()
            .max_w(rems(MEASURE))
            .when_some(
                self.frame.zip(readable_answer_text(shown)),
                |view, (frame, value)| {
                    view.child(frame.marker(
                        Target::Answer,
                        self.style.t("Answer", "Ответ").into(),
                        Some(value.to_owned()),
                    ))
                },
            )
            .child(scene_trace::observe(words, Some(scene)))
    }

    /// What became of an answer, in one line. The line height centres the
    /// words on the icon.
    fn status_line(self, state: &AnswerState) -> Div {
        kit::status_line(self.style.theme, state.tone(), state.label().to_owned())
            .line_height(rems(1.))
    }

    /// A line about the answer that a screen reader finds as its status.
    fn answer_note(self, line: Div, spoken: &str) -> Div {
        div()
            .relative()
            .min_w_0()
            .child(line)
            .when_some(self.frame, |row, frame| {
                row.child(frame.marker(
                    Target::AnswerStatus,
                    self.style.t("Answer status", "Статус ответа").into(),
                    Some(spoken.to_owned()),
                ))
            })
    }

    /// Why the answer ended early or no longer holds, and what helps. It
    /// stays in sight under a long answer and never moves the words.
    fn answer_foot(self, state: Option<&AnswerState>, low: Option<f32>) -> Option<Div> {
        let live = self.live;
        let style = self.style;
        let theme = style.theme;
        let note = match state {
            Some(AnswerState::Working(_)) => return None,
            Some(AnswerState::Failed(words)) => return Some(self.failure(words, low)),
            Some(AnswerState::Pinned(Behind::Nothing, _)) | None => None,
            Some(AnswerState::Pinned(Behind::Answering, words)) => {
                let words = self.answering_behind().unwrap_or(words.clone());
                let line = kit::status_line(theme, Tone::Neutral, words.clone());
                Some(self.answer_note(line.line_height(rems(1.)), &words))
            }
            // The button beside it says the rest where one row has to do.
            Some(state @ AnswerState::Pinned(Behind::Answer, words)) if self.room.low() => {
                let line = kit::status_line(theme, state.tone(), style.t(PINNED.0, PINNED.1));
                Some(self.answer_note(line.line_height(rems(1.)), words))
            }
            Some(state) => Some(self.answer_note(self.status_line(state), state.label())),
        };
        let newer = matches!(state, Some(AnswerState::Pinned(Behind::Answer, _)))
            .then(|| live.answer_action(AnswerAction::Unfreeze))
            .flatten()
            .map(|generation| {
                let name = style.t(SHOW_NEW.0, SHOW_NEW.1);
                // It unpins as the tool over the answer does, under a name
                // and an identifier of its own.
                self.step(
                    kit::button("answer-show-new", name)
                        .role(Role::Insight)
                        .size(Size::Small)
                        .icon(Icon::Hint)
                        .build(theme),
                    name,
                    Step::ShowNewAnswer(generation),
                )
            });
        let pinned = matches!(state, Some(AnswerState::Pinned(..)));
        let asked = if pinned {
            live.answer.presentation.latest_replacement()
        } else {
            live.displayed_answer()
        };
        let again = asked
            .map(|answer| answer.id())
            .filter(|answer| live.same_request(*answer).is_some())
            .map(|answer| {
                let (en, ru) = match state {
                    _ if pinned => TRY_AGAIN,
                    Some(AnswerState::Stopped(_)) => ASK_AGAIN,
                    _ => UPDATE,
                };
                let label = style.t(en, ru);
                self.step(
                    kit::button("answer-request-update", label)
                        .role(Role::Insight)
                        .size(Size::Small)
                        .icon(Icon::Retry)
                        .build(theme),
                    label,
                    Step::AskAgain(answer),
                )
            });
        (note.is_some() || newer.is_some() || again.is_some())
            .then(|| row().children(note).children(newer).children(again))
    }

    /// The question that is being answered behind the pinned answer.
    fn answering_behind(self) -> Option<String> {
        let newer = self.live.answer.presentation.latest_replacement()?;
        let question = self.asked(Some(newer)).what;
        let short = match question.char_indices().nth(QUOTE) {
            Some((end, _)) => format!("{}…", question[..end].trim_end()),
            None => question,
        };
        Some(if self.style.russian() {
            format!("Закреплён · Отвечаем: {short}")
        } else {
            format!("Pinned · Answering: {short}")
        })
    }

    /// The quiet row at the end of a finished answer.
    fn answer_next(self, state: Option<&AnswerState>) -> Option<Div> {
        let style = self.style;
        let detailed = self.live.answer_action(AnswerAction::Detailed);
        let next = next(state, detailed.is_some(), self.live.can_request_answer());
        let detail = detailed.filter(|_| next.detail).map(|generation| {
            let name = style.t(MORE_DETAIL.0, MORE_DETAIL.1);
            let button = kit::button(AnswerAction::Detailed.id(), name)
                .role(Role::Insight)
                .size(Size::Small)
                .icon(AnswerAction::Detailed.icon());
            self.edit(button, AnswerAction::Detailed, generation, name)
        });
        let follow_up = next.follow_up.then(|| {
            let label = style.t("Ask a follow-up", "Спросить по ответу");
            let button = kit::button("answer-follow-up", label)
                .role(Role::Quiet)
                .size(Size::Small);
            self.step(
                if detail.is_none() {
                    button.hangs()
                } else {
                    button
                }
                .build(style.theme),
                label,
                Step::FollowUp,
            )
        });
        let lines = self.live.view.lines.clone();
        (next != Next::default()).then(|| {
            row()
                .on_children_prepainted(move |bounds, _, _| lines.spare(rimmed(bounds)))
                .children(detail)
                .children(follow_up)
        })
    }

    /// No answer, or a broken one: what happened, and the way on. A page too
    /// `low` for all of it, in points at 100% text, has the way on beside the
    /// title, or right under it where that would wrap out of sight.
    fn failure(self, words: &str, low: Option<f32>) -> Div {
        /// The icon beside the title.
        const ICON: f32 = 1.125;
        /// A window that holds half a title beside a button, at 100% text.
        const BESIDE: f32 = 250.;
        let live = self.live;
        let style = self.style;
        let theme = style.theme;
        let p = theme.palette;
        let kept = live.answer_written();
        let title = failure_title(kept, style.russian());
        let two_lines = 2. * 16. * 1.125 * LEAD_LINE;
        let narrow = low.is_some_and(|low| self.room.width < BESIDE || low < two_lines);
        // The one way on is gone for as long as the meeting is paused.
        let waits = live.waits_for_resume() && live.answer.controls.retry.is_some();
        let words = if waits {
            let resume = style.t(
                "Resume the meeting to try again.",
                "Продолжите встречу, чтобы повторить.",
            );
            format!("{words} {resume}")
        } else {
            words.to_owned()
        };
        let spoken = page::joined(title, &words);
        let retry = live.answer_controls().retry.map(|retry| {
            let label = match retry {
                AnswerRetry::Text(_) => style.t(TRY_AGAIN.0, TRY_AGAIN.1),
                AnswerRetry::Screen(_) => {
                    style.t("Try again with a new picture", "Повторить с новым кадром")
                }
            };
            let button = kit::button("answer-retry", label)
                .role(Role::InsightPrimary)
                .icon(Icon::Retry);
            // A page this small holds a small button whole.
            let button = if narrow {
                button.size(Size::Small)
            } else {
                button
            };
            self.retry(button, retry, label)
        });
        let offline = live
            .displayed_answer()
            .and_then(|answer| answer.error.as_ref())
            .is_some_and(|error| answer_actions::connection_failed(&error.user_action));
        let network = offline.then(|| {
            let label = style.t("Check connection", "Проверить сеть");
            self.step(
                kit::button("answer-check-connection", label)
                    .role(Role::Quiet)
                    .trailing(Icon::External)
                    .hangs()
                    .build(theme),
                label,
                Step::OpenFix(Fix::Network),
            )
        });
        let heading = div()
            .relative()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(space::M))
            .text_size(text::lead())
            .line_height(rems(1.125 * LEAD_LINE))
            // As large as the words under it then, with the icon beside its
            // first line.
            .when(narrow, |heading| {
                heading
                    .items_start()
                    .text_size(text::reading())
                    .line_height(text::reading_line())
            })
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(p.ink))
            .child(
                icon_sized(Icon::Error, rems(ICON))
                    .flex_none()
                    .text_color(rgb(p.danger))
                    .when(narrow, |icon| icon.mt(rems(0.1875))),
            )
            .child(div().min_w_0().child(title));
        let explained = prose(words);
        let place = live.view.lines.text(explained.layout());
        let [mut beside, mut below, mut under] = [None, None, None];
        *match low {
            None => &mut under,
            Some(_) if narrow => &mut below,
            Some(_) => &mut beside,
        } = retry;
        let buttons = (under.is_some() || network.is_some()).then(|| {
            let lines = live.view.lines.clone();
            div()
                .on_children_prepainted(move |bounds, _, _| lines.boxes(rimmed(bounds)))
                .flex()
                .flex_wrap()
                .gap_y(px(space::M))
                // The second button hangs out to the left, also where it has
                // a row of its own.
                .gap_x(px(space::XL))
                .pt(px(space::XS))
                // Room for the light under the button.
                .pb(px(if kept { space::L } else { space::XXXL }))
                .children(under)
                .children(network)
        });
        let failure = div()
            .flex()
            .flex_col()
            .gap(px(space::XS))
            // Clear of the last words above it.
            .when(kept && low.is_none(), |failure| failure.pt(px(space::S)))
            .max_w(rems(MEASURE))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(space::M))
                    .child(heading)
                    // Its light would end at the edge of the scrolled page.
                    .children(beside.map(|retry| retry.flex_none().shadow(Vec::new()))),
            )
            .child(
                // Under the title, so the icon stands alone in its column.
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::S))
                    .ml(rems(ICON))
                    .pl(px(space::M))
                    .children(below.map(|retry| self.whole(div().flex().child(retry))))
                    .child(
                        div()
                            .on_children_prepainted(place)
                            .text_size(text::reading())
                            .line_height(text::reading_line())
                            .text_color(rgb(p.ink))
                            .child(explained),
                    )
                    .children(buttons),
            );
        self.answer_note(failure, &spoken)
    }

    /// Scrolls an answer, or the reason why there is none, that goes on
    /// under the page.
    pub(super) fn read_on_control(self) -> Option<Stateful<Div>> {
        if !self.live.view.lines.go_on() || self.live.tab() != Tab::Answer {
            return None;
        }
        let theme = self.style.theme;
        let label = self.style.t("Read on", "Читать дальше");
        let button = kit::icon_button("answer-read-on", Icon::ChevronDown)
            .role(Role::Secondary)
            .size(Size::Small)
            .build(theme)
            .rounded_full()
            .tooltip(kit::tooltip(theme, label));
        Some(self.step(button, label, Step::ReadOn))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tool_of_the_answer_waits_for_a_reason_and_copy_for_none() {
        let mut live = crate::windows_app::surface_fixture::meeting_state(true);
        let detail = |live: &LiveMeeting| live.tool_reason(AnswerAction::Detailed).0;
        live.answer.controls.stop = live.displayed_answer().map(|answer| answer.id());
        assert_eq!(detail(&live), "Wait until the answer is finished");
        live.answer.controls.stop = None;
        assert_eq!(detail(&live), answer_actions::DETAIL_REASON.0);
        // Windows slept: the answer is still there to be copied.
        live.status.phase = SessionPhase::Paused;
        live.status.system_paused = true;
        assert!(live.answer_action(AnswerAction::Copy).is_some());
        for waits in [AnswerAction::Freeze, AnswerAction::Detailed] {
            assert_eq!(live.answer_action(waits), None);
            assert_eq!(live.tool_reason(waits).0, "Resume the meeting first");
        }
    }

    #[test]
    fn read_on_stands_at_the_end_of_the_text_where_it_can() {
        assert_eq!(ReadOn::place(1000., true, true, true), ReadOn::Beside);
        // The window a meeting opens in has no room beside the text.
        assert_eq!(ReadOn::place(680., true, true, true), ReadOn::LiveLine);
        assert_eq!(ReadOn::place(680., false, true, true), ReadOn::Tools);
        // A low window gives up the row of the question and its tools.
        assert_eq!(ReadOn::place(427., false, false, true), ReadOn::Tabs);
        assert_eq!(ReadOn::place(1000., false, false, true), ReadOn::Tabs);
        // Large text in a narrow one fills that row with the two names.
        assert_eq!(ReadOn::place(180., false, false, false), ReadOn::Thumb);
    }

    #[test]
    fn a_low_page_says_what_happened_before_the_words() {
        // A title, two lines and a button stay in the default window and
        // scroll in the smallest one, where one line stays.
        assert!(foot_stays(150., true, 262.));
        assert!(!foot_stays(150., true, 102.));
        assert!(foot_stays(34., true, 102.));
        assert!(!foot_stays(34., true, 90.));
        // Without the question over them the words keep a line more.
        assert!(foot_stays(34., false, 70.));
        assert!(!foot_stays(34., false, 60.));
    }

    #[test]
    fn only_a_settled_answer_offers_what_to_do_next() {
        let both = Next {
            detail: true,
            follow_up: true,
        };
        assert_eq!(next(None, true, true), both);
        let words = || "…".to_owned();
        assert_eq!(
            next(
                Some(&AnswerState::Pinned(Behind::Nothing, words())),
                false,
                true
            ),
            Next {
                detail: false,
                follow_up: true
            }
        );
        for state in [
            AnswerState::Working(words()),
            AnswerState::Failed(words()),
            // These offer an updated answer instead.
            AnswerState::Partial(words()),
            AnswerState::Stale(words()),
            AnswerState::Stopped(words()),
        ] {
            assert_eq!(next(Some(&state), true, true), Next::default());
        }
    }
}
