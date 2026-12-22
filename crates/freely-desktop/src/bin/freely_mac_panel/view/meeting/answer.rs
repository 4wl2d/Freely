//! The answer, straight on the sky: who asked what, the words, and under
//! them what a person can do next.
use super::composer::{Deed, STOP};
use super::measure::{labelled_width, text_width};
use super::messages::CallAudio;
use super::{MeetingFix, PanelView, ReadOn, Reading};
use crate::appearance::{theme, PANEL_INSET};
use crate::native::meeting_accessibility::{
    AnswerControl, Frame as AccessibilityFrame, MeetingPanelControl, Target,
};
use crate::view::audio::{meeting_timer, source_side, SourceSide};
use crate::view::header::tabular_figures;
use crate::view::presentation;
use crate::view::reading::{answer_state, failure_title, AnswerState, Asked, Behind};
use crate::view::{text, Copied};
use freely_desktop::answer_actions::{AnswerAction, DETAIL_REASON};
use freely_desktop::answer_text::{pieces, strong_looks, Part};
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, Role, Size};
use freely_desktop::page;
use freely_desktop::prose::prose;
use freely_desktop::scene_trace::{self, TextScene};
use freely_desktop::theme::{radius, space, text as type_scale, Tone};
use freely_mac_host::protocol::{AnswerRetry, MeetingAudioSource, MeetingLanguage};
use gpui::{div, prelude::*, px, rems, rgb, Context, Div, FontWeight, Pixels, Stateful};
use std::ops::Range;
use uuid::Uuid;

/// The longest line of an answer: about 68 characters of the reading size.
const MEASURE: f32 = 38.75;
/// Between the page's edge and words that lie straight on the sky.
pub(super) const TEXT: f32 = space::XS;

const MORE_DETAIL: (&str, &str) = ("More detail", "Подробнее");

/// What became of an answer, in one line. The line height centres the words
/// on the icon.
fn status_line(state: &AnswerState) -> Div {
    kit::status_line(theme(), state.tone(), state.label().to_owned()).line_height(rems(1.))
}

const SHOW_NEW: (&str, &str) = ("Show the new answer", "Показать новый ответ");
const UPDATE: (&str, &str) = ("Request updated answer", "Запросить новый ответ");
const ASK_AGAIN: (&str, &str) = ("Ask again", "Спросить ещё раз");
const TRY_AGAIN: (&str, &str) = ("Try again", "Повторить");
/// The longest question in a line about another answer, in characters.
const QUOTE: usize = 48;

/// About how tall the words about an answer are, in points at 100% text
/// size, on a line of this width.
fn foot_height(state: Option<&AnswerState>, line: f32, language: MeetingLanguage) -> f32 {
    const ROW: f32 = 26. + space::M;
    match state {
        // A title, two lines and a button.
        Some(AnswerState::Failed(_)) => 150.,
        Some(state) => {
            let button = labelled_width(text(language, UPDATE.0, UPDATE.1), 16., true);
            let note = 14. + space::S + text_width(state.label(), 16.);
            if note + space::M + button > line {
                2. * ROW
            } else {
                ROW
            }
        }
        None => ROW,
    }
}

/// The height of an empty page: its icon, title and one line.
const QUIET: f32 = 88.;
/// The longest line on it.
const QUIET_LINE: f32 = 480.;

/// Whether the foot fits under the question and a line or two of the answer.
fn foot_stays(foot: f32, room: f32) -> bool {
    const QUESTION: f32 = 26. + space::M;
    room >= QUESTION + foot + 32.
}

fn row() -> Div {
    div().flex().flex_wrap().items_center().gap(px(space::M))
}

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

impl PanelView {
    /// A failed answer on screen can be tried again, and that is the one
    /// filled action of the page.
    pub(super) fn offers_another_try(&self) -> bool {
        self.retry().is_some()
            && matches!(
                answer_state(&self.session, self.settings_language()),
                Some(AnswerState::Failed(_))
            )
    }

    /// A failed answer could be tried again if the meeting were not paused.
    pub(super) fn waits_to_retry(&self) -> bool {
        self.session.is_paused() && self.session.answer_controls.retry.is_some()
    }

