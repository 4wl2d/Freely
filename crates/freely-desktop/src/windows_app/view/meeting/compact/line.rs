//! What the strip's one line says: what was asked for first, then a problem
//! that lasts, with its fix, and otherwise the newest words of the call.
use crate::windows_app::capture_privacy::Status as Privacy;
use crate::windows_app::hotkey::HintShortcutIssue;
use crate::windows_app::meeting_layout::{notice_key, CallAudio, LineOwner, NoticeKey, Step};
use crate::windows_app::view::appearance::hint_issue_message;
use crate::windows_app::view::meeting::footer::END;
use crate::windows_app::view::meeting::notice::{
    after_breaking_off, notice, problem, Problem, BROKE_OFF,
};
use crate::windows_app::view::meeting::reading::{answer_state, speaker, AnswerState};
use crate::windows_app::view::meeting::Page;
use crate::windows_app::view::retry_privacy;
use crate::windows_app::view::style::Style;
use crate::windows_app::LiveMeeting;
use freely_app::AnswerRetry;
use freely_core::{
    AnswerLifecycle, AudioSource, GenerationId, SessionPhase, SourceStatus, TranscriptFinality,
    TranscriptSegment,
};
use freely_desktop::answer_text::first_sentence;
use freely_desktop::page;
use freely_desktop::theme::Tone;

type Pair = (&'static str, &'static str);

/// A run of the newest words. Words that can still change are `live`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Words {
    pub(super) text: String,
    pub(super) live: bool,
}

/// What one press beside the line does.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Fix {
    /// Connects every side that stopped.
    RetryStopped(Vec<AudioSource>, u64),
    RetryAnswer(AnswerRetry),
    RetryPrivacy(Privacy),
    ChangeShortcut,
    /// Windows shows where the call plays.
    OpenSound,
    /// The meeting is over, and what was said waits to be saved.
    End,
}

impl Fix {
    pub(super) fn label(&self) -> Pair {
        match self {
            Self::RetryStopped(..) | Self::RetryAnswer(_) => ("Try again", "Повторить"),
            // The same words as in Actions, so both name what is retried.
            Self::RetryPrivacy(status) => retry_privacy(status.enabled),
            Self::ChangeShortcut => ("Change shortcut", "Изменить сочетание"),
            Self::OpenSound => ("Open Windows settings", "Открыть Параметры Windows"),
            Self::End => END[0],
        }
    }

    /// Fewer words for a line without room for the label.
    pub(super) fn short(&self) -> Pair {
        match self {
            Self::ChangeShortcut => ("Change", "Изменить"),
            Self::OpenSound => ("Windows settings", "Параметры Windows"),
            Self::End => END[1],
            _ => self.label(),
        }
    }
}

/// How a message is put away.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Close {
    Notice(NoticeKey),
    Step(Step),
}

/// How far the answer on the line got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Written {
    Now,
    Whole,
    /// The person stopped it.
    Stopped,
    /// It broke off, or reached the longest an answer can be.
    Partly,
}

impl Written {
    /// What the line says after the sentence. A whole answer needs no word.
    pub(super) fn label(self) -> Option<Pair> {
        match self {
            Self::Now => Some(("Writing…", "Пишем…")),
            Self::Whole => None,
            Self::Stopped => Some(("Stopped", "Остановлено")),
            Self::Partly => Some(("Incomplete", "Неполный")),
        }
    }
}

/// The one line under the controls.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum StripLine {
    /// The newest words of the call.
    Speech {
        speaker: AudioSource,
        words: Vec<Words>,
    },
    /// The first sentence of the answer, also while the rest is written.
    Answer {
        id: GenerationId,
        sentence: String,
        written: Written,
    },
    /// An answer is on its way and has no words yet.
    Writing,
    /// Whether the sound may go on to the service.
    StopCloud,
    /// What Freely is doing, or what the person can expect.
    Note(Pair),
    /// Something went wrong, or has to wait. `marked` when only this line
    /// says so, with a warning or, in the accent, with calm advice.
    Problem {
        text: String,
        fix: Option<Fix>,
        marked: Option<Tone>,
        closes: Option<Close>,
    },
}

