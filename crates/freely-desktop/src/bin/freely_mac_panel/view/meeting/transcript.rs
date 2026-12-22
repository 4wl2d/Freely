//! The transcript: turns with one gutter for the speakers, the turn being
//! spoken now, and the newest words of the call under an answer.
use super::answer::TEXT;
use super::measure::{text_width, SEMIBOLD};
use super::{PanelView, Reading, OUTSET};
use crate::appearance::{scaled_length, theme, DEFAULT_REM, PANEL_INSET};
use crate::native::meeting_accessibility::{
    ControlState, Frame as AccessibilityFrame, MeetingPanelControl, Target,
};
use crate::view::header::tabular_figures;
use crate::view::reading::{speaker, Transcript, Turn};
use crate::view::{text, Copied};
use freely_desktop::icons::Icon;
use freely_desktop::kit::{self, Role, Size, States};
use freely_desktop::page::beside::Beside;
use freely_desktop::page::joined;
use freely_desktop::scene_trace;
use freely_desktop::theme::{radius, space, text as type_scale, Theme};
use freely_mac_host::protocol::{MeetingAudioSource, MeetingLanguage, Route};
use gpui::{
    div, prelude::*, px, rems, rgb, AnyElement, Context, Div, FontWeight, Pixels, Stateful,
};
use uuid::Uuid;

/// The column of the speakers, in points at 100%. A longer name than the
/// English ones widens it.
const GUTTER: f32 = 88.;
/// The text size, where 1 is 100%, from which the speaker stands over the
/// words instead of beside them.
const STACKED: f32 = 1.5;
/// Half the space between two turns. The plate of the live turn fills it.
const TURN: f32 = 7.;
/// The least height that has room for a question and its button, or for the
/// time under a name.
const ASKING: f32 = 96.;
/// How far from the end the transcript counts as scrolled away, in points.
const AWAY: f32 = 24.;

/// Where a turn stands.
#[derive(Clone, Copy)]
struct Place {
    /// It is the newest one.
    last: bool,
    /// The page has room for a line or two.
    low: bool,
}

/// The question of a turn that a person chose to have answered. It names
/// the words and when they were said, so a button painted for other words
/// never asks new ones, and the same question later is another one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HeardQuestion {
    session: Uuid,
    key: u64,
}

impl HeardQuestion {
    pub(super) fn new(session: Uuid, said: Option<u64>, question: &str) -> Self {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        said.hash(&mut hasher);
        question.hash(&mut hasher);
        Self {
            session,
            key: hasher.finish(),
        }
    }
}

fn voice(theme: Theme, source: Option<MeetingAudioSource>) -> u32 {
    let p = theme.palette;
    match source {
        Some(MeetingAudioSource::Microphone) => p.accent,
        Some(MeetingAudioSource::SystemAudio) => p.voice,
        None => p.muted,
    }
}

/// The end of `words` that fits `room` points, after an ellipsis. It starts
/// with a whole word.
fn tail(words: &str, room: f32, rem: f32) -> String {
    let words = words.trim();
    if text_width(words, rem) <= room {
        return words.to_owned();
    }
    let start = words
        .char_indices()
        .filter(|(_, letter)| letter.is_whitespace())
        .map(|(at, letter)| at + letter.len_utf8())
        .find(|start| text_width("…", rem) + text_width(&words[*start..], rem) <= room);
    start.map_or_else(|| "…".to_owned(), |start| format!("…{}", &words[start..]))
}

impl PanelView {
    fn spoken(&self) -> Transcript {
        Transcript::new(&self.session.transcript, self.settings_language())
    }

    /// The other side's last question, while it can be answered and was not
    /// asked yet.
    pub(crate) fn heard_question(&self) -> Option<(HeardQuestion, String)> {
        let transcript = self.spoken();
        self.heard_in(&transcript)
            .map(|(_, control, question)| (control, question))
    }

    fn heard_in(&self, transcript: &Transcript) -> Option<(usize, HeardQuestion, String)> {
        let session = self.question_session()?;
        if !self.can_quick_actions() {
            return None;
        }
        let (at, question) = transcript.question()?;
        let end = question.as_ptr() as usize - transcript.text.as_ptr() as usize + question.len();
        let said = transcript.turns[at].second_before(end);
        let control = HeardQuestion::new(session, said, question);
        if self.page.heard.iter().any(|(asked, _)| *asked == control) {
            return None;
        }
        Some((at, control, question.to_owned()))
    }

    /// Names the next answer by the question the other side asked.
    pub(crate) fn note_heard(&mut self, asked: HeardQuestion, question: String) {
        self.page.sent_heard(asked, question, &self.session);
    }