    pub(super) fn retry(&self) -> Option<AnswerRetry> {
        self.session
            .answer_controls
            .retry
            .filter(|retry| self.can_retry_answer(*retry))
    }

    /// `room` is the height of the page under the view row.
    pub(super) fn answer(
        &self,
        language: MeetingLanguage,
        width: Pixels,
        read_on: ReadOn,
        room: f32,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Reading {
        let state = answer_state(&self.session, language);
        let written = !self.session.answer.trim().is_empty();
        let scale = self.text_scale();
        let line = (f32::from(width) - 2. * (PANEL_INSET + TEXT)) / scale;
        let shared = presentation::bar(self, line, language, frame, cx);
        let (shared, high) = shared.unzip();
        if !written && state.is_none() {
            let shared = shared.map(|shared| div().px(px(TEXT)).child(shared));
            // What others see comes before an invitation to ask, where the
            // page has no room for both.
            let alone = self.call_audio().is_none()
                && high.is_some_and(|high| room / scale < QUIET + space::M + high);
            let (body, foot) = match shared {
                Some(shared) if alone => (shared, None),
                shared => {
                    let taken = high.map_or(0., |high| high + space::M);
                    let empty = self.nothing_yet(language, line, room / scale - taken, frame, cx);
                    (empty, shared)
                }
            };
            return Reading {
                head: None,
                body: body.into_any_element(),
                still: true,
                foot,
            };
        }
        let column = || {
            div()
                .flex()
                .flex_col()
                .flex_none()
                .px(px(TEXT))
                .gap(px(space::M))
        };
        // The bar of a presentation takes its room first, unless that would
        // leave less than a line of the answer.
        let room = room / scale - high.map_or(0., |high| high + space::M);
        let shared_stays = foot_stays(0., room);
        let stays = foot_stays(foot_height(state.as_ref(), line, language), room);
        let body = if written {
            self.answer_words(language, frame, cx)
        } else {
            // The first words will appear exactly here.
            match &state {
                Some(AnswerState::Working(words)) => self.answer_note(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::M))
                        .text_size(type_scale::reading())
                        .line_height(type_scale::reading_line())
                        .text_color(rgb(theme().palette.muted))
                        .child(kit::spinner(theme(), "answer-working"))
                        .child(div().min_w_0().child(words.clone())),
                    words,
                    language,
                    frame,
                ),
                Some(AnswerState::Failed(words)) => self.failure(words, stays, language, frame, cx),
                Some(state) => self.answer_note(status_line(state), state.label(), language, frame),
                None => div(),
            }
        };
        let (foot, next) = if written {
            (
                self.answer_foot(state.as_ref(), stays, language, frame, cx),
                self.answer_next(state.as_ref(), language, frame, cx),
            )
        } else {
            (None, None)
        };
        // A low page has no place for both. What happened comes first then,
        // and the words scroll under it. Someone who has read on would miss
        // why the answer ended and the way to try again.
        if !stays
            && matches!(state, Some(AnswerState::Failed(_)))
            && self.page.fails_now(self.session.answer_controls.displayed)
        {
            self.reset_scroll();
            self.page.follow_again();
        }
        let (first, foot) = if stays { (None, foot) } else { (foot, None) };
        let (last, shared) = if shared_stays {
            (None, shared)
        } else {
            (shared, None)
        };
        let foot =
            (foot.is_some() || shared.is_some()).then(|| column().children(foot).children(shared));
        Reading {
            head: Some(self.question_line(state.as_ref(), language, width, read_on, frame, cx)),
            body: column()
                .children(first)
                .child(body)
                .children(next.map(|next| next.pt(px(space::XS)).pb(px(space::S))))
                .children(last)
                .into_any_element(),
            still: false,
            foot,
        }
    }

    /// Before any answer: whether the call is heard, or what Hint does.
    /// `line` and `room` are its width and height at 100% text size.
    fn nothing_yet(
        &self,
        language: MeetingLanguage,
        line: f32,
        room: f32,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        if self.session.transcript.is_empty() {
            return self.waiting_for_words(language, frame, cx);
        }
        let tr = |en, ru| text(language, en, ru);
        if self.session.is_paused() {
            return self.quiet(
                None,
                Some(tr("The meeting is paused", "Встреча на паузе")),
                tr("The transcript stays here.", "Транскрипт остаётся здесь."),
                None,
            );
        }
        // The composer's button asks what is typed, and only then hints.
        let words = if self.page.editor.written {
            tr("Return sends your question.", "Return отправит ваш вопрос.")
        } else {
            tr(
                "Hint suggests what to say next. Or ask anything.",
                "«Подсказать» предложит, что сказать. Или спросите о чём угодно.",
            )
        };
        // The words matter more than the icon where they take two lines.
        let lines = (text_width(words, 16.) / (line - 2. * space::XL).min(QUIET_LINE)).ceil();
        let icon = (room >= QUIET + (lines - 1.) * 21.).then_some(Icon::Hint);
        self.quiet(icon, Some(tr("Ready to help", "Готов помочь")), words, None)
    }

    /// Nothing was said yet, in either view.
    pub(super) fn waiting_for_words(
        &self,
        language: MeetingLanguage,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let (title, words) = self.waiting_words(language);
        let fix = self.call_audio().map(|state| {
            let role = match state {
                CallAudio::Missing => Role::Secondary,
                CallAudio::Silent | CallAudio::Gone => Role::Quiet,
            };
            self.call_audio_settings(role, Size::Regular, false, language, frame, cx)
        });
        self.quiet(None, Some(title), words, fix)
    }

    /// Words in the middle of an empty page.
    fn quiet(
        &self,
        icon: Option<Icon>,
        title: Option<&'static str>,
        words: &'static str,
        fix: Option<Stateful<Div>>,
    ) -> Div {
        let theme = theme();
        let p = theme.palette;
        let lines = self.page.lines.clone();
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
            .children(title.map(|title| {
                div()
                    .text_size(type_scale::lead())
                    .line_height(rems(1.125 * LEAD_LINE))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(p.ink))
                    .child(title)
            }))
            .child(
                div()
                    .max_w(rems(QUIET_LINE / 16.))
                    .text_size(type_scale::body())
                    .line_height(rems(1.3125))
                    .text_color(rgb(p.muted))
                    .child(page::sentences(words)),
            )
            .children(fix.map(|fix| div().pt(px(space::S)).child(fix)))
    }

    /// What a start that takes longer than a moment waits for. The clock is
    /// running, so it also says that nothing is heard.
    pub(in crate::view) fn slow_start(&self, language: MeetingLanguage) -> Option<&'static str> {
        /// Seconds that still are a moment.
        const MOMENT: u64 = 5;
        let session = &self.session;
        (!session.capture_ready && session.elapsed_seconds >= MOMENT).then(|| {
            if session.cloud_speech_active {
                text(
                    language,
                    "Still connecting to the speech service. Freely does not hear anything yet.",
                    "Сервис расшифровки ещё не подключился. Freely пока ничего не слышит.",
                )
            } else {
                text(
                    language,
                    "The speech model is still loading. Freely does not hear anything yet.",
                    "Модель речи ещё загружается. Freely пока ничего не слышит.",
                )
            }
        })
    }

    /// The words of [`Self::waiting_for_words`].
    pub(super) fn waiting_words(&self, language: MeetingLanguage) -> (&'static str, &'static str) {
        let tr = |en, ru| text(language, en, ru);
        if let Some(state) = self.call_audio() {
            state.words(language)
        } else if self.session.is_paused() {
            (
                tr("The meeting is paused", "Встреча на паузе"),
                tr(
                    "Nothing is heard until you resume.",
                    "Пока вы не продолжите, Freely ничего не слышит.",
                ),
            )
        } else if !self.session.capture_ready {
            (
                tr("Getting ready to listen", "Готовимся слушать"),
                self.slow_start(language)
                    .unwrap_or(tr("This takes a moment.", "Это займёт мгновение.")),
            )
        } else {
            // The picture as it can be now: a side that is off draws nothing.
            let off = |source| source_side(self, source) == SourceSide::Off;
            let picture = match (
                off(MeetingAudioSource::SystemAudio),
                off(MeetingAudioSource::Microphone),
            ) {
                (true, false) => tr(
                    "Your voice ripples below the line.",
                    "Ваш голос виден как рябь под линией.",
                ),
                (false, true) => tr(
                    "Others rise above the line.",
                    "Собеседники поднимаются над линией.",
                ),
                _ => tr(
                    "Others rise above the line. You ripple below it.",
                    "Собеседники поднимаются над линией. Вы — рябь под ней.",
                ),
            };
            (
                tr("Listening for the first words", "Ждём первых слов"),
                picture,
            )
        }
    }

    /// Who asked what and when, with the tools for the answer.
    fn question_line(
        &self,
        state: Option<&AnswerState>,
        language: MeetingLanguage,
        width: Pixels,
        read_on: ReadOn,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let theme = theme();
        let p = theme.palette;
        let tr = |en, ru| text(language, en, ru);
        let controls = self.session.answer_controls;
        let written = !self.session.answer.trim().is_empty();
        let generation = controls.displayed.or(controls.stop);
        let asked = generation
            .and_then(|generation| self.answer_request(generation))
            .map(|request| {
                let heard = matches!(request, crate::view::AnswerRequest::Question(question)
                    if self.page.heard.iter().any(|(_, heard)| heard == question));
                Asked::new(request, heard, language)
            })
            .unwrap_or(Asked {
                who: None,
                // Asked for outside the panel, so the words are not known
                // here.
                what: tr("Suggested answer", "Предложенный ответ").to_owned(),
            });
        let spoken = asked.spoken();
        let question = div()
            .relative()
            .flex()
            .items_center()
            .flex_1()
            .min_w_0()
            .gap(px(space::M))
            .text_size(type_scale::body())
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
            .child(page::text_lines::cut(1, move || asked.what.clone()).flex_1())
            .when_some(frame, |line, frame| {
                line.child(frame.marker(
                    Target::AnswerQuestion,
                    tr("Question", "Вопрос").into(),
                    Some(spoken.clone()),
                ))
            });
        // The narrow page keeps the question and the tools.
        let roomy = f32::from(width) >= 600. * self.text_scale();
        let aside = |words: String| {
            div()
                .flex_none()
                .text_size(type_scale::caption())
                .text_color(rgb(p.muted))
                .font(tabular_figures())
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
                    language,
                    frame,
                )
                .flex_none(),
            ),
            Some(AnswerState::Pinned(Behind::Nothing, words)) => Some(
                self.answer_note(
                    aside(tr("Pinned", "Закреплён").to_owned()),
                    words,
                    language,
                    frame,
                )
                .flex_none(),
            ),
            _ => generation
                .filter(|_| roomy && written)
                .and_then(|generation| self.page.time(generation))
                .map(|time| aside(meeting_timer(time))),
        };
        let stop = controls
            .stop
            .filter(|generation| self.can_stop_answer(*generation) && self.deed() == Deed::Ask);
        let paused = self.session.is_paused();
        let tool = |action: AnswerAction, target: Target| {
            let (en, ru) = action.name();
            let control = self
                .answer_control(action)
                .filter(|control| matches!(control, AnswerControl::Displayed(..)));
            let copied = action == AnswerAction::Copy && self.just_copied(Copied::Answer);
            let (icon, (en, ru)) = if copied {
                (Icon::Check, Copied::WORD)
            } else {
                (action.icon(), (en, ru))
            };
            self.answer_tool(
                kit::icon_button(action.id(), icon).pressed(action == AnswerAction::Unfreeze),
                tr(en, ru),
                control.ok_or((
                    target,
                    if paused {
                        tr("Resume the meeting first", "Сначала продолжите встречу")
                    } else if self.diagnostics_in_progress() {
                        tr(
                            "Wait until diagnostics are saved",
                            "Дождитесь сохранения диагностики",
                        )
                    } else {
                        tr("Not available right now", "Сейчас недоступно")
                    },
                )),
                frame,
                cx,
            )
        };
        let pin = if controls.frozen {
            tool(AnswerAction::Unfreeze, Target::UnfreezeAnswer)
        } else {
            tool(AnswerAction::Freeze, Target::FreezeAnswer)
        };
        // The same command as the words under the answer, in reach while a
        // long answer hides them.
        let detail = (roomy && written).then(|| {
            let label = tr(MORE_DETAIL.0, MORE_DETAIL.1);
            let control = self.answer_control(AnswerAction::Detailed);
            let reason = if controls.frozen {
                tr("Unpin the answer first", "Сначала открепите ответ")
            } else if paused {
                tr("Resume the meeting first", "Сначала продолжите встречу")
            } else if controls.stop.is_some() {
                tr(
                    "Wait until the answer is finished",
                    "Дождитесь конца ответа",
                )
            } else {
                tr(DETAIL_REASON.0, DETAIL_REASON.1)
            };
            kit::icon_button("answer-more-detail", AnswerAction::Detailed.icon())
                .size(Size::Small)
                .disabled(control.is_none())
                .build(theme)
                .relative()
                .tooltip(kit::tooltip(
                    theme,
                    if control.is_some() {
                        label.to_owned()
                    } else {
                        format!("{label}\n{reason}")
                    },
                ))
                .when_some(control, |button, control| {
                    button.on_click(cx.listener(move |view, _, _, _| {
                        let _ = view.send.send(control.message());
                    }))
                })
                .when_some(frame, |button, frame| {
                    button.child(match control {
                        Some(control) => frame
                            .answer_icon_marker(Target::MoreDetail, label, control)
                            .into_any_element(),
                        None => frame
                            .marker(Target::MoreDetail, label.into(), Some(reason.into()))
                            .into_any_element(),
                    })
                })
        });
        let read_on = (read_on == ReadOn::Tools)
            .then(|| self.read_on_control(language, frame, cx))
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
                        .children(stop.map(|generation| {
                            self.answer_tool(
                                kit::icon_button("answer-stop", Icon::Stop),
                                tr(STOP.0, STOP.1),
                                Ok(AnswerControl::Stop(generation)),
                                frame,
                                cx,
                            )
                        }))
                        .when(written, |tools| {
                            tools
                                .child(tool(AnswerAction::Copy, Target::CopyAnswer))
                                .child(pin)
                                .children(detail)
                        })
                        .children(read_on),
                )
            })
    }

    /// An answer tool in its fixed place. Without a control it stays,
    /// disabled, and gives the reason.
    fn answer_tool(
        &self,
        button: kit::Button,
        label: &'static str,
        action: Result<AnswerControl, (Target, &'static str)>,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let theme = theme();
        let button = button
            .size(Size::Small)
            .disabled(action.is_err())
            .build(theme)
            .relative();
        match action {
            Ok(control) => button
                .tooltip(kit::tooltip(theme, label))
                .on_click(cx.listener(move |view, _, _, _| {
                    let _ = view.send.send(control.message());
                }))
                .when_some(frame, |button, frame| {
                    button.child(frame.answer_marker(label, control))
                }),
            Err((target, reason)) => button
                .tooltip(kit::tooltip(theme, format!("{label}\n{reason}")))
                .when_some(frame, |button, frame| {
                    button.child(frame.marker(target, label.into(), Some(reason.into())))
                }),
        }
    }

    /// The words of the answer. Every piece keeps its place in the answer's
    /// bytes, so a selection copies exactly what the model wrote.
    fn answer_words(
        &self,
        language: MeetingLanguage,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let theme = theme();
        let p = theme.palette;
        let answer = &self.session.answer;
        let words = |range: &Range<usize>| {
            let words = answer[range.clone()].to_owned();
            let looks = strong_looks(theme, &words);
            self.selectable_text(words, range.start, None, looks, cx)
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
                    .text_size(type_scale::lead())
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
                            .font(tabular_figures())
                            .child(marker.trim_end().to_owned())
                    } else {
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .w(rems(1.0625))
                            .h(type_scale::reading_line())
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
                Part::Code => div()
                    .on_children_prepainted(self.page.lines.plates())
                    .child(
                        div()
                            .px(px(space::L))
                            .py(px(space::M))
                            .rounded(px(radius::CONTROL))
                            .bg(theme.control_fill())
                            .when(theme.contrast, |code| {
                                code.border_1().border_color(rgb(p.outline_strong))
                            })
                            .font_family("Menlo")
                            .text_size(type_scale::body())
                            .line_height(rems(1.3125))
                            .child(self.selectable_text(
                                answer[piece.range.clone()].to_owned(),
                                piece.range.start,
                                None,
                                Vec::new(),
                                cx,
                            )),
                    ),
            };
            element.mt(px(above))
        });
        let scene = self.session.answer_scene.as_ref().and_then(|sample| {
            Some(TextScene::Answer {
                generation_id: Uuid::parse_str(&sample.generation_id).ok()?,
                completed: sample.completed,
            })
        });
        let words = div()
            .flex()
            .flex_col()
            .text_size(type_scale::reading())
            .line_height(type_scale::reading_line())
            .text_color(rgb(p.ink))
            .children(drawn);
        div()
            .relative()
            .max_w(rems(MEASURE))
            .when_some(frame, |view, frame| {
                view.child(frame.marker(
                    Target::Answer,
                    text(language, "Answer", "Ответ").into(),
                    Some(answer.clone()),
                ))
            })
            .child(scene_trace::observe(words, scene))
    }

    /// A line about the answer that VoiceOver finds as its status.
    fn answer_note(
        &self,
        line: Div,
        spoken: &str,
        language: MeetingLanguage,
        frame: Option<&AccessibilityFrame>,
    ) -> Div {
        div()
            .relative()
            .min_w_0()
            .child(line)
            .when_some(frame, |row, frame| {
                row.child(frame.marker(
                    Target::AnswerStatus,
                    text(language, "Answer status", "Статус ответа").into(),
                    Some(spoken.to_owned()),
                ))
            })
    }

    /// Why the answer ended early or no longer holds, and what helps. It
    /// stays in sight under a long answer and never moves the words.
    fn answer_foot(
        &self,
        state: Option<&AnswerState>,
        stays: bool,
        language: MeetingLanguage,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let theme = theme();
        let tr = |en, ru| text(language, en, ru);
        let controls = self.session.answer_controls;
        let note = match state {
            Some(AnswerState::Working(_)) => return None,
            Some(AnswerState::Failed(words)) => {
                return Some(self.failure(words, stays, language, frame, cx));
            }
            Some(AnswerState::Pinned(Behind::Nothing, _)) => None,
            Some(AnswerState::Pinned(Behind::Answering, words)) => {
                let words = self.answering_behind(language).unwrap_or(words.clone());
                let line = kit::status_line(theme, Tone::Neutral, words.clone());
                Some(self.answer_note(line.line_height(rems(1.)), &words, language, frame))
            }
            Some(state) => {
                Some(self.answer_note(status_line(state), state.label(), language, frame))
            }
            None => None,
        };
        let newer = matches!(state, Some(AnswerState::Pinned(Behind::Answer, _)))
            .then(|| self.answer_control(AnswerAction::Unfreeze))
            .flatten()
            .map(|control| {
                let label = tr(SHOW_NEW.0, SHOW_NEW.1);
                kit::button("answer-show-new", label)
                    .role(Role::Insight)
                    .size(Size::Small)
                    .icon(Icon::Hint)
                    .build(theme)
                    .relative()
                    .on_click(cx.listener(move |view, _, _, _| {
                        let _ = view.send.send(control.message());
                    }))
                    .when_some(frame, |button, frame| {
                        button.child(frame.answer_icon_marker(
                            Target::ShowNewAnswer,
                            label,
                            control,
                        ))
                    })
            });
        // The answer behind a pinned one has a name of its own.
        let asked = match state {
            Some(AnswerState::Pinned(..)) => self.meeting_ui.newest(),
            _ => controls.displayed,
        };
        let update = asked
            .filter(|generation| self.can_request_updated_answer(*generation))
            .map(|generation| {
                let label = match state {
                    Some(AnswerState::Pinned(..)) => TRY_AGAIN,
                    _ if self.answer_stopped() => ASK_AGAIN,
                    _ => UPDATE,
                };
                let label = tr(label.0, label.1);
                self.bind_control(
                    kit::button("answer-request-update", label)
                        .role(Role::Insight)
                        .size(Size::Small)
                        .icon(Icon::Retry)
                        .build(theme),
                    label,
                    Ok(MeetingPanelControl::RequestUpdatedAnswer(generation)),
                    frame,
                    cx,
                )
            });
        (note.is_some() || newer.is_some() || update.is_some())
            .then(|| row().children(note).children(newer).children(update))
    }

    /// The question that is being answered behind the pinned answer.
    fn answering_behind(&self, language: MeetingLanguage) -> Option<String> {
        let request = self.answer_request(self.session.answer_controls.stop?)?;
        let question = Asked::new(request, false, language).what;
        let short = match question.char_indices().nth(QUOTE) {
            Some((end, _)) => format!("{}…", question[..end].trim_end()),
            None => question,
        };
        Some(match language {
            MeetingLanguage::Russian => format!("Закреплён · Отвечаем: {short}"),
            MeetingLanguage::English => format!("Pinned · Answering: {short}"),
        })
    }

    /// The quiet row at the end of a finished answer.
    fn answer_next(
        &self,
        state: Option<&AnswerState>,
        language: MeetingLanguage,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let detailed = self.answer_control(AnswerAction::Detailed);
        let next = next(
            state,
            detailed.is_some(),
            self.can_submit_draft(self.question_session()),
        );
        let detail = detailed.filter(|_| next.detail).map(|control| {
            let label = text(language, MORE_DETAIL.0, MORE_DETAIL.1);
            self.answer_tool(
                kit::button(AnswerAction::Detailed.id(), label)
                    .role(Role::Insight)
                    .icon(AnswerAction::Detailed.icon()),
                label,
                Ok(control),
                frame,
                cx,
            )
        });
        let follow_up = next.follow_up.then(|| {
            let label = text(language, "Ask a follow-up", "Спросить по ответу");
            let button = kit::button("answer-follow-up", label)
                .role(Role::Quiet)
                .size(Size::Small);
            self.bind_control(
                if detail.is_none() {
                    button.hangs()
                } else {
                    button
                }
                .build(theme()),
                label,
                Ok(MeetingPanelControl::FollowUp),
                frame,
                cx,
            )
        });
        let lines = self.page.lines.clone();
        (next != Next::default()).then(|| {
            row()
                .on_children_prepainted(move |bounds, _, _| lines.spare(bounds))
                .children(detail)
                .children(follow_up)
        })
    }

    /// No answer, or a broken one: what happened, and the way on. Without
    /// `room` for all of it, the way on stands beside the title.
    fn failure(
        &self,
        words: &str,
        room: bool,
        language: MeetingLanguage,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        /// The icon beside the title.
        const ICON: f32 = 1.125;
        let theme = theme();
        let p = theme.palette;
        let tr = |en, ru| text(language, en, ru);
        let kept = !self.session.answer.trim().is_empty();
        let title = failure_title(kept, language);
        // The one way on is gone for as long as the meeting is paused.
        let resume = tr(
            "Resume the meeting to try again.",
            "Продолжите встречу, чтобы повторить.",
        );
        let words = if self.waits_to_retry() {
            format!("{words} {resume}")
        } else {
            words.to_owned()
        };
        let spoken = page::joined(title, &words);
        let retry = self.retry().map(|retry| {
            let label = match retry {
                AnswerRetry::Text(_) => tr(TRY_AGAIN.0, TRY_AGAIN.1),
                AnswerRetry::Screen(_) => {
                    tr("Try again with a new picture", "Повторить с новым кадром")
                }
            };
            let control = AnswerControl::Retry(retry);
            kit::button("answer-retry", label)
                .role(Role::InsightPrimary)
                .icon(Icon::Retry)
                .build(theme)
                .relative()
                .on_click(cx.listener(move |view, _, _, _| {
                    let _ = view.send.send(control.message());
                }))
                .when_some(frame, |button, frame| {
                    button.child(frame.answer_marker(label, control))
                })
        });
        let network = self
            .session
            .answer_controls
            .displayed
            .map(MeetingFix::Connection)
            .filter(|fix| self.offers_fix(*fix))
            .map(|fix| {
                let label = tr("Check connection", "Проверить сеть");
                self.bind_control(
                    kit::button("answer-check-connection", label)
                        .role(Role::Quiet)
                        .trailing(Icon::External)
                        .hangs()
                        .build(theme),
                    label,
                    Ok(MeetingPanelControl::OpenFix(fix)),
                    frame,
                    cx,
                )
            });
        let heading = div()
            .relative()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(space::M))
            .text_size(type_scale::lead())
            .line_height(rems(1.125 * LEAD_LINE))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(p.ink))
            .child(icon_sized(Icon::Error, rems(ICON)).text_color(rgb(p.danger)))
            .child(div().min_w_0().child(title))
            .when_some(frame, |row, frame| {
                // The failure has a node of its own, so a message about
                // another problem can show in the same frame.
                row.child(frame.marker(
                    Target::AnswerStatus,
                    tr("Answer status", "Статус ответа").into(),
                    Some(spoken.clone()),
                ))
                .child(frame.marker(
                    Target::AnswerFailure,
                    tr("Answer error", "Ошибка ответа").into(),
                    Some(spoken.clone()),
                ))
            });
        let explained = prose(words);
        let place = self.page.lines.text(explained.layout());
        let (beside, under) = if room { (None, retry) } else { (retry, None) };
        let buttons = (under.is_some() || network.is_some()).then(|| {
            let lines = self.page.lines.clone();
            div()
                .on_children_prepainted(move |bounds, _, _| lines.boxes(bounds))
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
        div()
            .flex()
            .flex_col()
            .gap(px(space::XS))
            // Clear of the last words above it.
            .when(kept && room, |failure| failure.pt(px(space::S)))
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
                    .child(
                        div()
                            .on_children_prepainted(place)
                            .text_size(type_scale::reading())
                            .line_height(type_scale::reading_line())
                            .text_color(rgb(p.ink))
                            .child(explained),
                    )
                    .children(buttons),
            )
    }
}