/// Why an answer failed, in one sentence.
fn failure_reason(words: &str) -> Option<String> {
    words.lines().last().and_then(first_sentence)
}

/// The newest words that fit `width`, with an ellipsis where earlier ones
/// were left out. `measure` gives the width of some words.
pub(super) fn newest_words(
    words: &[Words],
    width: f32,
    measure: &mut dyn FnMut(&str) -> f32,
) -> Vec<Words> {
    let space = measure(" ");
    let mut left = width - measure("…");
    let mut fitted: Vec<Words> = Vec::new();
    let mut trimmed = false;
    'runs: for run in words.iter().rev() {
        for word in run.text.split_whitespace().rev() {
            let wide = measure(word) + space;
            if wide > left && !fitted.is_empty() {
                trimmed = true;
                break 'runs;
            }
            left -= wide;
            match fitted.first_mut().filter(|first| first.live == run.live) {
                Some(first) => first.text = format!("{word} {}", first.text),
                None => fitted.insert(
                    0,
                    Words {
                        text: word.to_owned(),
                        live: run.live,
                    },
                ),
            }
        }
    }
    if trimmed {
        if let Some(first) = fitted.first_mut() {
            first.text = format!("…{}", first.text);
        }
    }
    fitted
}

/// A message that fits `width`: all of it, its first sentence, or as many
/// words as there is room for. The tooltip keeps the rest.
pub(super) fn short_message(
    copy: &str,
    width: f32,
    measure: &mut dyn FnMut(&str) -> f32,
) -> String {
    if measure(copy) <= width {
        return copy.to_owned();
    }
    first_sentence(copy)
        .filter(|first| measure(first) <= width)
        .unwrap_or_else(|| first_words(copy, width, measure))
}

/// As much of a sentence as `width` holds, cut after a whole word.
pub(super) fn first_words(copy: &str, width: f32, measure: &mut dyn FnMut(&str) -> f32) -> String {
    if measure(copy) <= width {
        return copy.to_owned();
    }
    let space = measure(" ");
    let mut left = width - measure("…");
    let mut fitted = String::new();
    for word in copy.split_whitespace() {
        left -= measure(word) + space;
        if left < 0. && !fitted.is_empty() {
            break;
        }
        if !fitted.is_empty() {
            fitted.push(' ');
        }
        fitted.push_str(word);
    }
    let whole = fitted.trim_end_matches([',', '.', ':', ';', '–', '—', ' ']);
    format!("{whole}…")
}

/// The last speaker's newest words: the settled ones, then the ones that
/// can still change.
fn newest_speech(segments: &[TranscriptSegment]) -> Option<(AudioSource, Vec<Words>)> {
    /// More than any strip shows on one line.
    const ENOUGH: usize = 400;
    let mut said = segments
        .iter()
        .rev()
        .filter(|segment| !segment.text.trim().is_empty());
    let latest = said.next()?;
    let run = |segment: &TranscriptSegment| Words {
        text: segment.text.trim().to_owned(),
        live: segment.finality == TranscriptFinality::Partial,
    };
    let mut words = vec![run(latest)];
    let mut length = words[0].text.chars().count();
    for segment in said.take_while(|segment| segment.source == latest.source) {
        if length >= ENOUGH {
            break;
        }
        length += segment.text.chars().count();
        words.insert(0, run(segment));
    }
    Some((latest.source, words))
}

/// What Windows refused, short enough for the strip. The toggle in the row is
/// marked too, and its tooltip has the rest.
fn privacy_trouble(status: Privacy, style: Style) -> &'static str {
    if status.enabled {
        style.t(
            "Windows couldn't hide Freely. Others may see it.",
            "Windows не удалось скрыть Freely. Его могут видеть.",
        )
    } else {
        style.t(
            "Windows still hides a part of Freely from captures.",
            "Windows всё ещё скрывает часть Freely на снимках.",
        )
    }
}

