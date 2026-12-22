//! What the page that ends a meeting says about the call and its summary.

/// Where the summary of a meeting stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SummaryState {
    /// It covers the meeting up to now, or the part named here and no newer
    /// one can be written.
    Written(String),
    /// It covers the part named here, and the call went on since then.
    Older(String),
    Writing,
    /// It was asked for on the page and did not come, with the reason in a
    /// sentence. An older one may still be there.
    Failed(String),
    /// It can be written now.
    Missing,
    /// It cannot be written, with the reason.
    Unavailable(&'static str, &'static str),
}

/// What the state of the summary follows from.
pub struct SummaryFacts<'a> {
    /// The part that the last written summary covers, such as "00:30–05:30".
    pub written: Option<&'a str>,
    /// The meeting's clock.
    pub seconds: u64,
    pub writing: bool,
    pub transcribes_only: bool,
    /// Something was said that a summary could be about.
    pub heard: bool,
    /// Freely takes questions now.
    pub listens: bool,
    /// Why the one that was asked for on this page did not come.
    pub failed: Option<String>,
}

impl SummaryState {
    pub fn of(facts: SummaryFacts) -> Self {
        // One that is on its way says so, also beside an older one.
        if facts.writing {
            return Self::Writing;
        }
        let blocked = if facts.transcribes_only {
            Some((
                "This meeting only transcribes, so AI writes no summary",
                "Эта встреча только расшифровывается, ИИ не пишет итоги",
            ))
        } else if !facts.heard {
            Some((
                "Nothing was said yet to sum up",
                "Подводить итоги пока не по чему",
            ))
        } else if !facts.listens {
            Some((
                "Not written yet. Freely can write it only while it listens",
                "Ещё не написаны. Freely пишет итоги, только пока слушает",
            ))
        } else {
            None
        };
        match (blocked, facts.failed, facts.written) {
            (None, Some(reason), _) => Self::Failed(reason),
            (None, None, Some(period)) if !reaches_now(period, facts.seconds) => {
                Self::Older(period.to_owned())
            }
            (_, _, Some(period)) => Self::Written(period.to_owned()),
            (Some((english, russian)), _, None) => Self::Unavailable(english, russian),
            (None, None, None) => Self::Missing,
        }
    }

    /// Whether the page offers to write one now.
    pub fn can_write(&self) -> bool {
        matches!(self, Self::Older(_) | Self::Failed(_) | Self::Missing)
    }
}

/// Where a period such as "00:30–05:30" begins and ends, in seconds.
fn bounds(period: &str) -> Option<(u64, u64)> {
    let seconds = |clock: &str| {
        clock.split(':').try_fold(0, |sum: u64, part| {
            part.parse::<u64>().ok().map(|part| sum * 60 + part)
        })
    };
    let (from, to) = period.split_once('–')?;
    seconds(from).zip(seconds(to))
}

/// Whether hardly anything was said after the period.
fn reaches_now(period: &str, seconds: u64) -> bool {
    bounds(period).is_none_or(|(_, to)| seconds.saturating_sub(to) < 60)
}

/// Whether a summary of `period` covers the meeting from its first minute to
/// its last.
pub fn covers_meeting(period: &str, seconds: u64) -> bool {
    bounds(period).is_none_or(|(from, _)| from < 60) && reaches_now(period, seconds)
}

/// How long the meeting ran, the way people say it.
pub fn length_in_words(seconds: u64, russian: bool) -> String {
    let (hours, minutes) = (seconds / 3600, seconds / 60 % 60);
    let (h, min) = if russian {
        ("ч", "мин")
    } else {
        ("h", "min")
    };
    match (hours, minutes) {
        (0, 0) if russian => "Меньше минуты".into(),
        (0, 0) => "Under a minute".into(),
        (0, minutes) => format!("{minutes} {min}"),
        (hours, 0) => format!("{hours} {h}"),
        (hours, minutes) => format!("{hours} {h} {minutes} {min}"),
    }
}