/// The lead's line height, in its own size.
const LEAD_LINE: f32 = 1.4;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_low_page_says_what_happened_before_the_words() {
        // The page of the default window and of the smallest one.
        const PAGE: (f32, f32) = (680., 262.);
        const LOW: (f32, f32) = (480., 102.);
        let stays = |state: &AnswerState, (line, room): (f32, f32), language| {
            foot_stays(foot_height(Some(state), line, language), room)
        };
        let failed =
            AnswerState::Failed("The connection broke off before the answer was finished.".into());
        let partial = AnswerState::Partial("Interrupted · partial answer".into());
        let long = AnswerState::Stale("Транскрипт, на котором основан ответ, исправлен".into());
        for (state, language, low) in [
            (failed, MeetingLanguage::English, false),
            (partial, MeetingLanguage::English, true),
            (long, MeetingLanguage::Russian, false),
        ] {
            assert!(stays(&state, PAGE, language));
            assert_eq!(stays(&state, LOW, language), low);
        }
    }

    #[test]
    fn only_a_settled_answer_offers_what_to_do_next() {
        let both = Next {
            detail: true,
            follow_up: true,
        };
        assert_eq!(next(None, true, true), both);
        let words = || "…".to_owned();
        for state in [
            AnswerState::Working(words()),
            AnswerState::Failed(words()),
            // These offer an updated answer instead.
            AnswerState::Partial(words()),
            AnswerState::Stale(words()),
        ] {
            assert_eq!(next(Some(&state), true, true), Next::default());
        }
    }
}
