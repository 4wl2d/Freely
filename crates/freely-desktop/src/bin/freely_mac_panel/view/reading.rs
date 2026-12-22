//! What an answer and the transcript say, apart from how the page draws them.
//! Drawn, selected, copied and spoken text share the same UTF-8 byte offsets.
use super::audio::meeting_timer;
use super::session::{session_problem, AnswerRequest, SessionProblem};
use crate::view::text;
use freely_desktop::answer_text::last_question;
use freely_desktop::quick_actions;
use freely_desktop::scene_trace::TextScene;
use freely_desktop::theme::Tone;
use freely_mac_host::protocol::{
    MeetingAudioSource, MeetingLanguage, SessionSnapshot, TranscriptDetail, TranscriptLine,
};
use std::ops::Range;
use uuid::Uuid;

/// What the page says about the current request. Only states the
/// user can act on, or should wait for, are shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum AnswerState {
    /// The request is on its way, and nothing went wrong.
    Working(String),
    /// The answer stopped early. A new request can complete it.
    Partial(String),
    /// The conversation changed after the answer was written.
    Stale(String),
    /// No answer came, or it broke off. The page says so in its own words
    /// and adds these.
    Failed(String),
    /// The answer on screen is pinned, with what became of a newer one.
    Pinned(Behind, String),
    Note(Tone, String),
}

/// What there is behind a pinned answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Behind {
    Nothing,
    Answering,
    /// Words to read.
    Answer,
    Failure,
}

impl AnswerState {
    pub(super) fn tone(&self) -> Tone {
        match self {
            Self::Working(_) => Tone::Accent,
            Self::Partial(_) => Tone::Warning,
            Self::Stale(_) => Tone::Accent,
            Self::Failed(_) | Self::Pinned(Behind::Failure, _) => Tone::Danger,
            Self::Pinned(Behind::Answer, _) => Tone::Accent,
            Self::Pinned(..) => Tone::Neutral,
            Self::Note(tone, _) => *tone,
        }
    }

    pub(super) fn label(&self) -> &str {
        match self {
            Self::Working(label)
            | Self::Partial(label)
            | Self::Stale(label)
            | Self::Failed(label)
            | Self::Pinned(_, label)
            | Self::Note(_, label) => label,
        }
    }
}

/// The status of an answer that the person stopped.
pub(super) const STOPPED: &str = "Cancelled";

/// Statuses that ask for an updated answer.
pub(super) fn asks_for_update(status: &str) -> bool {
    matches!(
        status,
        "Interrupted · partial answer"
            | "Output limit reached · partial answer"
            | "Context changed · request an updated answer"
            | "Selected conversation was corrected · request an updated answer"
    )
}

/// The state of the answer on screen.
pub(super) fn answer_state(
    session: &SessionSnapshot,
    language: MeetingLanguage,
) -> Option<AnswerState> {
    if session.answer_controls.frozen {
        Some(pinned_state(session, language))
    } else {
        newest_state(session, language)
    }
}

/// A pinned answer stays while a newer request goes its way behind it. The
/// host announces that one before it has any words.
fn pinned_state(session: &SessionSnapshot, language: MeetingLanguage) -> AnswerState {
    let behind = match newest_state(session, language) {
        _ if !session.answer_controls.new_answer_available => Behind::Nothing,
        Some(AnswerState::Working(_)) => Behind::Answering,
        Some(AnswerState::Failed(_)) => Behind::Failure,
        // Stopped before it said anything.
        Some(AnswerState::Note(..)) => Behind::Nothing,
        _ => Behind::Answer,
    };
    let (en, ru) = match behind {
        Behind::Nothing => freely_desktop::answer_actions::frozen_status(false),
        Behind::Answering => ("Pinned · Answering…", "Закреплён · Отвечаем…"),
        Behind::Answer => freely_desktop::answer_actions::frozen_status(true),
        Behind::Failure => (
            "Pinned · The new answer didn't arrive",
            "Закреплён · Новый ответ не пришёл",
        ),
    };
    AnswerState::Pinned(behind, text(language, en, ru).to_owned())
}