pub fn answers_in_words(answers: usize, russian: bool) -> String {
    let word = match (russian, answers % 10, answers % 100) {
        (true, 1, tens) if tens != 11 => "ответ",
        (true, 2..=4, tens) if !(12..=14).contains(&tens) => "ответа",
        (true, ..) => "ответов",
        _ if answers == 1 => "answer",
        _ => "answers",
    };
    format!("{answers} {word}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> SummaryFacts<'static> {
        SummaryFacts {
            written: None,
            seconds: 3600,
            writing: false,
            transcribes_only: false,
            heard: true,
            listens: true,
            failed: None,
        }
    }

    #[test]
    fn a_summary_from_the_middle_of_the_call_can_be_written_again() {
        let written = |written, seconds| {
            SummaryState::of(SummaryFacts {
                written: Some(written),
                seconds,
                ..facts()
            })
        };
        let older = written("05:00–10:00", 3600);
        assert_eq!(older, SummaryState::Older("05:00–10:00".into()));
        assert!(older.can_write());
        // It reaches the end of the call, so another one would say the same.
        let newest = written("55:00–1:00:00", 3630);
        assert_eq!(newest, SummaryState::Written("55:00–1:00:00".into()));
        assert!(!newest.can_write());
        // Nobody listens any more, so it is what there is.
        let ended = SummaryState::of(SummaryFacts {
            written: Some("05:00–10:00"),
            listens: false,
            ..facts()
        });
        assert!(!ended.can_write());
    }

    #[test]
    fn a_running_or_a_failed_request_is_told_before_an_older_summary() {
        let asked = |writing, failed: Option<&str>| {
            SummaryState::of(SummaryFacts {
                written: Some("05:00–10:00"),
                writing,
                failed: failed.map(str::to_owned),
                ..facts()
            })
        };
        assert_eq!(asked(true, None), SummaryState::Writing);
        assert_eq!(
            asked(false, Some("Try again.")),
            SummaryState::Failed("Try again.".into())
        );
    }

    #[test]
    fn a_summary_that_cannot_be_written_names_the_reason() {
        for facts in [
            SummaryFacts {
                transcribes_only: true,
                ..facts()
            },
            SummaryFacts {
                heard: false,
                ..facts()
            },
            SummaryFacts {
                listens: false,
                failed: Some("An older failure.".into()),
                ..facts()
            },
        ] {
            let state = SummaryState::of(facts);
            assert!(matches!(state, SummaryState::Unavailable(..)));
            assert!(!state.can_write());
        }
        assert_eq!(SummaryState::of(facts()), SummaryState::Missing);
    }

    #[test]
    fn a_summary_of_a_part_says_so() {
        assert!(covers_meeting("00:00–04:10", 251));
        assert!(!covers_meeting("37:10–42:10", 2530));
        // It was written long before the end.
        assert!(!covers_meeting("00:00–04:10", 2530));
        assert!(!covers_meeting("1:00:00–1:05:00", 3900));
        assert!(covers_meeting("", 40));
    }

    #[test]
    fn the_length_and_the_answers_read_as_words() {
        for (seconds, english, russian) in [
            (12, "Under a minute", "Меньше минуты"),
            (60, "1 min", "1 мин"),
            (2530, "42 min", "42 мин"),
            (3600, "1 h", "1 ч"),
            (3900, "1 h 5 min", "1 ч 5 мин"),
        ] {
            assert_eq!(length_in_words(seconds, false), english);
            assert_eq!(length_in_words(seconds, true), russian);
        }
        for (answers, english, russian) in [
            (1, "1 answer", "1 ответ"),
            (3, "3 answers", "3 ответа"),
            (11, "11 answers", "11 ответов"),
            (12, "12 answers", "12 ответов"),
            (21, "21 answers", "21 ответ"),
            (25, "25 answers", "25 ответов"),
        ] {
            assert_eq!(answers_in_words(answers, false), english);
            assert_eq!(answers_in_words(answers, true), russian);
        }
    }
}