/// What there is to say while nobody has spoken yet.
fn before_the_first_words(live: &LiveMeeting) -> Pair {
    let status = &live.status;
    let listens = status
        .sources
        .values()
        .any(|state| *state == SourceStatus::Running);
    match status.phase {
        SessionPhase::Recovering => (
            "The sound was interrupted. Freely is connecting again.",
            "Звук прервался. Freely подключается снова.",
        ),
        SessionPhase::Running if listens => (
            "The newest words will show here.",
            "Здесь будут последние слова.",
        ),
        _ => live
            .slow_start()
            .unwrap_or(("Getting ready to listen…", "Готовимся слушать…")),
    }
}

impl StripLine {
    /// The line as Narrator reads it.
    pub(super) fn spoken(&self, russian: bool) -> String {
        let say = |(en, ru): Pair| if russian { ru } else { en };
        match self {
            Self::Speech {
                speaker: who,
                words,
            } => {
                let said: Vec<&str> = words.iter().map(|run| run.text.as_str()).collect();
                format!("{}: {}", speaker(*who, russian), said.join(" "))
            }
            Self::Answer {
                sentence, written, ..
            } => {
                let answer = format!("{}: {sentence}", say(("Answer", "Ответ")));
                match written.label() {
                    Some(label) => format!("{answer} {}", say(label)),
                    None => answer,
                }
            }
            Self::Writing => say(WRITING).to_owned(),
            Self::StopCloud => String::new(),
            Self::Note(copy) => say(*copy).to_owned(),
            Self::Problem { text, .. } => text.clone(),
        }
    }
}

pub(super) const WRITING: Pair = ("Writing an answer…", "Пишем ответ…");

impl LiveMeeting {
    /// The answer on the strip's line: the one somebody asked for, while it
    /// is written and for as long as it takes to read its first sentence.
    fn strip_answer(&self) -> Option<StripLine> {
        if !self.answers() {
            return None;
        }
        let presentation = &self.answer.presentation;
        let writing = self.answer.controls.stop;
        let pinned = presentation.is_pinned();
        let shown = presentation.displayed();
        // It was asked for, and the meeting has not started on it yet.
        if self.view.pending().is_some() {
            return Some(StripLine::Writing);
        }
        if self.view.strip.owner == LineOwner::Words {
            return None;
        }
        // A pinned answer stays while a newer one is written behind it.
        if !pinned && writing.is_some() && writing != shown.map(|answer| answer.id()) {
            return Some(StripLine::Writing);
        }
        let shown = shown?;
        let now = writing.is_some() && !pinned;
        let written = match (answer_state(self, false), shown.lifecycle) {
            _ if now => Written::Now,
            _ if pinned => Written::Whole,
            (Some(AnswerState::Stopped(_)), _) => Written::Stopped,
            (Some(AnswerState::Partial(_) | AnswerState::Failed(_)), _)
            | (_, AnswerLifecycle::Failed) => Written::Partly,
            _ => Written::Whole,
        };
        match first_sentence(&shown.text) {
            Some(sentence) => Some(StripLine::Answer {
                id: shown.id(),
                sentence,
                written,
            }),
            None => now.then_some(StripLine::Writing),
        }
    }

