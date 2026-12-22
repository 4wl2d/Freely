//! What an answer and the transcript say, apart from how the page draws them.
//! Drawn, selected, copied and spoken text share the same UTF-8 byte offsets.
use crate::windows_app::meeting_layout::{AnswerRequest, HeardQuestion};
use crate::windows_app::LiveMeeting;
use freely_app::{AnswerSlice, TranscriptSlice};
use freely_core::{
    AnswerLifecycle, AnswerState as Answer, AudioSource, QuestionState, QuestionTrigger, SegmentId,
    TranscriptFinality,
};
use freely_desktop::answer_actions;
use freely_desktop::answer_text::last_question;
use freely_desktop::meeting_export::{ordered_entries, panel_entries_from, Entry};
use freely_desktop::quick_actions;
use freely_desktop::scene_trace::TextScene;
use freely_desktop::theme::Tone;
use std::ops::Range;

fn t(russian: bool, english: &'static str, translated: &'static str) -> &'static str {
    if russian {
        translated
    } else {
        english
    }
}

/// What the page says about the current request. Only states the user can act
/// on, or should wait for, are shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::windows_app::view) enum AnswerState {
    /// The request is on its way, and nothing went wrong.
    Working(String),
    /// The answer stopped early. A new request can complete it.
    Partial(String),
    /// The conversation changed after the answer was written.
    Stale(String),
    /// No answer came, or it broke off. The page says so in its own words and
    /// adds these.
    Failed(String),
    /// The answer on screen is pinned, with what became of a newer one.
    Pinned(Behind, String),
    /// The person stopped it.
    Stopped(String),
    Note(Tone, String),
}

/// What there is behind a pinned answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::windows_app::view) enum Behind {
    Nothing,
    Answering,
    /// Words to read.
    Answer,
    Failure,
}

impl AnswerState {
    pub(in crate::windows_app::view) fn tone(&self) -> Tone {
        match self {
            Self::Working(_) | Self::Stale(_) | Self::Pinned(Behind::Answer, _) => Tone::Accent,
            Self::Partial(_) => Tone::Warning,
            Self::Failed(_) | Self::Pinned(Behind::Failure, _) => Tone::Danger,
            Self::Pinned(..) | Self::Stopped(_) => Tone::Neutral,
            Self::Note(tone, _) => *tone,
        }
    }

    pub(in crate::windows_app::view) fn label(&self) -> &str {
        match self {
            Self::Working(label)
            | Self::Partial(label)
            | Self::Stale(label)
            | Self::Failed(label)
            | Self::Pinned(_, label)
            | Self::Stopped(label)
            | Self::Note(_, label) => label,
        }
    }
}

/// The state of the answer on screen.
pub(in crate::windows_app::view) fn answer_state(
    live: &LiveMeeting,
    russian: bool,
) -> Option<AnswerState> {
    let answer = &live.answer;
    let presentation = &answer.presentation;
    if presentation.is_pinned() {
        let newer = presentation
            .new_answer_available()
            .then(|| presentation.latest_replacement())
            .flatten();
        return Some(pinned_state(answer, newer, russian));
    }
    match presentation.displayed() {
        Some(shown) => state_of(answer, shown, russian),
        // The meeting took the request and has not started on it yet.
        None => (answer.controls.stop.is_some() || live.view.pending().is_some())
            .then(|| AnswerState::Working(t(russian, THINKING.0, THINKING.1).to_owned())),
    }
}

/// A pinned answer stays while a newer request goes its way behind it.
fn pinned_state(answer: &AnswerSlice, newer: Option<&Answer>, russian: bool) -> AnswerState {
    let behind = match newer {
        None => Behind::Nothing,
        Some(newer) => match state_of(answer, newer, russian) {
            Some(AnswerState::Working(_)) => Behind::Answering,
            Some(AnswerState::Failed(_)) => Behind::Failure,
            // Stopped before it said anything.
            _ if newer.text.trim().is_empty() => Behind::Nothing,
            _ => Behind::Answer,
        },
    };
    let (en, ru) = match behind {
        Behind::Nothing => answer_actions::frozen_status(false),
        Behind::Answering => ("Pinned · Answering…", "Закреплён · Отвечаем…"),
        Behind::Answer => answer_actions::frozen_status(true),
        Behind::Failure => (
            "Pinned · The new answer didn't arrive",
            "Закреплён · Новый ответ не пришёл",
        ),
    };
    AnswerState::Pinned(behind, t(russian, en, ru).to_owned())
}