/// Localize the host's generation status for display. The wire keeps the
/// English words; internal states and completion show nothing. The status
/// follows the newest request, also behind a pinned answer.
pub(super) fn newest_state(
    session: &SessionSnapshot,
    language: MeetingLanguage,
) -> Option<AnswerState> {
    let tr = |english: &str, russian: &str| {
        match language {
            MeetingLanguage::English => english,
            MeetingLanguage::Russian => russian,
        }
        .to_owned()
    };
    if let Some(SessionProblem::Answer(error)) = session_problem(session) {
        return Some(AnswerState::Failed(
            freely_desktop::answer_actions::failure_text(
                error,
                language == MeetingLanguage::Russian,
            ),
        ));
    }
    let status = answer_status(session)?;
    if asks_for_update(status) && session.answer.trim().is_empty() {
        // These words are about an answer, and none is on screen.
        return None;
    }
    if let Some((attempt, seconds)) = status
        .strip_prefix("Retry ")
        .and_then(|rest| rest.strip_suffix('s'))
        .and_then(|rest| rest.split_once(" in "))
    {
        return Some(AnswerState::Working(match language {
            MeetingLanguage::English => format!("Retrying ({attempt}) in {seconds} s…"),
            MeetingLanguage::Russian => format!("Повтор ({attempt}) через {seconds} с…"),
        }));
    }
    Some(match status {
        "Completed" | "Speculation discarded" | "Speculative answer buffered" | "Session ended" => {
            return None
        }
        "Selected conversation was corrected · answering again"
            if session.answer.trim().is_empty() =>
        {
            AnswerState::Working(tr("Thinking…", "Думаем над ответом…"))
        }
        "Selected conversation was corrected · answering again" => AnswerState::Working(tr(
            "The transcript was corrected, answering again…",
            "Транскрипт исправлен, отвечаем заново…",
        )),
        // The host gathers the context first and then waits for the service.
        // A person waits either way, so both read the same. A correction of
        // the transcript is news only to someone who had words to read.
        "Preparing context" | "Waiting for response" => {
            AnswerState::Working(tr("Thinking…", "Думаем над ответом…"))
        }
        "Streaming" => AnswerState::Working(tr("Writing…", "Пишем ответ…")),
        "Capturing selected screen" => {
            AnswerState::Working(tr("Capturing the screen…", "Снимаем экран…"))
        }
        "Interrupted · partial answer" => AnswerState::Partial(tr(
            "Interrupted · partial answer",
            "Прервано · ответ неполный",
        )),
        "Output limit reached · partial answer" => AnswerState::Partial(tr(
            "Length limit reached · partial answer",
            "Достигнут предел длины · ответ неполный",
        )),
        "Context changed · request an updated answer" => AnswerState::Stale(tr(
            "The conversation changed since this answer",
            "После этого ответа разговор изменился",
        )),
        "Selected conversation was corrected · request an updated answer" => {
            AnswerState::Stale(tr(
                "The transcript behind this answer was corrected",
                "Транскрипт, на котором основан ответ, исправлен",
            ))
        }
        // Stopped before the first word, so there is nothing to speak of.
        STOPPED if session.answer.trim().is_empty() => return None,
        STOPPED => AnswerState::Note(Tone::Neutral, tr("Stopped", "Остановлено")),
        "Visual request cancelled" => AnswerState::Note(
            Tone::Neutral,
            tr("Screen request cancelled", "Запрос с экраном отменён"),
        ),
        "Screen selection changed. Choose a source again." => AnswerState::Note(
            Tone::Warning,
            tr(
                "The screen selection changed. Choose a source again.",
                "Выбор экрана изменился. Выберите источник ещё раз.",
            ),
        ),
        // Every other status is a failure the host reports only through the
        // generation status, also while a stopped side of the call takes the
        // session's one place for an error.
        other => AnswerState::Failed(freely_desktop::answer_actions::failure_text(
            other,
            language == MeetingLanguage::Russian,
        )),
    })
}