    pub(super) fn transcript(
        &self,
        language: MeetingLanguage,
        room: f32,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Reading {
        let tr = |en, ru| text(language, en, ru);
        let node = |element: Div, name: &str, spoken: String| {
            element.relative().when_some(
                frame.filter(|_| self.session_running),
                |element, frame| {
                    element.child(frame.marker(Target::Transcript, name.into(), Some(spoken)))
                },
            )
        };
        if self.session.transcript.is_empty() {
            let (title, words) = self.waiting_words(language);
            return Reading {
                head: None,
                body: node(
                    self.waiting_for_words(language, frame, cx),
                    tr("Transcript", "Транскрипт"),
                    joined(title, words),
                )
                .into_any_element(),
                still: true,
                foot: None,
            };
        }
        let theme = theme();
        let transcript = self.spoken();
        // The note above a trimmed transcript belongs to its spoken name, so
        // the text and its selection offsets stay as drawn.
        let shown = self
            .session
            .transcript
            .iter()
            .filter(|line| !crate::view::reading::is_gap(line))
            .count();
        let earlier = tr(
            "Earlier lines are kept for export",
            "Более ранние реплики сохранены для экспорта",
        );
        let trimmed = self.session.transcript_segments > shown;
        let name = if trimmed {
            format!("{} · {earlier}", tr("Transcript", "Транскрипт"))
        } else {
            tr("Transcript", "Транскрипт").to_owned()
        };
        let heard = self.heard_in(&transcript);
        let last = transcript.turns.len() - 1;
        let low = room < ASKING * self.text_scale();
        let turns = div()
            .flex()
            .flex_col()
            .flex_none()
            .mx(px(-OUTSET))
            .when(trimmed, |turns| {
                // It stands where the words do, not where a name would.
                turns.child(
                    div()
                        .px(px(OUTSET + TEXT))
                        .py(px(TURN))
                        .when(self.text_scale() < STACKED, |line| {
                            line.pl(rems((OUTSET + TEXT + gutter_width(language)) / DEFAULT_REM))
                        })
                        .text_size(type_scale::body())
                        .text_color(rgb(theme.palette.muted))
                        .child(earlier),
                )
            })
            .children(transcript.turns.iter().enumerate().map(|(at, turn)| {
                // A low page keeps its few lines for the words. Hint answers
                // the same question.
                let ask = heard
                    .as_ref()
                    .filter(|(asked, ..)| *asked == at && !low)
                    .map(|(_, control, _)| self.answer_this(*control, language, frame, cx));
                let place = Place {
                    last: at == last,
                    low,
                };
                self.turn(&transcript, turn, place, ask, language, cx)
            }));
        Reading {
            head: None,
            body: node(turns, &name, transcript.text.clone()).into_any_element(),
            still: false,
            foot: None,
        }
    }

    fn turn(
        &self,
        transcript: &Transcript,
        turn: &Turn,
        place: Place,
        ask: Option<Stateful<Div>>,
        language: MeetingLanguage,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = theme();
        let p = theme.palette;
        let piece = |range: &std::ops::Range<usize>| {
            self.selectable_text(
                transcript.words(range).to_owned(),
                range.start,
                None,
                Vec::new(),
                cx,
            )
        };
        let live = turn.live.is_some() && place.last;
        let stacked = self.text_scale() >= STACKED;
        let time = if place.low && !stacked {
            // A line under the name would make one line of speech too tall
            // for the page, and then leave it out.
            div()
        } else if live {
            div().child(text(language, "Now", "Сейчас"))
        } else {
            piece(&turn.time)
        };
        let name = div()
            .text_size(type_scale::body())
            .line_height(rems(1.25))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(voice(theme, turn.source)))
            .flex()
            .items_center()
            .gap(px(space::S))
            .child(piece(&turn.name))
            .when(live, |name| name.child(speaking(voice(theme, turn.source))));
        let time = div()
            .text_size(type_scale::caption())
            .line_height(rems(1.125))
            .text_color(rgb(p.muted))
            .font(tabular_figures())
            .child(time);
        let speaker = if stacked {
            div()
                .flex()
                .flex_none()
                .items_baseline()
                .gap(px(space::M))
                .child(name)
                .child(time)
                .into_any_element()
        } else {
            Beside {
                // The smaller words stand on the line of the speech.
                name: name.pt(px(1.)).into_any_element(),
                time: time.into_any_element(),
                width: scaled_length(gutter_width(language)),
                scroll: self.scroll.clone(),
            }
            .into_any_element()
        };
        let changing = turn
            .live
            .as_ref()
            .map(|live| live.start - turn.speech.start..live.end - turn.speech.start);
        let speech = self.selectable_text(
            transcript.words(&turn.speech).to_owned(),
            turn.speech.start,
            changing,
            Vec::new(),
            cx,
        );
        // Each segment of the turn is timed on its own.
        let speech = turn
            .scenes
            .iter()
            .fold(speech.into_any_element(), |speech, scene| {
                scene_trace::observe(speech, Some(*scene))
            });
        div()
            .flex()
            .flex_none()
            .when(stacked, |row| row.flex_col())
            // The clear edge of a settled turn keeps all words in one line,
            // the one of the tabs above.
            .when(theme.contrast, |row| row.border_1())
            .px(px(OUTSET + TEXT - if theme.contrast { 1. } else { 0. }))
            .py(px(TURN))
            .rounded(px(radius::CARD))
            .when(live, |row| {
                row.bg(theme.live_fill())
                    .when(theme.contrast, |row| row.border_color(rgb(p.accent)))
            })
            .child(speaker)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(space::S))
                    // What was not heard is a note of Freely, not speech.
                    .text_size(if turn.gap {
                        type_scale::body()
                    } else {
                        type_scale::reading()
                    })
                    .line_height(type_scale::reading_line())
                    .text_color(rgb(
                        if turn.gap || turn.source == Some(MeetingAudioSource::Microphone) && !live
                        {
                            p.muted
                        } else {
                            p.ink
                        },
                    ))
                    .child(speech)
                    .children(ask.map(|ask| {
                        div()
                            .flex()
                            .on_children_prepainted(self.page.lines.owned())
                            .child(ask)
                    })),
            )
            .into_any_element()
    }

    fn answer_this(
        &self,
        question: HeardQuestion,
        language: MeetingLanguage,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let label = text(language, "Answer this", "Ответить на это");
        self.bind_control(
            kit::button("answer-this", label)
                .role(Role::Insight)
                .size(Size::Small)
                .icon(Icon::Hint)
                .build(theme()),
            label,
            Ok(MeetingPanelControl::AnswerThis(question)),
            frame,
            cx,
        )
    }

    /// Buttons that float over the end of the text while they have a reason
    /// to: words are selected, or the newest ones are out of sight.
    pub(super) fn reading_tools(
        &self,
        language: MeetingLanguage,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let tool = |id: &'static str, icon: Icon, label: &'static str, control| {
            self.bind_control(
                kit::button(id, label)
                    .size(Size::Small)
                    .icon(icon)
                    .build(theme()),
                label,
                Ok(control),
                frame,
                cx,
            )
        };
        let copy = self.copy_selection_id().map(|selection| {
            let (en, ru) = if self.just_copied(Copied::Selection) {
                Copied::WORD
            } else {
                ("Copy selection", "Копировать выделенное")
            };
            tool(
                "copy-selection",
                self.copy_icon(Copied::Selection),
                text(language, en, ru),
                MeetingPanelControl::CopySelection(selection),
            )
        });
        let away = f32::from(self.scroll.max_offset().height + self.scroll.offset().y) > AWAY;
        let jump = (away
            && matches!(self.route, Route::Transcript)
            && !self.session.transcript.is_empty()
            && !self.screen_picker.is_open())
        .then(|| {
            tool(
                "jump-to-latest",
                Icon::ArrowDown,
                text(language, "Jump to latest", "К последней реплике"),
                MeetingPanelControl::JumpToLatest,
            )
        });
        (copy.is_some() || jump.is_some()).then(|| {
            div()
                .absolute()
                .right(px(TEXT))
                .bottom_0()
                .flex()
                .gap(px(space::S))
                .children(copy)
                .children(jump)
        })
    }

    /// The newest words of the call under an answer, so nobody has to choose
    /// between the two. They open the transcript.
    pub(super) fn live_line(
        &self,
        language: MeetingLanguage,
        width: Pixels,
        // Whether one more button stands at its end.
        beside: bool,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        if !self.answer_tab_selected() || self.copy_selection_id().is_some() {
            return None;
        }
        let transcript = self.spoken();
        let turn = transcript.latest()?;
        let name = speaker(turn.source?, language);
        let theme = theme();
        let p = theme.palette;
        let rem = 16. * self.text_scale();
        let gap = space::M + 2.;
        // The estimate errs on the wide side, so the line never truncates.
        let room = f32::from(width)
            - 2. * (PANEL_INSET + TEXT + space::XS)
            - 1.03 * text_width(name, rem)
            - gap
            - if beside {
                Size::Small.height().0 * rem + space::S + TEXT
            } else {
                0.
            };
        let words = tail(transcript.words(&turn.speech), room, rem);
        let spoken = format!("{name}: {words}");
        let open = text(language, "Opens the transcript", "Открывает транскрипт");
        let focus = kit::focus_look(theme, None, p.control_hover, p.ink);
        let ink = p.ink;
        let control = MeetingPanelControl::LiveLine;
        Some(
            div()
                .id("live-line")
                .relative()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(gap))
                .px(px(TEXT))
                .rounded(px(radius::SMALL))
                .text_size(type_scale::body())
                .line_height(rems(1.5))
                .text_color(rgb(p.muted))
                .child(
                    div()
                        .flex_none()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(voice(theme, turn.source)))
                        .child(name),
                )
                .child(div().flex_1().min_w_0().truncate().child(words))
                .tab_index(0)
                .cursor_pointer()
                .hovered_ink(ink)
                .focused(&focus)
                .tooltip(kit::tooltip(theme, open))
                .on_click(cx.listener(move |view, _, _, _| {
                    let _ = view.send.send(control.message());
                }))
                .when_some(frame, |line, frame| {
                    line.child(frame.meeting_panel_marker_with_state(
                        spoken,
                        control,
                        Some(open),
                        ControlState::button(),
                    ))
                }),
        )
    }
}