const THINKING: (&str, &str) = ("Thinking…", "Думаем над ответом…");

/// The lifecycle says what a person needs to know. The status of the newest
/// request adds why, where the meeting reports it: a meeting that runs in its
/// own process keeps that word to itself.
fn state_of(slice: &AnswerSlice, answer: &Answer, russian: bool) -> Option<AnswerState> {
    let tr = |en, ru| t(russian, en, ru).to_owned();
    let written = !answer.text.trim().is_empty();
    let status = slice.diagnostics.status.as_str();
    match answer.lifecycle {
        AnswerLifecycle::Waiting | AnswerLifecycle::Streaming => {
            Some(AnswerState::Working(match (retry(status), status) {
                (Some((attempt, seconds)), _) if russian => {
                    format!("Повтор ({attempt}) через {seconds} с…")
                }
                (Some((attempt, seconds)), _) => format!("Retrying ({attempt}) in {seconds} s…"),
                (_, "Capturing selected screen") => tr("Capturing the screen…", "Снимаем экран…"),
                // A correction is news only to someone who had words to read.
                (_, "Selected conversation was corrected · answering again") if written => tr(
                    "The transcript was corrected, answering again…",
                    "Транскрипт исправлен, отвечаем заново…",
                ),
                _ if written => tr("Writing…", "Пишем ответ…"),
                _ => tr(THINKING.0, THINKING.1),
            }))
        }
        AnswerLifecycle::Failed => {
            let words = answer
                .error
                .as_ref()
                .map_or(status, |error| error.user_action.as_str());
            Some(AnswerState::Failed(answer_actions::failure_text(
                words, russian,
            )))
        }
        AnswerLifecycle::Cancelled => match status {
            "Screen selection changed. Choose a source again." => Some(AnswerState::Note(
                Tone::Warning,
                tr(
                    "The screen selection changed. Choose a source again.",
                    "Выбор экрана изменился. Выберите источник ещё раз.",
                ),
            )),
            "Visual request cancelled" => Some(AnswerState::Note(
                Tone::Neutral,
                tr("Screen request cancelled", "Запрос с экраном отменён"),
            )),
            // Stopped before the first word, so there is nothing to speak of.
            _ => written.then(|| AnswerState::Stopped(tr("Stopped", "Остановлено"))),
        },
        // These words are about an answer that is on screen.
        _ if !written => None,
        AnswerLifecycle::Completed | AnswerLifecycle::Interrupted => match status {
            "Context changed · request an updated answer" => Some(AnswerState::Stale(tr(
                "The conversation changed since this answer",
                "После этого ответа разговор изменился",
            ))),
            "Selected conversation was corrected · request an updated answer" => {
                Some(AnswerState::Stale(tr(
                    "The transcript behind this answer was corrected",
                    "Транскрипт, на котором основан ответ, исправлен",
                )))
            }
            _ if answer.lifecycle == AnswerLifecycle::Completed => None,
            "Output limit reached · partial answer" => Some(AnswerState::Partial(tr(
                "Length limit reached · partial answer",
                "Достигнут предел длины · ответ неполный",
            ))),
            _ => Some(AnswerState::Partial(tr(
                "Interrupted · partial answer",
                "Прервано · ответ неполный",
            ))),
        },
    }
}

/// The attempt and the seconds of "Retry 2 in 5s".
fn retry(status: &str) -> Option<(&str, &str)> {
    status
        .strip_prefix("Retry ")?
        .strip_suffix('s')?
        .split_once(" in ")
}

