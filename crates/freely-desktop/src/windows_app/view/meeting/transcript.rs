//! The transcript: turns with one column for the speakers, the turn being
//! spoken now, and the newest words of the call under an answer.
use super::reading::{speaker, Transcript, Turn};
use super::{Page, Reading, TEXT};
use crate::windows_app::accessibility::Target;
use crate::windows_app::meeting_layout::{moved_by, Copied, HeardQuestion, Step, Tab};
use crate::windows_app::view::style::Style;
use crate::windows_app::LiveMeeting;
use freely_core::AudioSource;
use freely_desktop::icons::Icon;
use freely_desktop::kit::{self, Role, Size, States};
use freely_desktop::page::beside::Beside;
use freely_desktop::page::text_lines::cut;
use freely_desktop::page::{words_width, PANEL_INSET, ROW_REACH};
use freely_desktop::scene_trace;
use freely_desktop::theme::{radius, space, text};
use gpui::{
    div, prelude::*, px, rems, rgb, AnyElement, Div, Font, FontFeatures, FontWeight, SharedString,
    Stateful, Window,
};
use std::sync::Arc;

/// How far the plate of a turn reaches past the page on both sides. It stands
/// as far around its words as the rows of every other list.
const OUTSET: f32 = ROW_REACH - TEXT;
/// The column of the speakers, in points at 100%. A longer name than the
/// English ones widens it.
const COLUMN: f32 = 88.;
/// The text size, where 1 is 100%, from which the speaker stands over the
/// words instead of beside them.
const STACKED: f32 = 1.5;
/// A page as narrow as this, at 100%, stacks them as well.
const NARROW: f32 = 400.;
/// Half the space between two turns. The plate of the live turn fills it.
const TURN: f32 = 7.;
/// The least height that has room for a question and its button, or for the
/// time under a name.
const ASKING: f32 = 96.;
/// How far from the end the transcript counts as scrolled away, in points.
const AWAY: f32 = 24.;

/// Figures of one width, so a running time stays in place.
pub(in crate::windows_app::view) fn tabular(window: &Window) -> Font {
    Font {
        features: FontFeatures(Arc::new(vec![("tnum".into(), 1)])),
        ..window.text_style().font()
    }
}

/// Where a turn stands.
#[derive(Clone, Copy)]
struct Place {
    /// It is the newest one.
    last: bool,
    /// The page has room for a line or two.
    low: bool,
    /// The speaker stands over the words.
    stacked: bool,
    /// The column of the speakers, in points at 100%.
    column: f32,
}

fn voice(style: Style, source: AudioSource) -> u32 {
    let p = style.theme.palette;
    match source {
        AudioSource::LocalUser => p.accent,
        AudioSource::SystemAudio => p.voice,
    }
}

/// Where the last words begin that fit `room`, after an ellipsis. `from` says
/// how wide the text is from a byte to its end.
fn tail(words: &str, room: f32, ellipsis: f32, from: impl Fn(usize) -> f32) -> usize {
    if from(0) <= room {
        return 0;
    }
    words
        .char_indices()
        .filter(|(_, letter)| letter.is_whitespace())
        .map(|(at, letter)| at + letter.len_utf8())
        .find(|start| ellipsis + from(*start) <= room)
        .unwrap_or(words.len())
}

/// The end of `words` that fits one line of `room` points.
pub(super) fn last_words(words: &str, room: f32, size: gpui::Rems, window: &Window) -> String {
    /// More than any line of the panel holds.
    const LINE: usize = 400;
    let words = words.trim();
    let cut = words.len().saturating_sub(LINE);
    let cut = (cut..words.len())
        .find(|at| words.is_char_boundary(*at))
        .unwrap_or(0);
    let shown: SharedString = words[cut..].replace('\n', " ").into();
    let shape = |line: SharedString| {
        let run = window.text_style().to_run(line.len());
        let size = window.rem_size() * size.0;
        window.text_system().shape_line(line, size, &[run], None)
    };
    let line = shape(shown.clone());
    let ellipsis = f32::from(shape("…".into()).width);
    let start = tail(&shown, room, ellipsis, |at| {
        f32::from(line.width - line.x_for_index(at))
    });
    if start == 0 && cut == 0 {
        shown.into()
    } else {
        format!("…{}", &shown[start..])
    }
}

/// Three bars, like those of the voices on the water, beside whoever speaks
/// now.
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

impl LiveMeeting {
    /// The other side's last question, while it can be answered and was not
    /// asked yet.
    pub(in crate::windows_app) fn heard_question(&self) -> Option<(String, HeardQuestion)> {
        // The names of the speakers are not part of what is asked.
        let transcript = Transcript::new(&self.transcript, self.reads_from(), false);
        self.heard_in(&transcript)
            .map(|(_, words, question)| (words.to_owned(), question))
    }