/// The heading over a failed answer, of which a part may be `kept`.
pub(super) fn failure_title(kept: bool, language: MeetingLanguage) -> &'static str {
    if kept {
        text(language, "The answer broke off", "Ответ оборвался")
    } else {
        text(language, "The answer didn't arrive", "Ответ не пришёл")
    }
}

/// Who asked and what, for the line above an answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Asked {
    /// Nobody asked a command: it is named instead.
    pub(super) who: Option<&'static str>,
    pub(super) what: String,
}

impl Asked {
    /// `heard` says that the other side asked this question.
    pub(super) fn new(request: &AnswerRequest, heard: bool, language: MeetingLanguage) -> Self {
        let tr = |english, russian| text(language, english, russian);
        let named = |what: &str| Self {
            who: None,
            what: what.to_owned(),
        };
        match request {
            AnswerRequest::Question(question) | AnswerRequest::Screen(question) => Self {
                who: Some(if heard {
                    tr("Others asked", "Собеседники спросили")
                } else {
                    tr("You asked", "Вы спросили")
                }),
                what: question.lines().next().unwrap_or_default().to_owned(),
            },
            AnswerRequest::Quick(action) => {
                let (en, ru) = quick_actions::control(*action).label;
                named(tr(en, ru))
            }
            AnswerRequest::Detailed => named(tr("More detail", "Подробнее")),
        }
    }

    pub(super) fn spoken(&self) -> String {
        match self.who {
            Some(who) => format!("{who}: {}", self.what),
            None => self.what.clone(),
        }
    }
}

/// A paragraph of one speaker, or a note that a stretch was not heard.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Turn {
    pub(super) source: Option<MeetingAudioSource>,
    /// Bytes of the speaker's name in the transcript's text.
    pub(super) name: Range<usize>,
    /// Bytes of the time after the name. Empty when no time is known.
    pub(super) time: Range<usize>,
    /// What was said. For a gap, how much was not heard.
    pub(super) speech: Range<usize>,
    /// The end of `speech` that the recogniser may still change.
    pub(super) live: Option<Range<usize>>,
    pub(super) gap: bool,
    pub(super) scenes: Vec<TextScene>,
    /// Where each segment of the speech begins, with its second of the
    /// meeting.
    said: Vec<(usize, u64)>,
}

impl Turn {
    /// The second of the meeting in which the words before `end` were said.
    /// It stays the same when the start of the turn is no longer kept.
    pub(super) fn second_before(&self, end: usize) -> Option<u64> {
        self.said
            .iter()
            .rev()
            .find(|(start, _)| *start < end)
            .map(|(_, second)| *second)
    }
}

/// The transcript as one text and its turns.
#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Transcript {
    pub(super) text: String,
    pub(super) turns: Vec<Turn>,
}

/// One person speaking on and on gets a new time after this many bytes, so
/// a long story still shows when each part of it was said.
const LONG_TURN: usize = 420;

impl Transcript {
    /// Joins the recogniser's segments into turns. Every offset comes from
    /// the exact text that the clipboard and VoiceOver receive.
    pub(super) fn new(lines: &[TranscriptLine], language: MeetingLanguage) -> Self {
        let mut transcript = Self::default();
        for line in lines {
            transcript.push(line, language);
        }
        transcript
    }