    /// Why the last request got no answer, until the person closes it.
    fn request_problem(&self, page: Page<'_>) -> Option<StripLine> {
        let style = page.style;
        if let Some(failure) = page.failed_answer() {
            let title = failure.title;
            let reason = failure_reason(&failure.words);
            let more = style.t(
                "Expand the panel to see why.",
                "Разверните панель, чтобы узнать почему.",
            );
            return Some(StripLine::Problem {
                text: page::joined(title, reason.as_deref().unwrap_or(more)),
                fix: failure.retry.map(Fix::RetryAnswer),
                marked: Some(Tone::Warning),
                closes: Some(Close::Step(Step::PutFailureAway(failure.id))),
            });
        }
        let status = &self.status;
        let problem = problem(status).filter(|_| {
            !self
                .view
                .notice_dismissed(status.error.as_deref(), status.refusal_revision)
        })?;
        let (text, tone) = match problem {
            // Nothing broke when it is only too early to answer.
            Problem::NotEnoughContext => (
                style
                    .t(
                        "Not enough conversation yet. Try again in a moment.",
                        "Пока мало реплик. Повторите чуть позже.",
                    )
                    .to_owned(),
                Tone::Accent,
            ),
            Problem::NeedsQuestion => (
                style
                    .t(
                        "Type a question, or wait until someone speaks.",
                        "Введите вопрос или дождитесь первых реплик.",
                    )
                    .to_owned(),
                Tone::Accent,
            ),
            problem => {
                let notice = notice(&problem, style)?;
                let body = notice.body.unwrap_or_default();
                let tone = if notice.tone == Tone::Accent {
                    Tone::Accent
                } else {
                    Tone::Warning
                };
                (page::joined(notice.title, &body), tone)
            }
        };
        Some(StripLine::Problem {
            text,
            fix: None,
            marked: Some(tone),
            closes: notice_key(status).map(Close::Notice),
        })
    }

    /// A side that stopped. While the other one is still heard, its words can
    /// have the line back, and the mark in the row stays.
    fn stopped_side(&self, page: Page<'_>) -> Option<StripLine> {
        let stopped = self.stopped(page.style)?;
        let failed = self.failed_sources();
        let can_retry = failed
            .iter()
            .all(|source| self.source_action(*source).is_some());
        Some(StripLine::Problem {
            text: stopped.line.to_owned(),
            fix: can_retry
                .then(|| Fix::RetryStopped(failed.clone(), self.status.interruption_revision)),
            marked: None,
            closes: (!self.nothing_is_heard()).then_some(Close::Step(Step::GoOnWithout(failed))),
        })
    }

    /// The Hint shortcut is how the strip is used from another app.
    fn shortcut_trouble(&self, page: Page<'_>) -> Option<StripLine> {
        let issue: HintShortcutIssue = self
            .hotkey_issue
            .filter(|issue| self.answers() && self.view.shortcut_put_away != Some(*issue))?;
        Some(StripLine::Problem {
            text: hint_issue_message(issue, page.style).to_owned(),
            fix: Some(Fix::ChangeShortcut),
            marked: Some(Tone::Warning),
            closes: Some(Close::Step(Step::PutShortcutAway(issue))),
        })
    }