fn gutter_width(language: MeetingLanguage) -> f32 {
    [
        MeetingAudioSource::Microphone,
        MeetingAudioSource::SystemAudio,
    ]
    .map(|source| {
        // The name, the bars of whoever speaks now, and room before the words.
        SEMIBOLD * text_width(speaker(source, language), DEFAULT_REM) + 2. * space::S + 10.
    })
    .into_iter()
    .fold(GUTTER, f32::max)
    .round()
}

/// Three bars, like those of the voice trace, beside whoever speaks now.
fn speaking(color: u32) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(2.))
        .children([0.3125, 0.625, 0.4375].map(|height| {
            div()
                .w(px(2.))
                .h(rems(height))
                .rounded_full()
                .bg(rgb(color))
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gutter_holds_every_name() {
        assert_eq!(gutter_width(MeetingLanguage::English), GUTTER);
        let russian = gutter_width(MeetingLanguage::Russian);
        assert!((112. ..132.).contains(&russian), "{russian}");
    }
    use freely_mac_host::protocol::{
        SessionSnapshot, SessionStatus, TranscriptDetail, TranscriptLine, TranscriptTiming,
    };

    #[test]
    fn the_live_line_keeps_the_newest_whole_words() {
        let words = "The pilot went well and what happens if the upgrade fails";
        assert_eq!(tail(words, 1000., 16.), words);
        let short = tail(words, 180., 16.);
        assert!(short.starts_with('…') && short.ends_with("upgrade fails"));
        assert!(words.contains(&format!(" {}", short.trim_start_matches('…'))));
        assert!(text_width(&short, 16.) <= 180.);
        // Nothing but the ellipsis fits a word wider than the line.
        assert_eq!(tail("Donaudampfschifffahrtsgesellschaft", 60., 16.), "…");
    }

    #[test]
    fn a_heard_question_is_bound_to_its_words_and_asked_once() {
        let line = |words: &str| TranscriptLine {
            source: String::new(),
            text: words.into(),
            timing: Some(TranscriptTiming {
                source: MeetingAudioSource::SystemAudio,
                start_seconds: 3,
                detail: TranscriptDetail::Final,
            }),
            scene: None,
        };
        let mut session = SessionSnapshot {
            status: SessionStatus::Running,
            diagnostics_session_id: Some(Uuid::new_v4().to_string()),
            transcript: vec![line("Good. What would a rollback look like?")],
            ..Default::default()
        };
        let mut view = crate::view::tests::active_panel(session.clone());
        let (first, question) = view.heard_question().unwrap();
        assert_eq!(question, "What would a rollback look like?");
        session.transcript.push(line("And who pays for it?"));
        view.update_session(true, session.clone());
        let (second, question) = view.heard_question().unwrap();
        assert_eq!(question, "And who pays for it?");
        assert_ne!(first, second);
        view.note_heard(second, question);
        assert_eq!(view.heard_question(), None);
        // The same words a while later are another question.
        let mut again = line("And who pays for it?");
        again.timing.as_mut().unwrap().start_seconds = 340;
        session.transcript.push(again);
        view.update_session(true, session.clone());
        let (third, question) = view.heard_question().unwrap();
        assert_ne!(second, third);
        // It is still the same one when older lines are no longer kept.
        session.transcript.drain(..2);
        view.update_session(true, session.clone());
        assert_eq!(view.heard_question(), Some((third, question.clone())));
        view.note_heard(third, question);
        assert_eq!(view.heard_question(), None);
        // A paused meeting asks nothing.
        session.status = SessionStatus::Paused;
        session.transcript.push(line("Are we still on Monday?"));
        view.update_session(true, session);
        assert_eq!(view.heard_question(), None);
    }
}