    fn push(&mut self, line: &TranscriptLine, language: MeetingLanguage) {
        let detail = line.timing.map(|timing| timing.detail);
        let source = line.timing.map(|timing| timing.source);
        let gap = is_gap(line);
        let scene = line
            .scene
            .as_ref()
            .filter(|_| !line.text.is_empty())
            .and_then(|sample| {
                Some(TextScene::Transcript {
                    segment_id: Uuid::parse_str(&sample.segment_id).ok()?,
                    revision: sample.revision,
                    final_text: sample.final_text,
                })
            });
        let continues = self.turns.last().is_some_and(|turn| {
            !gap && !turn.gap
                && source.is_some()
                && turn.source == source
                && !line.text.is_empty()
                && turn.speech.len() < LONG_TURN
        });
        if !continues {
            if !self.text.is_empty() {
                self.text.push_str("\n\n");
            }
            let (name, time) = heading(line, language);
            let name = self.append(&name);
            let time = if time.is_empty() {
                name.end..name.end
            } else {
                self.text.push_str(" · ");
                self.append(&time)
            };
            if gap || !line.text.is_empty() {
                self.text.push('\n');
            }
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
        } else if self
            .turns
            .last()
            .is_some_and(|turn| !turn.speech.is_empty())
        {
            self.text.push(' ');
        }
        let words = match detail {
            Some(TranscriptDetail::Gap { lost_tenths, .. }) => {
                self.append(&not_heard(lost_tenths, language))
            }
            _ => self.append(&line.text),
        };
        if let Some(turn) = self.turns.last_mut() {
            turn.speech.end = words.end;
            turn.said.extend(
                line.timing
                    .map(|timing| (words.start, timing.start_seconds)),
            );
            if detail == Some(TranscriptDetail::Interim) {
                turn.live =
                    Some(turn.live.take().map_or(words.start, |live| live.start)..words.end);
            }
            turn.scenes.extend(scene);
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

    /// The last question from the other side: its turn and its words. A
    /// question that is still being spoken waits until its words settle.
    pub(super) fn question(&self) -> Option<(usize, &str)> {
        self.turns.iter().enumerate().rev().find_map(|(at, turn)| {
            if turn.gap || turn.source != Some(MeetingAudioSource::SystemAudio) {
                return None;
            }
            let end = turn
                .live
                .as_ref()
                .map_or(turn.speech.end, |live| live.start);
            last_question(&self.text[turn.speech.start..end]).map(|question| (at, question))
        })
    }
}

/// How many of the lines somebody has `read` stand before the `newest` ones.
/// None of them where the two do not meet, because a hole in the talk would
/// look like nothing was said.
pub(super) fn lines_above(read: &[TranscriptLine], newest: &[TranscriptLine]) -> usize {
    let Some(first) = newest.first() else {
        return 0;
    };
    let begins = |line: &TranscriptLine| line.timing.map(|timing| timing.start_seconds);
    read.iter()
        .position(|line| line == first)
        .or_else(|| {
            // Its words were corrected meanwhile.
            let since = begins(first)?;
            read.iter().position(|line| {
                begins(line).is_some_and(|start| {
                    start > since || (start == since && line.source == first.source)
                })
            })
        })
        .unwrap_or(0)
}

pub(super) fn is_gap(line: &TranscriptLine) -> bool {
    line.timing
        .is_some_and(|timing| matches!(timing.detail, TranscriptDetail::Gap { .. }))
}

pub(super) fn speaker(source: MeetingAudioSource, language: MeetingLanguage) -> &'static str {
    match source {
        MeetingAudioSource::Microphone => text(language, "You", "Вы"),
        MeetingAudioSource::SystemAudio => text(language, "Others", "Собеседники"),
    }
}

/// The name and the time over a line.
fn heading(line: &TranscriptLine, language: MeetingLanguage) -> (String, String) {
    let Some(timing) = line.timing else {
        return (line.source.clone(), String::new());
    };
    (
        speaker(timing.source, language).to_owned(),
        meeting_timer(timing.start_seconds),
    )
}

/// How much of a voice never arrived, in the place of its words.
fn not_heard(tenths: u64, language: MeetingLanguage) -> String {
    let seconds = tenths.saturating_add(5) / 10;
    match (seconds, language) {
        (0, _) => text(
            language,
            "Less than a second was not heard",
            "Меньше секунды не было слышно",
        )
        .to_owned(),
        (1, MeetingLanguage::English) => "1 second was not heard".to_owned(),
        (_, MeetingLanguage::English) => format!("{seconds} seconds were not heard"),
        (_, MeetingLanguage::Russian) => format!("{seconds} с не было слышно"),
    }
}

pub(super) fn transcript_text(lines: &[TranscriptLine], language: MeetingLanguage) -> String {
    Transcript::new(lines, language).text
}

pub(super) fn answer_status(session: &SessionSnapshot) -> Option<&str> {
    let status = session.generation_status.as_str();
    let shown_in_banner = session.error.as_deref().is_some_and(|error| {
        // The host may prefix an end-timeout warning to the answer error.
        error == status
            || error
                .strip_suffix(status)
                .is_some_and(|prefix| prefix.ends_with('\n'))
    });
    (!status.is_empty() && status != "Idle" && !shown_in_banner).then_some(status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_mac_host::protocol::TranscriptTiming;

    fn status(generation_status: &str) -> SessionSnapshot {
        SessionSnapshot {
            generation_status: generation_status.into(),
            ..SessionSnapshot::default()
        }
    }

    #[test]
    fn internal_and_finished_statuses_never_reach_the_page() {
        for hidden in [
            "",
            "Idle",
            "Completed",
            "Speculation discarded",
            "Speculative answer buffered",
            "Session ended",
        ] {
            for language in [MeetingLanguage::English, MeetingLanguage::Russian] {
                assert_eq!(answer_state(&status(hidden), language), None, "{hidden}");
            }
        }
    }

    #[test]
    fn statuses_are_localized_only_for_display() {
        let session = status("Streaming");
        assert_eq!(
            answer_state(&session, MeetingLanguage::Russian),
            Some(AnswerState::Working("Пишем ответ…".into()))
        );
        assert_eq!(session.generation_status, "Streaming");
        assert_eq!(
            answer_state(&status("Retry 2 in 5s"), MeetingLanguage::English),
            Some(AnswerState::Working("Retrying (2) in 5 s…".into()))
        );
        let mut interrupted = status("Interrupted · partial answer");
        interrupted.answer = "The first".into();
        assert!(matches!(
            answer_state(&interrupted, MeetingLanguage::Russian),
            Some(AnswerState::Partial(label)) if label.contains("неполный")
        ));
        let mut corrected = status("Selected conversation was corrected · answering again");
        corrected.answer = "The first".into();
        assert_eq!(
            answer_state(&corrected, MeetingLanguage::Russian),
            Some(AnswerState::Working(
                "Транскрипт исправлен, отвечаем заново…".into()
            ))
        );
        assert!(asks_for_update(
            "Context changed · request an updated answer"
        ));
        // A status the panel does not know is a failure. The page puts its
        // own words above the host's.
        assert_eq!(
            answer_state(
                &status("Provider rejected the request"),
                MeetingLanguage::Russian
            ),
            Some(AnswerState::Failed(
                "Что-то пошло не так. Подробности: Provider rejected the request".into()
            ))
        );
        assert!(!asks_for_update("Completed"));
    }

    #[test]
    fn a_word_about_an_answer_shows_only_with_that_answer() {
        for about_an_answer in [
            "Selected conversation was corrected · request an updated answer",
            "Context changed · request an updated answer",
        ] {
            let mut session = status(about_an_answer);
            for language in [MeetingLanguage::English, MeetingLanguage::Russian] {
                assert_eq!(answer_state(&session, language), None);
            }
            session.answer = "The launch is in May.".into();
            assert!(matches!(
                answer_state(&session, MeetingLanguage::English),
                Some(AnswerState::Stale(_))
            ));
        }
    }

    #[test]
    fn an_answer_failure_belongs_to_the_page_and_a_pin_explains_itself() {
        let interrupted = "The connection broke off before the answer was finished.";
        let mut session = status(interrupted);
        session.error = Some(interrupted.into());
        assert_eq!(
            answer_state(&session, MeetingLanguage::English),
            Some(AnswerState::Failed(interrupted.into()))
        );
        session.answer_controls.frozen = true;
        let pinned =
            |session: &SessionSnapshot| match answer_state(session, MeetingLanguage::English) {
                Some(AnswerState::Pinned(behind, label)) => (behind, label),
                other => panic!("{other:?}"),
            };
        assert_eq!(pinned(&session), (Behind::Nothing, "Answer pinned".into()));
        // A newer request is announced before it has words, and what comes
        // of it is told as it happens.
        session.answer = "The pinned words.".into();
        session.error = None;
        session.answer_controls.new_answer_available = true;
        for (status, behind) in [
            ("Preparing context", Behind::Answering),
            ("Streaming", Behind::Answering),
            ("Completed", Behind::Answer),
            ("Output limit reached · partial answer", Behind::Answer),
            ("Cancelled", Behind::Nothing),
            (interrupted, Behind::Failure),
        ] {
            session.generation_status = status.into();
            assert_eq!(pinned(&session).0, behind, "{status}");
        }
    }

    #[test]
    fn what_never_had_a_word_leaves_nothing_to_speak_of() {
        let corrected = "Selected conversation was corrected · answering again";
        let mut session = status(corrected);
        assert_eq!(
            answer_state(&session, MeetingLanguage::English),
            Some(AnswerState::Working("Thinking…".into()))
        );
        session.generation_status = STOPPED.into();
        assert_eq!(answer_state(&session, MeetingLanguage::English), None);
        session.answer = "The first".into();
        assert!(matches!(
            answer_state(&session, MeetingLanguage::English),
            Some(AnswerState::Note(..))
        ));
    }

    fn line(source: MeetingAudioSource, start_seconds: u64, words: &str) -> TranscriptLine {
        TranscriptLine {
            source: String::new(),
            text: words.into(),
            timing: Some(TranscriptTiming {
                source,
                start_seconds,
                detail: TranscriptDetail::Final,
            }),
            scene: None,
        }
    }

    fn interim(mut line: TranscriptLine) -> TranscriptLine {
        if let Some(timing) = &mut line.timing {
            timing.detail = TranscriptDetail::Interim;
        }
        line
    }

    use MeetingAudioSource::{Microphone, SystemAudio};

    #[test]
    fn speakers_are_you_and_others_and_long_meetings_show_hours() {
        let lines = [
            line(Microphone, 65, "Ready"),
            line(SystemAudio, 3_725, "Ready"),
        ];
        assert_eq!(
            transcript_text(&lines, MeetingLanguage::English),
            "You · 01:05\nReady\n\nOthers · 1:02:05\nReady"
        );
        assert!(transcript_text(&lines, MeetingLanguage::Russian).starts_with("Вы · 01:05"));
    }

    #[test]
    fn segments_of_one_speaker_join_into_a_turn_with_exact_offsets() {
        let gap = TranscriptLine {
            text: String::new(),
            timing: Some(TranscriptTiming {
                source: SystemAudio,
                start_seconds: 9,
                detail: TranscriptDetail::Gap {
                    end_seconds: 11,
                    lost_tenths: 17,
                },
            }),
            ..line(SystemAudio, 9, "")
        };
        let lines = [
            line(SystemAudio, 5, "Добрый день."),
            line(SystemAudio, 7, "👍🏿 Начнём?"),
            gap,
            line(SystemAudio, 12, "Да."),
            line(Microphone, 14, "Мы готовы,"),
            interim(line(Microphone, 15, "но сначала")),
            interim(line(Microphone, 16, "вопрос")),
        ];
        let read = Transcript::new(&lines, MeetingLanguage::Russian);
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
            .map(|turn| (read.words(&turn.time), read.words(&turn.speech)))
            .collect();
        assert_eq!(
            turns,
            [
                ("00:05", "Добрый день. 👍🏿 Начнём?"),
                ("00:09", "2 с не было слышно"),
                ("00:12", "Да."),
                ("00:14", "Мы готовы, но сначала вопрос"),
            ]
        );
        assert!(read.turns[1].gap);
        // Only the words that may still change are marked, and the turn's
        // name and time stay the same when they settle.
        let live = read.turns[3].live.clone().unwrap();
        assert_eq!(read.words(&live), "но сначала вопрос");
        assert!(read.latest() == read.turns.last());
        let settled = lines.map(|mut line| {
            if let Some(timing) = &mut line.timing {
                if timing.detail == TranscriptDetail::Interim {
                    timing.detail = TranscriptDetail::Final;
                }
            }
            line
        });
        assert_eq!(
            transcript_text(&settled, MeetingLanguage::Russian),
            read.text
        );
    }

    #[test]
    fn a_gap_says_how_much_was_missed() {
        let english = |tenths| not_heard(tenths, MeetingLanguage::English);
        assert_eq!(english(4), "Less than a second was not heard");
        assert_eq!(english(9), "1 second was not heard");
        assert_eq!(english(94), "9 seconds were not heard");
    }

    #[test]
    fn a_long_story_gets_a_new_time_and_unknown_speakers_stay_apart() {
        let story = "word ".repeat(100);
        let lines = [
            line(SystemAudio, 1, &story),
            line(SystemAudio, 40, "And then it ended."),
        ];
        assert_eq!(
            Transcript::new(&lines, MeetingLanguage::English)
                .turns
                .len(),
            2
        );
        let unknown = |source: &str| TranscriptLine {
            source: source.into(),
            text: "Добрый день".into(),
            timing: None,
            scene: None,
        };
        assert_eq!(
            transcript_text(
                &[unknown("Анна"), unknown("Анна")],
                MeetingLanguage::Russian
            ),
            "Анна\nДобрый день\n\nАнна\nДобрый день"
        );
    }

    #[test]
    fn the_latest_settled_question_from_others_is_offered() {
        let read = |lines: &[TranscriptLine]| {
            let transcript = Transcript::new(lines, MeetingLanguage::English);
            transcript
                .question()
                .map(|(turn, question)| (turn, question.to_owned()))
        };
        let asked = line(
            SystemAudio,
            3,
            "The pilot went well. What would version 2.5 cost?",
        );
        let cost = || Some((0, "What would version 2.5 cost?".to_owned()));
        assert_eq!(read(std::slice::from_ref(&asked)), cost());
        // Your own question is not theirs, and words still being spoken are
        // not a question yet.
        let own = line(Microphone, 6, "Do you want all twelve teams?");
        assert_eq!(read(&[asked.clone(), own]), cost());
        let next = interim(line(SystemAudio, 5, "And who pays?"));
        assert_eq!(read(&[asked, next]), cost());
        // A tag at the end brings the sentence it is about.
        assert_eq!(
            read(&[line(
                SystemAudio,
                3,
                "Hello. We keep the old one, right? Right?"
            )]),
            Some((0, "We keep the old one, right? Right?".to_owned()))
        );
        assert_eq!(read(&[line(SystemAudio, 3, "No questions.")]), None);
        assert_eq!(read(&[line(SystemAudio, 3, "?")]), None);
    }

    #[test]
    fn the_line_above_an_answer_names_who_asked_what() {
        let question = AnswerRequest::Question("What is the budget?\nAnd the date?".into());
        let spoken = |request, heard, language| Asked::new(request, heard, language).spoken();
        assert_eq!(
            spoken(&question, false, MeetingLanguage::English),
            "You asked: What is the budget?"
        );
        assert_eq!(
            spoken(&question, true, MeetingLanguage::Russian),
            "Собеседники спросили: What is the budget?"
        );
        assert_eq!(
            spoken(
                &AnswerRequest::Quick(freely_mac_host::protocol::MeetingQuickAction::Say),
                false,
                MeetingLanguage::Russian
            ),
            "Что сказать"
        );
    }
}