    /// What the line says now. What the person asked for comes first, its
    /// refusal or its answer: a side that stopped stays marked in the row
    /// above, and must never hide the hint that was pressed meanwhile.
    pub(super) fn strip_line(&self, page: Page<'_>) -> StripLine {
        let status = &self.status;
        let paused = self.waits_for_resume();
        // Nothing is kept of a meeting in which nothing was heard yet.
        let heard = !self.nothing_heard();
        if self.saving || status.phase == SessionPhase::Stopping {
            return StripLine::Note(("Ending the meeting…", "Завершаем встречу…"));
        }
        if self.broke_off() {
            let [(title, title_ru), (next, next_ru)] = [BROKE_OFF, after_breaking_off(heard)];
            let style = page.style;
            return StripLine::Problem {
                text: page::joined(style.t(title, title_ru), style.t(next, next_ru)),
                fix: Some(Fix::End),
                marked: None,
                closes: None,
            };
        }
        if self.can_revoke_cloud_speech() && self.view.confirm_stop_cloud {
            return StripLine::StopCloud;
        }
        // The answer from before Windows slept is old news.
        if paused && status.system_paused {
            return StripLine::Note(if heard {
                (
                    "Windows slept or was locked. Your transcript is kept.",
                    "Windows спала или была заблокирована. Транскрипт на месте.",
                )
            } else {
                (
                    "Windows slept or was locked.",
                    "Windows спала или была заблокирована.",
                )
            });
        }
        let asked = if paused {
            // People pause to read the answer, and Resume is in the row.
            self.strip_answer()
                .filter(|_| page.failed_answer().is_none())
        } else {
            self.request_problem(page).or_else(|| self.strip_answer())
        };
        if let Some(line) = asked {
            return line;
        }
        let privacy = page.view.privacy_status();
        if privacy.failed {
            return StripLine::Problem {
                text: privacy_trouble(privacy, page.style).to_owned(),
                fix: Some(Fix::RetryPrivacy(privacy)),
                marked: Some(Tone::Warning),
                closes: None,
            };
        }
        if self.cloud_revoked() {
            return StripLine::Note(if heard {
                (
                    "Freely no longer hears this meeting. Your transcript is kept.",
                    "Freely больше не слышит эту встречу. Транскрипт на месте.",
                )
            } else {
                (
                    "Freely no longer hears this meeting.",
                    "Freely больше не слышит эту встречу.",
                )
            });
        }
        if paused {
            return StripLine::Note(if heard {
                (
                    "Freely isn't listening. Your transcript is kept.",
                    "Freely не слушает. Транскрипт на месте.",
                )
            } else {
                ("Freely isn't listening.", "Freely не слушает.")
            });
        }
        if let Some(line) = self
            .stopped_side(page)
            .or_else(|| self.shortcut_trouble(page))
        {
            return line;
        }
        self.call_line(page.style.russian())
    }