/// The heading over a failed answer, of which a part may be `kept`.
pub(in crate::windows_app::view) fn failure_title(kept: bool, russian: bool) -> &'static str {
    if kept {
        t(russian, "The answer broke off", "Ответ оборвался")
    } else {
        t(russian, "The answer didn't arrive", "Ответ не пришёл")
    }
}

/// Who asked and what, for the line above an answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::windows_app::view) struct Asked {
    /// Nobody asked a command: it is named instead.
    pub(in crate::windows_app::view) who: Option<&'static str>,
    pub(in crate::windows_app::view) what: String,
}

impl Asked {
    /// A request of this window. `heard` says that the other side asked it.
    pub(in crate::windows_app::view) fn new(
        request: &AnswerRequest,
        heard: bool,
        russian: bool,
    ) -> Self {
        let named = |what: &str| Self {
            who: None,
            what: what.to_owned(),
        };
        match request {
            AnswerRequest::Question(question) | AnswerRequest::Screen(question) => {
                let who = if heard {
                    AudioSource::SystemAudio
                } else {
                    AudioSource::LocalUser
                };
                Self::question(who, question, russian)
            }
            AnswerRequest::Quick(action) => {
                let (en, ru) = quick_actions::control(*action).label;
                named(t(russian, en, ru))
            }
            AnswerRequest::Detailed => named(t(russian, "More detail", "Подробнее")),
        }
    }

    /// An answer this window did not ask for. The meeting heard a question and
    /// knows who asked it; anything else is a suggestion of its own.
    pub(in crate::windows_app::view) fn heard(question: &QuestionState, russian: bool) -> Self {
        let spoken = matches!(
            question.trigger_reason,
            QuestionTrigger::Interrogative
                | QuestionTrigger::Imperative
                | QuestionTrigger::FollowUp
        );
        match question.source.filter(|_| spoken) {
            Some(source) if !question.text.trim().is_empty() => {
                Self::question(source, &question.text, russian)
            }
            _ => Self::suggested(russian),
        }
    }

    pub(in crate::windows_app::view) fn suggested(russian: bool) -> Self {
        Self {
            who: None,
            what: t(russian, "Suggested answer", "Предложенный ответ").to_owned(),
        }
    }

    fn question(who: AudioSource, words: &str, russian: bool) -> Self {
        Self {
            who: Some(match who {
                AudioSource::SystemAudio => t(russian, "Others asked", "Собеседники спросили"),
                AudioSource::LocalUser => t(russian, "You asked", "Вы спросили"),
            }),
            what: words.trim().lines().next().unwrap_or_default().to_owned(),
        }
    }

    pub(in crate::windows_app::view) fn spoken(&self) -> String {
        match self.who {
            Some(who) => format!("{who}: {}", self.what),
            None => self.what.clone(),
        }
    }
}

/// A paragraph of one speaker, or a note that a stretch was not heard.
#[derive(Clone, PartialEq)]
pub(super) struct Turn {
    pub(super) source: AudioSource,
    /// Bytes of the speaker's name in the transcript's text.
    pub(super) name: Range<usize>,
    /// Bytes of the time after the name.
    pub(super) time: Range<usize>,
    /// What was said. For a gap, how much was not heard.
    pub(super) speech: Range<usize>,
    /// The end of `speech` that the recogniser may still change.
    pub(super) live: Option<Range<usize>>,
    pub(super) gap: bool,
    pub(super) scenes: Vec<TextScene>,
    /// Where each segment of the speech begins.
    said: Vec<(usize, SegmentId)>,
}

impl Turn {
    pub(super) fn last_said(&self) -> Option<SegmentId> {
        self.said.last().map(|(_, id)| *id)
    }
}

/// The transcript as one text and its turns.
#[derive(Clone, Default, PartialEq)]
pub(super) struct Transcript {
    pub(super) text: String,
    pub(super) turns: Vec<Turn>,
    /// Older lines are not shown here.
    pub(super) shortened: bool,
    /// When the first line begins.
    pub(super) first: Option<f64>,
}