    fn heard_in<'a>(&self, transcript: &'a Transcript) -> Option<(usize, &'a str, HeardQuestion)> {
        if !self.answers() || !self.can_request_answer() {
            return None;
        }
        transcript
            .question()
            .filter(|(.., question)| !self.view.heard(*question))
    }
}

impl Page<'_> {
    /// The words of the call. `room` is the height they have. `in_tabs` says
    /// that the row of the tabs holds a button of the page.
    pub(super) fn transcript(self, room: f32, in_tabs: bool, window: &mut Window) -> Reading {
        let style = self.style;
        let live = self.live;
        let title = style.t("Transcript", "Транскрипт");
        if let Some(excerpt) = &live.transcript_selection {
            return self.excerpt(excerpt, title, in_tabs);
        }
        let scale = self.room.scale;
        let transcript = Transcript::new(&live.transcript, live.reads_from(), style.russian());
        live.view.first_line.set(transcript.first);
        if transcript.turns.is_empty() {
            let words = self.waiting_words();
            let spoken = format!("{}. {}", words[0], words[1]);
            return Reading {
                head: None,
                body: self
                    .waiting_for_words(room, window)
                    .relative()
                    .when_some(self.frame, |page, frame| {
                        page.child(frame.marker(Target::Transcript, title.into(), Some(spoken)))
                    })
                    .into_any_element(),
                still: true,
                foot: None,
            };
        }
        let low = room < ASKING * scale;
        let stacked = scale >= STACKED || self.room.width < NARROW;
        let names = AudioSource::ALL.map(|source| {
            let name = speaker(source, style.russian());
            // The name, the bars of whoever speaks now, and room before the
            // words.
            words_width(name.into(), text::body(), window) / scale + 2. * space::S + 10.
        });
        let column = names.into_iter().fold(COLUMN, f32::max).round();
        let heard = live.heard_in(&transcript);
        let last = transcript.turns.len() - 1;
        let earlier = if live.transcript.context_limited {
            Some(style.t(
                "Earlier lines were removed to save memory",
                "Более ранние реплики удалены, чтобы сэкономить память",
            ))
        } else {
            transcript.shortened.then(|| {
                style.t(
                    "Earlier lines are kept for export",
                    "Более ранние реплики сохранены для экспорта",
                )
            })
        };
        let name = match earlier {
            Some(earlier) => format!("{title} · {earlier}"),
            None => title.to_owned(),
        };
        let said: Vec<_> = transcript.turns.iter().map(Turn::last_said).collect();
        let places = live.view.turns.clone();
        let notes = usize::from(earlier.is_some());
        let page = live.panel_scroll.clone();
        let held = live.view.held_turn(low, &page);
        let turns = div()
            .on_children_prepainted(move |bounds, window, _| {
                let bounds = bounds.into_iter().skip(notes);
                places.replace(said.iter().copied().zip(bounds).collect());
                let by = held.and_then(|held| moved_by(held, page.bounds(), &places.borrow()));
                if let Some(by) = by.filter(|by| by.abs() >= px(1.)) {
                    let at = page.offset();
                    page.set_offset(gpui::point(at.x, at.y - by));
                    window.on_next_frame(|window, _| window.refresh());
                }
            })
            .flex()
            .flex_col()
            .flex_none()
            .mx(px(-OUTSET))
            .children(earlier.map(|earlier| {
                let words = gpui::StyledText::new(earlier);
                // It stands where the words do, not where a name would.
                div()
                    .px(px(OUTSET + TEXT))
                    .py(px(TURN))
                    .when(!stacked, |line| {
                        line.pl(rems((OUTSET + TEXT + column) / 16.))
                    })
                    .text_size(text::body())
                    .text_color(rgb(style.theme.palette.muted))
                    .child(
                        div()
                            .on_children_prepainted(live.view.lines.text(words.layout()))
                            .child(words),
                    )
            }))
            .children(transcript.turns.iter().enumerate().map(|(at, turn)| {
                // A low page keeps its few lines for the words. Hint answers
                // the same question.
                let ask = heard
                    .filter(|(asked, ..)| *asked == at && !low)
                    .map(|(.., question)| self.answer_this(question));
                let place = Place {
                    last: at == last,
                    low,
                    stacked,
                    column,
                };
                self.turn(&transcript, turn, place, &name, ask, window)
            }));
        Reading {
            head: None,
            body: turns.into_any_element(),
            still: false,
            foot: None,
        }
    }

    /// A part of the transcript that stays as it was while the meeting goes
    /// on. The keyboard can select in it.
    fn excerpt(
        self,
        excerpt: &gpui::Entity<crate::windows_app::TextField>,
        title: &str,
        in_tabs: bool,
    ) -> Reading {
        let style = self.style;
        let note = style.t(
            "These lines stay as they are while you select. The meeting goes on.",
            "Эти реплики не меняются, пока вы выделяете. Встреча продолжается.",
        );
        // The note leaves the room to the words. The row of the tabs has the
        // way back in a low window, and the screen reader has the note.
        let noted = !self.room.low() || !in_tabs;
        let short = self.room.low() || self.room.width < 460.;
        let words: String = excerpt.read(self.cx).value().into();
        let name = format!("{title} · {note}");
        Reading {
            // Under the note nothing covers the words that are being selected.
            head: noted.then(|| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(space::M))
                    .px(px(TEXT))
                    .child(
                        if short {
                            cut(1, move || kit::help(style.theme, note))
                        } else {
                            kit::help(style.theme, note)
                        }
                        .flex_1()
                        .min_w_0(),
                    )
                    .children(
                        self.live
                            .can_jump_to_latest()
                            .then(|| self.jump(!short).flex_none()),
                    )
                    .into_any_element()
            }),
            body: div()
                .id("transcript-selection")
                .relative()
                .flex()
                .flex_col()
                .flex_1()
                // Two lines where the whole page scrolls.
                .min_h(rems(2. * text::reading_line().0))
                .px(px(TEXT))
                .text_size(text::reading())
                .line_height(text::reading_line())
                .text_color(rgb(style.theme.palette.ink))
                .child(excerpt.clone())
                .when_some(self.frame, |page, frame| {
                    page.child(frame.marker(Target::Transcript, name, Some(words)))
                })
                .into_any_element(),
            still: true,
            foot: None,
        }
    }

    fn turn(
        self,
        transcript: &Transcript,
        turn: &Turn,
        place: Place,
        title: &str,
        ask: Option<Stateful<Div>>,
        window: &Window,
    ) -> AnyElement {
        let style = self.style;
        let theme = style.theme;
        let p = theme.palette;
        let ink = voice(style, turn.source);
        let piece = |range: &std::ops::Range<usize>| {
            self.selectable(
                transcript.words(range).to_owned(),
                range.start,
                None,
                Vec::new(),
            )
        };
        let live = turn.live.is_some() && place.last;
        let time = if place.low && !place.stacked {
            // A line under the name would make one line of speech too tall
            // for the page, and then leave it out.
            div()
        } else if live {
            div().child(style.t("Now", "Сейчас"))
        } else {
            piece(&turn.time)
        };
        let name = div()
            .text_size(text::body())
            .line_height(rems(1.25))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(ink))
            .flex()
            .items_center()
            .gap(px(space::S))
            .child(piece(&turn.name))
            .when(live, |name| name.child(speaking(ink)));
        let time = div()
            .text_size(text::caption())
            .line_height(rems(1.125))
            .text_color(rgb(p.muted))
            .font(tabular(window))
            .child(time);
        let speaker = if place.stacked {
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
                width: rems(place.column / 16.),
                scroll: self.live.panel_scroll.clone(),
            }
            .into_any_element()
        };
        let changing = turn
            .live
            .as_ref()
            .map(|live| live.start - turn.speech.start..live.end - turn.speech.start);
        let speech = self.selectable(
            transcript.words(&turn.speech).to_owned(),
            turn.speech.start,
            changing,
            Vec::new(),
        );
        // Each segment of the turn is timed on its own.
        let speech = turn
            .scenes
            .iter()
            .fold(speech.into_any_element(), |speech, scene| {
                scene_trace::observe(speech, Some(*scene))
            });
        let quiet = turn.gap || turn.source == AudioSource::LocalUser && !live;
        let edge = if theme.contrast { 1. } else { 0. };
        // A screen reader gets the rows in sight, each with its speaker and
        // time.
        let spoken = transcript.words(&(turn.name.start..turn.speech.end));
        div()
            .relative()
            .flex()
            .flex_none()
            .when(place.stacked, |row| row.flex_col())
            // The clear edge of a settled turn keeps all words in one line,
            // the one of the tabs above.
            .when(theme.contrast, |row| row.border_1())
            .px(px(OUTSET + TEXT - edge))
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
                    .when(!place.stacked, |speech| speech.flex_1())
                    .min_w_0()
                    .gap(px(space::S))
                    // What was not heard is a note of Freely, not speech.
                    .text_size(if turn.gap {
                        text::body()
                    } else {
                        text::reading()
                    })
                    .line_height(text::reading_line())
                    .text_color(rgb(if quiet { p.muted } else { p.ink }))
                    .child(speech)
                    .children(ask.map(|ask| {
                        div()
                            .flex()
                            .on_children_prepainted(self.live.view.lines.owned())
                            .child(ask)
                    })),
            )
            .when_some(self.frame, |row, frame| {
                row.child(frame.marker(Target::Transcript, title.into(), Some(spoken.into())))
            })
            .into_any_element()
    }

    fn answer_this(self, question: HeardQuestion) -> Stateful<Div> {
        let label = self.style.t("Answer this", "Ответить на это");
        self.step(
            kit::button("answer-this", label)
                .role(Role::Insight)
                .size(Size::Small)
                .icon(Icon::Hint)
                .build(self.style.theme),
            label,
            Step::AnswerThis(question),
        )
    }

    /// Buttons that float over the end of the text while they have a reason
    /// to: words are selected, or the newest ones are out of sight.
    pub(super) fn reading_tools(self) -> Option<Div> {
        let live = self.live;
        let style = self.style;
        let copied = live.view.just_copied(Copied::Selection);
        let copy = live
            .view
            .selection
            .as_ref()
            .filter(|selection| selection.settled())
            .map(|selection| {
                let (en, ru) = if copied {
                    Copied::WORD
                } else {
                    ("Copy selection", "Копировать выделенное")
                };
                let label = style.t(en, ru);
                self.step(
                    kit::button("copy-selection", label)
                        .size(Size::Small)
                        .icon(if copied { Icon::Check } else { Icon::Copy })
                        .build(style.theme),
                    label,
                    Step::CopySelection(selection.id),
                )
            });
        let scroll = &live.panel_scroll;
        let away = f32::from(scroll.max_offset().height + scroll.offset().y) > AWAY;
        let jump = (live.tab() == Tab::Transcript
            && live.can_jump_to_latest()
            && live.transcript_selection.is_none()
            && away)
            .then(|| self.jump(true));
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

    pub(super) fn jump(self, words: bool) -> Stateful<Div> {
        let label = self.style.t("Jump to latest", "К последней реплике");
        let button = if words {
            kit::button("jump-to-latest", label).icon(Icon::ArrowDown)
        } else {
            kit::icon_button("jump-to-latest", Icon::ArrowDown)
        };
        self.command(button.size(Size::Small), Target::JumpToLatest, label, None)
    }

    /// The newest words of the call under an answer, so nobody has to choose
    /// between the two. They open the transcript.
    pub(super) fn live_line(self, window: &mut Window) -> Option<Stateful<Div>> {
        let live = self.live;
        let selected = live
            .view
            .selection
            .as_ref()
            .is_some_and(|selection| selection.settled());
        if live.tab() != Tab::Answer || selected {
            return None;
        }
        let style = self.style;
        let theme = style.theme;
        let transcript = Transcript::new(&live.transcript, None, style.russian());
        let turn = transcript.latest()?;
        let name = speaker(turn.source, style.russian());
        let gap = space::M + 2.;
        let room = f32::from(window.viewport_size().width)
            - 2. * (PANEL_INSET + TEXT + space::XS)
            - words_width(name.into(), text::body(), window)
            - gap;
        let words = last_words(transcript.words(&turn.speech), room, text::body(), window);
        let spoken = format!("{name}: {words}");
        let open = style.t("Opens the transcript", "Открывает транскрипт");
        let focus = kit::focus_look(theme, None, theme.palette.control_hover, theme.palette.ink);
        let ink = theme.palette.ink;
        let line = div()
            .id("live-line")
            .flex()
            .flex_none()
            .items_center()
            .gap(px(gap))
            .px(px(TEXT))
            .rounded(px(radius::SMALL))
            .text_size(text::body())
            .line_height(rems(1.5))
            .text_color(rgb(theme.palette.muted))
            .child(
                div()
                    .flex_none()
                    .font_weight(FontWeight::SEMIBOLD)
                    // System colours have one ink, and that of the line is
                    // another one on Highlight.
                    .when(!theme.system_colors, |name| {
                        name.text_color(rgb(voice(style, turn.source)))
                    })
                    .child(name),
            )
            .child(div().flex_1().min_w_0().truncate().child(words))
            .tab_index(0)
            .cursor_pointer()
            .hovered_ink(ink)
            .focused(&focus)
            .tooltip(kit::tooltip(theme, open));
        Some(self.step(line, &spoken, Step::OpenTranscript))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_live_line_keeps_the_newest_whole_words() {
        // Every letter is ten points wide.
        let words = "The pilot went well and what happens if the upgrade fails";
        let from = |at: usize| (words.len() - at) as f32 * 10.;
        assert_eq!(tail(words, 1000., 10., from), 0);
        let start = tail(words, 180., 10., from);
        assert_eq!(&words[start..], "the upgrade fails");
        // Nothing but the ellipsis fits a word wider than the line.
        let long = "Donaudampfschifffahrtsgesellschaft";
        assert_eq!(
            tail(long, 60., 10., |at| (long.len() - at) as f32 * 10.),
            long.len()
        );
    }
}