    /// The call itself: that it is not heard, the newest words, or what will
    /// stand here. The person's own words must not hide that the other side
    /// is missing. Put away, that leaves the line to them, and the mark in the
    /// row stays.
    fn call_line(&self, russian: bool) -> StripLine {
        let speech = newest_speech(&self.transcript.segments);
        let missing = self.call_audio() == Some(CallAudio::Missing);
        if missing && !(self.view.silence_put_aside && speech.is_some()) {
            let text = if russian {
                "Звука встречи пока нет. Если вы его слышите, проверьте, где он звучит."
            } else {
                "Nothing from the call yet. If you hear it, check where it plays."
            };
            return StripLine::Problem {
                text: text.to_owned(),
                fix: Some(Fix::OpenSound),
                marked: None,
                closes: speech.map(|_| Close::Step(Step::PutSilenceAside)),
            };
        }
        match speech {
            Some((speaker, words)) => StripLine::Speech { speaker, words },
            None => StripLine::Note(before_the_first_words(self)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_core::{SegmentId, SourceEpoch};

    /// Every letter is ten points wide.
    fn wide(words: &str) -> f32 {
        words.chars().count() as f32 * 10.
    }

    fn run(text: &str, live: bool) -> Words {
        Words {
            text: text.into(),
            live,
        }
    }

    #[test]
    fn my_own_words_do_not_hide_that_the_call_is_not_heard() {
        use crate::windows_app::surface_fixture::meeting_state;
        use freely_app::AudioInputLevel;
        let mut live = meeting_state(true);
        let call = AudioSource::SystemAudio;
        assert!(matches!(live.call_line(false), StripLine::Speech { .. }));
        live.status
            .input_levels
            .insert(call, AudioInputLevel::NoAudio);
        let sound = live.status.clone();
        live.view.call.follow(&sound);
        let StripLine::Problem { fix, closes, .. } = live.call_line(true) else {
            panic!("the call is not heard");
        };
        assert_eq!(fix, Some(Fix::OpenSound));
        assert_eq!(closes, Some(Close::Step(Step::PutSilenceAside)));
        // Put away, the words have the line again.
        live.view.silence_put_aside = true;
        assert!(matches!(live.call_line(true), StripLine::Speech { .. }));
        // Without words there is nothing to give the line to.
        live.transcript.segments = Default::default();
        assert!(matches!(
            live.call_line(false),
            StripLine::Problem { closes: None, .. }
        ));
    }

    #[test]
    fn a_failure_gives_its_reason_in_one_sentence() {
        let (busy, russian) = freely_llm::AnswerFailure::Busy.words();
        assert_eq!(
            failure_reason(busy).as_deref(),
            Some("The service is busy.")
        );
        assert_eq!(failure_reason(russian).as_deref(), Some("Сервис занят."));
        // The host may put a warning of its own before the answer's error.
        let both = format!("Disk full\n{busy}");
        assert_eq!(failure_reason(&both), failure_reason(busy));
        assert_eq!(failure_reason(""), None);
    }

    #[test]
    fn the_newest_words_win_when_the_line_is_short() {
        let words = [
            run("one two three four five six seven eight", false),
            run("nine ten", true),
        ];
        let fit = |width| newest_words(&words, width, &mut wide);
        assert_eq!(fit(2000.), words);
        let some = fit(240.);
        assert!(some[0].text.starts_with('…'), "{some:?}");
        assert_eq!(some.last(), words.last());
        // One word is always shown, however narrow the strip is.
        assert_eq!(fit(1.), [run("…ten", true)]);
    }

    #[test]
    fn a_long_message_ends_after_its_first_sentence_or_a_whole_word() {
        let sentence = "Rolling back takes about ten minutes, and nothing is lost.";
        assert_eq!(first_words(sentence, 2000., &mut wide), sentence);
        assert_eq!(
            first_words(sentence, 400., &mut wide),
            "Rolling back takes about ten minutes…"
        );
        assert_eq!(first_words(sentence, 1., &mut wide), "Rolling…");
        let message = "Freely can't hear you. Check the microphone, then try again.";
        assert_eq!(short_message(message, 2000., &mut wide), message);
        assert_eq!(
            short_message(message, 300., &mut wide),
            "Freely can't hear you."
        );
        assert_eq!(short_message(message, 100., &mut wide), "Freely…");
    }

    #[test]
    fn the_line_shows_the_last_speaker_and_marks_what_can_change() {
        let said = |source, words: &str, finality| TranscriptSegment {
            id: SegmentId::new(),
            source,
            stream_epoch: SourceEpoch::new(1),
            sequence: 1,
            start_time: 1.,
            end_time: 2.,
            text: words.into(),
            confidence: None,
            finality,
            revision: 1,
        };
        use AudioSource::{LocalUser, SystemAudio};
        use TranscriptFinality::{Final, Partial};
        let segments = [
            said(SystemAudio, "Can we move the date?", Final),
            said(LocalUser, "Yes.", Final),
            said(LocalUser, " to Fri ", Partial),
            said(SystemAudio, "  ", Partial),
        ];
        let (who, words) = newest_speech(&segments).unwrap();
        assert_eq!(who, LocalUser);
        assert_eq!(words, [run("Yes.", false), run("to Fri", true)]);
        let line = StripLine::Speech {
            speaker: who,
            words,
        };
        assert_eq!(line.spoken(false), "You: Yes. to Fri");
        assert_eq!(newest_speech(&segments[3..]), None);
    }

    #[test]
    fn narrator_hears_how_far_the_answer_got() {
        let line = |written| StripLine::Answer {
            id: GenerationId::new(),
            sentence: "The first half".into(),
            written,
        };
        assert_eq!(line(Written::Whole).spoken(false), "Answer: The first half");
        assert_eq!(
            line(Written::Stopped).spoken(false),
            "Answer: The first half Stopped"
        );
        assert_eq!(
            line(Written::Partly).spoken(true),
            "Ответ: The first half Неполный"
        );
    }
}