/// One person speaking on and on gets a new time after this many bytes, so a
/// long story still shows when each part of it was said.
const LONG_TURN: usize = 420;

impl Transcript {
    /// Joins the recogniser's segments into turns. Every offset comes from the
    /// exact text that the clipboard and a screen reader receive. `first` is
    /// the line that someone who reads further up goes on from.
    pub(in crate::windows_app::view) fn new(
        slice: &TranscriptSlice,
        first: Option<f64>,
        russian: bool,
    ) -> Self {
        let mut transcript = Self::default();
        let mut shown = 0;
        for entry in panel_entries_from(slice, first) {
            transcript.first.get_or_insert(entry.start());
            transcript.push(&entry, russian);
            shown += 1;
        }
        transcript.shortened = shown < slice.segments.len() + slice.gaps.len();
        transcript
    }

    /// Everything that is kept, for selecting in it.
    pub(super) fn whole(slice: &TranscriptSlice, russian: bool) -> Self {
        let mut transcript = Self::default();
        for entry in ordered_entries(&slice.segments, &slice.gaps) {
            transcript.push(&entry, russian);
        }
        transcript
    }

    /// Where the words of `segment` end, with those said in the same turn, or
    /// where the whole text does.
    pub(super) fn turn_end(&self, segment: Option<SegmentId>) -> usize {
        let holds = |turn: &&Turn| turn.said.iter().any(|(_, said)| Some(*said) == segment);
        self.turns
            .iter()
            .find(holds)
            .map_or(self.text.len(), |turn| turn.speech.end)
    }

    /// The names of the speakers in the text.
    pub(super) fn names(&self) -> Vec<(Range<usize>, AudioSource)> {
        let name = |turn: &Turn| (turn.name.clone(), turn.source);
        self.turns.iter().map(name).collect()
    }

    fn push(&mut self, entry: &Entry<'_>, russian: bool) {
        let (source, words, gap) = match entry {
            Entry::Speech(segment) => (segment.source, segment.text.trim().to_owned(), false),
            Entry::Gap(gap) => (gap.source, not_heard(gap.dropped_duration(), russian), true),
        };
        let continues = self.turns.last().is_some_and(|turn| {
            !gap && !turn.gap && turn.source == source && turn.speech.len() < LONG_TURN
        });
        if !continues {
            if !self.text.is_empty() {
                self.text.push_str("\n\n");
            }
            let name = self.append(speaker(source, russian));
            self.text.push_str(" · ");
            let time = self.append(&clock(entry.start()));
            self.text.push('\n');
            let at = self.text.len();
            self.turns.push(Turn {
                source,
                name,
                time,
                speech: at..at,
                live: None,
                gap,
                scenes: Vec::new(),
                said: Vec::new(),
            });
        } else if !words.is_empty() {
            self.text.push(' ');
        }
        let words = self.append(&words);
        let Some(turn) = self.turns.last_mut() else {
            return;
        };
        turn.speech.end = words.end;
        if let Entry::Speech(segment) = entry {
            let settled = segment.finality == TranscriptFinality::Final;
            if !settled && !words.is_empty() {
                let start = turn.live.take().map_or(words.start, |live| live.start);
                turn.live = Some(start..words.end);
            }
            turn.said.push((words.start, segment.id));
            if !words.is_empty() {
                turn.scenes.push(TextScene::Transcript {
                    segment_id: segment.id.raw_value(),
                    revision: segment.revision,
                    final_text: settled,
                });
            }
        }
    }

    fn append(&mut self, words: &str) -> Range<usize> {
        let start = self.text.len();
        self.text.push_str(words);
        start..self.text.len()
    }

    pub(super) fn words(&self, range: &Range<usize>) -> &str {
        &self.text[range.clone()]
    }

    /// The newest words of the call and who says them.
    pub(super) fn latest(&self) -> Option<&Turn> {
        self.turns
            .iter()
            .rev()
            .find(|turn| !turn.gap && !turn.speech.is_empty())
    }

    /// The last question from the other side: its turn, its words and which
    /// one it is. A question that is still being spoken waits until its words
    /// settle.
    pub(super) fn question(&self) -> Option<(usize, &str, HeardQuestion)> {
        self.turns.iter().enumerate().rev().find_map(|(at, turn)| {
            if turn.gap || turn.source != AudioSource::SystemAudio {
                return None;
            }
            let end = turn
                .live
                .as_ref()
                .map_or(turn.speech.end, |live| live.start);
            let words = &self.text[turn.speech.start..end];
            let question = last_question(words)?;
            let end = turn.speech.start + words.rfind('?')? + 1;
            let (start, segment) = *turn.said.iter().rev().find(|(start, _)| *start < end)?;
            Some((
                at,
                question,
                HeardQuestion {
                    segment,
                    end: end - start,
                },
            ))
        })
    }
}

pub(super) fn speaker(source: AudioSource, russian: bool) -> &'static str {
    match source {
        AudioSource::LocalUser => t(russian, "You", "Вы"),
        AudioSource::SystemAudio => t(russian, "Others", "Собеседники"),
    }
}

/// A time of the meeting: 01:05, or 1:02:05 in a long one.
pub(in crate::windows_app) fn clock(seconds: f64) -> String {
    let seconds = seconds.max(0.) as u64;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

/// How much of a voice never arrived, in the place of its words.
fn not_heard(lost: f64, russian: bool) -> String {
    match (lost.max(0.).round() as u64, russian) {
        (0, _) => t(
            russian,
            "Less than a second was not heard",
            "Меньше секунды не было слышно",
        )
        .to_owned(),
        (1, false) => "1 second was not heard".to_owned(),
        (seconds, false) => format!("{seconds} seconds were not heard"),
        (seconds, true) => format!("{seconds} с не было слышно"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_app::QuickAction;
    use freely_core::{
        AppError, AppErrorCategory, AppErrorDomain, AudioDiscontinuity, DiscontinuityCause,
        GenerationId, GenerationIdentity, SessionEpoch, SourceEpoch, TranscriptSegment,
    };
    use std::sync::Arc;
    use AudioSource::{LocalUser, SystemAudio};

    fn said(source: AudioSource, start: f64, words: &str) -> TranscriptSegment {
        TranscriptSegment {
            id: SegmentId::new(),
            source,
            stream_epoch: SourceEpoch::new(1),
            sequence: start as u64,
            start_time: start,
            end_time: start + 1.,
            text: words.into(),
            confidence: None,
            finality: TranscriptFinality::Final,
            revision: 1,
        }
    }

    fn interim(segment: TranscriptSegment) -> TranscriptSegment {
        TranscriptSegment {
            finality: TranscriptFinality::Partial,
            ..segment
        }
    }

    fn call(segments: &[TranscriptSegment]) -> TranscriptSlice {
        TranscriptSlice {
            segments: Arc::new(segments.to_vec()),
            ..Default::default()
        }
    }

    #[test]
    fn selecting_shows_everything_as_the_transcript_does_and_starts_where_one_read() {
        let lines: Vec<_> = (0..40)
            .map(|at| {
                let source = if at % 2 == 0 { SystemAudio } else { LocalUser };
                said(source, f64::from(at) * 5., &format!("Line {at}."))
            })
            .collect();
        let slice = call(&lines);
        let whole = Transcript::whole(&slice, false);
        // Without a heading of the saved file, and with older lines than the
        // page draws.
        assert!(whole
            .text
            .starts_with("Others · 00:00\nLine 0.\n\nYou · 00:05\n"));
        assert!(!Transcript::new(&slice, None, false)
            .text
            .contains("Line 0."));
        assert_eq!(whole.turn_end(None), whole.text.len());
        let end = whole.turn_end(Some(lines[7].id));
        assert!(whole.text[..end].ends_with("Line 7."));
        // A line that is gone meanwhile leaves the newest ones in sight.
        assert_eq!(whole.turn_end(Some(SegmentId::new())), whole.text.len());
        let names = whole.names();
        assert_eq!(names.len(), 40);
        assert_eq!(&whole.text[names[1].0.clone()], "You");
        assert_eq!(names[1].1, LocalUser);
    }

    #[test]
    fn new_speech_never_moves_the_lines_someone_reads_further_up() {
        let lines: Vec<_> = (0..600)
            .map(|at| {
                let source = if at % 2 == 0 { SystemAudio } else { LocalUser };
                said(source, f64::from(at) * 5., &format!("Line {at}."))
            })
            .collect();
        let shown = Transcript::new(&call(&lines[..30]), None, false);
        assert!(shown.text.contains("Line 6.") && !shown.text.contains("Line 5."));
        // One more line comes while they read: it is added to the end.
        let next = call(&lines[..31]);
        let held = Transcript::new(&next, shown.first, false);
        assert_eq!(held.turns[0].last_said(), Some(lines[6].id));
        assert_eq!(held.first, shown.first);
        assert!(held.text.starts_with(&shown.text) && held.text.ends_with("Line 30."));
        assert!(held.shortened);
        // At the end of the transcript the oldest one makes room for it.
        let follows = Transcript::new(&next, None, false);
        assert_eq!(follows.turns[0].last_said(), Some(lines[7].id));
        assert_eq!(follows.turns.len(), shown.turns.len());
        // A gap that was the first thing on screen holds the place as well.
        let mut slice = call(&lines[..30]);
        slice.gaps.push(AudioDiscontinuity {
            source: SystemAudio,
            stream_epoch: SourceEpoch::new(1),
            start_time: 34.,
            end_time: 35.,
            cause: DiscontinuityCause::Overflow,
            lost_duration: None,
        });
        let first = Transcript::new(&slice, None, false).first;
        assert_eq!(first, Some(34.));
        slice.segments = Arc::new(lines[..35].to_vec());
        assert!(Transcript::new(&slice, first, false).turns[0].gap);
        // The page draws all of them, so their number has an end.
        let long = Transcript::new(&call(&lines), shown.first, false);
        assert_eq!(long.turns.len(), 400);
        assert!(long.text.ends_with("Line 599."));
        // A short one shows everything and says so.
        let all = Transcript::new(&call(&lines[..26]), Some(0.), false);
        assert_eq!((all.turns.len(), all.shortened), (26, false));
    }

    /// An answer with these words that ended this way.
    fn answer(words: &str, end: AnswerLifecycle, error: Option<&str>) -> AnswerSlice {
        let question = QuestionState::manual("Why?");
        let identity = GenerationIdentity {
            session_epoch: SessionEpoch::new(1),
            generation_id: GenerationId::new(),
            question_id: question.id,
            question_revision: question.revision,
        };
        let mut slice = AnswerSlice::default();
        slice.presentation.begin(identity, question);
        slice.presentation.append(words, identity);
        if !matches!(end, AnswerLifecycle::Waiting | AnswerLifecycle::Streaming) {
            let error = error.map(|words| {
                AppError::new(
                    AppErrorDomain::Network,
                    AppErrorCategory::Interrupted,
                    words,
                    "test",
                )
            });
            slice.presentation.finish(identity, end, None, error);
        }
        slice
    }

    fn state(slice: &AnswerSlice, russian: bool) -> Option<AnswerState> {
        state_of(slice, slice.presentation.displayed().unwrap(), russian)
    }

    #[test]
    fn an_answer_says_only_what_a_person_can_wait_for_or_act_on() {
        let waiting = answer("", AnswerLifecycle::Waiting, None);
        assert_eq!(
            state(&waiting, false),
            Some(AnswerState::Working("Thinking…".into()))
        );
        let writing = answer("The first", AnswerLifecycle::Streaming, None);
        assert_eq!(
            state(&writing, true),
            Some(AnswerState::Working("Пишем ответ…".into()))
        );
        let mut again = writing.clone();
        again.diagnostics.status = "Retry 2 in 5s".into();
        assert_eq!(
            state(&again, false),
            Some(AnswerState::Working("Retrying (2) in 5 s…".into()))
        );
        // A whole answer says nothing, and one without a word leaves nothing
        // to speak of.
        let whole = answer("Because.", AnswerLifecycle::Completed, None);
        assert_eq!(state(&whole, false), None);
        let stopped = answer("", AnswerLifecycle::Cancelled, None);
        assert_eq!(state(&stopped, false), None);
        let stopped = answer("The first", AnswerLifecycle::Cancelled, None);
        assert_eq!(
            state(&stopped, false),
            Some(AnswerState::Stopped("Stopped".into()))
        );
        let mut stale = whole.clone();
        stale.diagnostics.status = "Context changed · request an updated answer".into();
        assert!(matches!(state(&stale, false), Some(AnswerState::Stale(_))));
        let short = answer("The first", AnswerLifecycle::Interrupted, None);
        assert!(matches!(
            state(&short, false),
            Some(AnswerState::Partial(_))
        ));
    }

    #[test]
    fn a_failure_explains_itself_in_both_languages() {
        let (english, russian) = freely_llm::AnswerFailure::BrokeOff.words();
        let failed = answer("", AnswerLifecycle::Failed, Some(english));
        for (words, in_russian) in [(english, false), (russian, true)] {
            assert_eq!(
                state(&failed, in_russian),
                Some(AnswerState::Failed(words.into()))
            );
        }
        assert_eq!(failure_title(false, false), "The answer didn't arrive");
        assert_eq!(failure_title(true, true), "Ответ оборвался");
    }

    #[test]
    fn a_pinned_answer_says_what_waits_behind_it() {
        let slice = answer("Because.", AnswerLifecycle::Completed, None);
        let behind = |newer: Option<&AnswerSlice>| {
            let newer = newer.and_then(|newer| newer.presentation.displayed());
            match pinned_state(&slice, newer, false) {
                AnswerState::Pinned(behind, _) => behind,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(behind(None), Behind::Nothing);
        for (words, end, waits) in [
            ("", AnswerLifecycle::Waiting, Behind::Answering),
            ("Then", AnswerLifecycle::Streaming, Behind::Answering),
            ("Then.", AnswerLifecycle::Completed, Behind::Answer),
            ("Th", AnswerLifecycle::Cancelled, Behind::Answer),
            ("", AnswerLifecycle::Cancelled, Behind::Nothing),
            ("", AnswerLifecycle::Failed, Behind::Failure),
        ] {
            let newer = answer(words, end, None);
            assert_eq!(behind(Some(&newer)), waits, "{words:?} {end:?}");
        }
    }

    #[test]
    fn segments_of_one_speaker_join_into_a_turn_with_exact_offsets() {
        let mut slice = call(&[
            said(SystemAudio, 5., "Добрый день."),
            said(SystemAudio, 7., "👍🏿 Начнём?"),
            said(SystemAudio, 12., "Да."),
            said(LocalUser, 14., "Мы готовы,"),
            interim(said(LocalUser, 15., "но сначала")),
            interim(said(LocalUser, 16., "вопрос")),
        ]);
        slice.gaps.push(AudioDiscontinuity {
            source: SystemAudio,
            stream_epoch: SourceEpoch::new(1),
            start_time: 9.,
            end_time: 11.,
            cause: DiscontinuityCause::Overflow,
            lost_duration: Some(1.7),
        });
        let read = Transcript::new(&slice, None, true);
        assert_eq!(
            read.text,
            "Собеседники · 00:05\nДобрый день. 👍🏿 Начнём?\n\n\
             Собеседники · 00:09\n2 с не было слышно\n\n\
             Собеседники · 00:12\nДа.\n\n\
             Вы · 00:14\nМы готовы, но сначала вопрос"
        );
        let turns: Vec<_> = read
            .turns
            .iter()
            .map(|turn| {
                [&turn.name, &turn.time, &turn.speech].map(|range| read.words(range).to_owned())
            })
            .collect();
        assert_eq!(
            turns[0],
            ["Собеседники", "00:05", "Добрый день. 👍🏿 Начнём?"]
        );
        assert_eq!(turns[3], ["Вы", "00:14", "Мы готовы, но сначала вопрос"]);
        assert!(read.turns[1].gap);
        // Only the words that may still change are marked.
        let live = read.turns[3].live.clone().unwrap();
        assert_eq!(read.words(&live), "но сначала вопрос");
        assert!(read.latest() == read.turns.last());
    }

    #[test]
    fn a_long_story_gets_a_new_time_and_long_meetings_show_hours() {
        let story = "word ".repeat(100);
        let slice = call(&[
            said(SystemAudio, 1., &story),
            said(SystemAudio, 3_725., "And then it ended."),
        ]);
        let read = Transcript::new(&slice, None, false);
        assert_eq!(read.turns.len(), 2);
        assert_eq!(read.words(&read.turns[1].time), "1:02:05");
        assert_eq!(clock(65.), "01:05");
        assert_eq!(clock(-1.), "00:00");
    }

    #[test]
    fn a_gap_says_how_much_was_missed() {
        assert_eq!(not_heard(0.4, false), "Less than a second was not heard");
        assert_eq!(not_heard(0.9, false), "1 second was not heard");
        assert_eq!(not_heard(9.4, false), "9 seconds were not heard");
    }

    #[test]
    fn the_latest_settled_question_from_others_is_offered() {
        let read = |segments: &[TranscriptSegment]| {
            Transcript::new(&call(segments), None, false)
                .question()
                .map(|(turn, words, question)| (turn, words.to_owned(), question.segment))
        };
        let asked = said(
            SystemAudio,
            3.,
            "The pilot went well. What would version 2.5 cost?",
        );
        let cost = Some((0, "What would version 2.5 cost?".to_owned(), asked.id));
        assert_eq!(read(std::slice::from_ref(&asked)), cost);
        // Your own question is not theirs, and words still being spoken are
        // not a question yet.
        let own = said(LocalUser, 6., "Do you want all twelve teams?");
        assert_eq!(read(&[asked.clone(), own]), cost);
        let next = interim(said(SystemAudio, 5., "And who pays?"));
        assert_eq!(read(&[asked, next]), cost);
        // A tag at the end brings the sentence it is about.
        let tag = said(SystemAudio, 3., "Hello. We keep the old one, right? Right?");
        assert_eq!(
            read(std::slice::from_ref(&tag)).map(|(_, words, _)| words),
            Some("We keep the old one, right? Right?".to_owned())
        );
        for nothing in ["No questions.", "?"] {
            assert_eq!(read(&[said(SystemAudio, 3., nothing)]), None);
        }
    }

    #[test]
    fn the_line_above_an_answer_names_who_asked_what() {
        let question = AnswerRequest::Question("What is the budget?\nAnd the date?".into());
        let spoken = |request, heard, russian| Asked::new(request, heard, russian).spoken();
        assert_eq!(
            spoken(&question, false, false),
            "You asked: What is the budget?"
        );
        assert_eq!(
            spoken(&question, true, true),
            "Собеседники спросили: What is the budget?"
        );
        assert_eq!(
            spoken(&AnswerRequest::Quick(QuickAction::Say), false, true),
            "Что сказать"
        );
        // An answer that started by itself names the question it heard.
        let mut heard = QuestionState::manual("Who pays?");
        assert_eq!(Asked::heard(&heard, false).spoken(), "Suggested answer");
        heard.trigger_reason = QuestionTrigger::Interrogative;
        heard.source = Some(SystemAudio);
        assert_eq!(
            Asked::heard(&heard, false).spoken(),
            "Others asked: Who pays?"
        );
    }
}
