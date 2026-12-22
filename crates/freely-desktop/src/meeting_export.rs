//! Localized, literal rendering for both native export dialogs.
use chrono::{DateTime, Datelike as _, Local, NaiveDateTime};
use freely_app::TranscriptSlice;
use freely_core::{
    AudioDiscontinuity, AudioSource, MeetingPeriod, TranscriptFinality, TranscriptSegment,
};
use freely_storage::InterfaceLanguage;
use std::fmt::Write as _;
use std::time::SystemTime;

/// When a meeting was and how long it took. A saved file opens with it, so
/// that it still says which meeting it is about a week later.
#[derive(Clone, Copy, Debug)]
pub struct Held {
    started: NaiveDateTime,
    seconds: u64,
}

impl Held {
    pub fn new(started: SystemTime, seconds: f64) -> Self {
        Self {
            started: DateTime::<Local>::from(started).naive_local(),
            seconds: seconds as u64,
        }
    }

    fn words(self, language: InterfaceLanguage) -> String {
        let month = self.started.month0() as usize;
        let minutes = self.seconds / 60;
        let (hours, minutes) = (minutes / 60, minutes % 60);
        let (month, hour, minute, short) = match language {
            InterfaceLanguage::English => (
                [
                    "January",
                    "February",
                    "March",
                    "April",
                    "May",
                    "June",
                    "July",
                    "August",
                    "September",
                    "October",
                    "November",
                    "December",
                ][month],
                "h",
                "min",
                "under a minute",
            ),
            InterfaceLanguage::Russian => (
                [
                    "января",
                    "февраля",
                    "марта",
                    "апреля",
                    "мая",
                    "июня",
                    "июля",
                    "августа",
                    "сентября",
                    "октября",
                    "ноября",
                    "декабря",
                ][month],
                "ч",
                "мин",
                "меньше минуты",
            ),
        };
        let length = match (hours, minutes) {
            (0, 0) => short.to_owned(),
            (0, minutes) => format!("{minutes} {minute}"),
            (hours, 0) => format!("{hours} {hour}"),
            (hours, minutes) => format!("{hours} {hour} {minutes} {minute}"),
        };
        format!(
            "{} {month} {}, {} · {length}",
            self.started.day(),
            self.started.year(),
            self.started.format("%H:%M"),
        )
    }
}

/// The title of a file, then when the meeting was.
fn heading(title: &str, held: Option<Held>, markdown: bool, language: InterfaceLanguage) -> String {
    let title = format!("{}{title}\n", if markdown { "# " } else { "" });
    match held {
        Some(held) if markdown => format!("{title}\n{}\n\n", held.words(language)),
        Some(held) => format!("{title}{}\n\n", held.words(language)),
        None => format!("{title}\n"),
    }
}

/// What a long meeting no longer has: Freely keeps a limited part of it.
fn missing_start(transcript: &TranscriptSlice, language: InterfaceLanguage) -> Option<String> {
    if !transcript.context_limited {
        return None;
    }
    let russian = language == InterfaceLanguage::Russian;
    let first = transcript.segments.first()?.start_time;
    Some(match (first / 60.) as u64 {
        // The limit may also have dropped an old gap and no words.
        0 if russian => "Начало могло не войти.".to_owned(),
        0 => "The beginning may be missing.".to_owned(),
        1 if russian => "Первая минута не вошла.".to_owned(),
        1 => "The first minute is not included.".to_owned(),
        minutes if russian => {
            let word = match (minutes % 10, minutes % 100) {
                (_, 11..=14) => "минут",
                (1, _) => return Some(format!("Первая {minutes} минута не вошла.")),
                (2..=4, _) => "минуты",
                _ => "минут",
            };
            format!("Первые {minutes} {word} не вошли.")
        }
        minutes => format!("The first {minutes} minutes are not included."),
    })
}

pub enum Entry<'a> {
    Speech(&'a TranscriptSegment),
    Gap(&'a AudioDiscontinuity),
}

impl Entry<'_> {
    pub fn start(&self) -> f64 {
        match self {
            Self::Speech(segment) => segment.start_time,
            Self::Gap(gap) => gap.start_time,
        }
    }

    pub fn label(&self, language: InterfaceLanguage) -> String {
        let text = |english, russian| match language {
            InterfaceLanguage::English => english,
            InterfaceLanguage::Russian => russian,
        };
        let source = match self {
            Self::Speech(segment) => segment.source,
            Self::Gap(gap) => gap.source,
        };
        // The speakers as the panel's transcript names them.
        let source = match source {
            AudioSource::LocalUser => text("You", "Вы"),
            AudioSource::SystemAudio => text("Others", "Собеседники"),
        };
        match self {
            Self::Speech(segment) => {
                let interim = if segment.finality == TranscriptFinality::Partial {
                    text(" · Interim", " · Промежуточно")
                } else {
                    ""
                };
                format!("[{}] {source}{interim}", time(segment.start_time))
            }
            Self::Gap(gap) => {
                let label = text("Audio gap", "Пропуск аудио");
                let seconds = text("s", "с");
                format!(
                    "[{}–{}] {source} · {label} ({:.1} {seconds})",
                    time(gap.start_time),
                    time(gap.end_time),
                    gap.dropped_duration()
                )
            }
        }
    }
}

pub fn ordered_entries<'a>(
    segments: &'a [TranscriptSegment],
    gaps: &'a [AudioDiscontinuity],
) -> Vec<Entry<'a>> {
    let mut entries = segments
        .iter()
        .map(Entry::Speech)
        .chain(gaps.iter().map(Entry::Gap))
        .collect::<Vec<_>>();
    if !gaps.is_empty() {
        entries.sort_by(|a, b| a.start().total_cmp(&b.start()));
    }
    entries
}

/// The most entries that someone who reads further up gets. Every entry is laid
/// out anew with each frame, so even a reader who stays up there for half an
/// hour gets no longer list.
pub const MOST_ENTRIES: usize = 400;

/// Bound panel layout and IPC independently of retained history. The transcript
/// store already orders speech by start time. Gaps can arrive out of order.
pub fn panel_entries(transcript: &TranscriptSlice) -> impl Iterator<Item = Entry<'_>> {
    panel_entries_from(transcript, None)
}

/// The same for someone who reads further up. `first` is when the first entry
/// they saw begins: it stays the first one, and new speech only adds to the
/// end, so the text does not move away from them.
pub fn panel_entries_from(
    transcript: &TranscriptSlice,
    first: Option<f64>,
) -> impl Iterator<Item = Entry<'_>> {
    const LIMIT: usize = 24;
    let segments = &transcript.segments;
    let oldest = |count: usize, held: Option<usize>| {
        let newest = count.saturating_sub(LIMIT);
        held.map_or(newest, |held| held.min(newest))
            .max(count.saturating_sub(MOST_ENTRIES))
    };
    let held = first.map(|first| segments.partition_point(|segment| segment.start_time < first));
    let entries = ordered_entries(&segments[oldest(segments.len(), held)..], &transcript.gaps);
    let held = first.and_then(|first| entries.iter().position(|entry| entry.start() >= first));
    let skip = oldest(entries.len(), held);
    entries.into_iter().skip(skip)
}

pub fn format_transcript(
    transcript: &TranscriptSlice,
    held: Option<Held>,
    markdown: bool,
    language: InterfaceLanguage,
) -> String {
    let text = |english, russian| match language {
        InterfaceLanguage::English => english,
        InterfaceLanguage::Russian => russian,
    };
    let title = text("Meeting transcript", "Транскрипт встречи");
    let mut output = heading(title, held, markdown, language);
    if let Some(note) = missing_start(transcript, language) {
        write!(output, "{note}\n\n").unwrap();
    }
    let prefix = if markdown { "    " } else { "" };
    for entry in ordered_entries(&transcript.segments, &transcript.gaps) {
        writeln!(output, "{prefix}{}", entry.label(language)).unwrap();
        if let Entry::Speech(segment) = entry {
            append_literal_text(&mut output, &segment.text, markdown);
        }
        output.push('\n');
    }
    output
}

pub fn format_summary(
    period: MeetingPeriod,
    content: &str,
    held: Option<Held>,
    markdown: bool,
    language: InterfaceLanguage,
) -> String {
    let (title, period_label) = match language {
        InterfaceLanguage::English => ("Meeting summary", "Period"),
        InterfaceLanguage::Russian => ("Итоги встречи", "Период"),
    };
    let mut output = heading(title, held, markdown, language);
    write!(output, "{period_label} · {}\n\n", period.label()).unwrap();
    append_literal_text(&mut output, content, markdown);
    output
}

fn append_literal_text(output: &mut String, content: &str, markdown: bool) {
    if markdown {
        // Indent every Markdown line, including lines with bare CR endings.
        for line in content
            .split('\n')
            .flat_map(|line| line.strip_suffix('\r').unwrap_or(line).split('\r'))
        {
            writeln!(output, "    {line}").unwrap();
        }
    } else {
        writeln!(output, "{content}").unwrap();
    }
}

fn time(seconds: f64) -> String {
    let seconds = seconds as u64;
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_core::{SegmentId, SourceEpoch};

    fn held(seconds: u64) -> Held {
        Held {
            started: NaiveDateTime::parse_from_str("2026-12-22 09:05", "%Y-%m-%d %H:%M").unwrap(),
            seconds,
        }
    }

    #[test]
    fn a_file_says_which_meeting_it_is_about() {
        let words = |seconds, language| held(seconds).words(language);
        let (english, russian) = (InterfaceLanguage::English, InterfaceLanguage::Russian);
        assert_eq!(
            words(20, english),
            "22 December 2026, 09:05 · under a minute"
        );
        assert_eq!(words(60 * 45, english), "22 December 2026, 09:05 · 45 min");
        assert_eq!(words(60 * 60, english), "22 December 2026, 09:05 · 1 h");
        assert_eq!(
            words(60 * 65, russian),
            "22 декабря 2026, 09:05 · 1 ч 5 мин"
        );
        let transcript = TranscriptSlice::default();
        assert_eq!(
            format_transcript(&transcript, Some(held(60)), true, english),
            "# Meeting transcript\n\n22 December 2026, 09:05 · 1 min\n\n"
        );
        assert_eq!(
            format_transcript(&transcript, Some(held(60)), false, russian),
            "Транскрипт встречи\n22 декабря 2026, 09:05 · 1 мин\n\n"
        );
        // Text that is frozen on screen needs no date.
        assert_eq!(
            format_transcript(&transcript, None, false, english),
            "Meeting transcript\n\n"
        );
    }

    #[test]
    fn the_panel_shows_the_newest_entries_and_keeps_those_someone_reads() {
        let said = |count: usize| TranscriptSlice {
            segments: (0..count)
                .map(|at| TranscriptSegment {
                    id: SegmentId::new(),
                    source: AudioSource::SystemAudio,
                    stream_epoch: SourceEpoch::new(1),
                    sequence: at as u64,
                    start_time: at as f64,
                    end_time: at as f64 + 1.,
                    text: "Hello.".into(),
                    confidence: None,
                    finality: TranscriptFinality::Final,
                    revision: 1,
                })
                .collect::<Vec<_>>()
                .into(),
            ..Default::default()
        };
        let shown = |count, first| {
            let slice = said(count);
            let entries: Vec<_> = panel_entries_from(&slice, first)
                .map(|entry| entry.start())
                .collect();
            (entries.len(), entries[0])
        };
        assert_eq!(shown(30, None), (24, 6.));
        assert_eq!(shown(31, None), (24, 7.));
        assert_eq!(shown(31, Some(6.)), (25, 6.));
        // A line that is gone meanwhile gives its place to the next one.
        assert_eq!(shown(31, Some(5.5)), (25, 6.));
        // Never less than at the end, and never without an end.
        assert_eq!(shown(31, Some(30.)), (24, 7.));
        assert_eq!(shown(900, Some(6.)), (400, 500.));
    }

    #[test]
    fn only_a_dropped_beginning_is_named_and_with_its_length() {
        let (english, russian) = (InterfaceLanguage::English, InterfaceLanguage::Russian);
        let transcript = |minutes: f64, context_limited| TranscriptSlice {
            segments: vec![TranscriptSegment {
                id: SegmentId::new(),
                source: AudioSource::SystemAudio,
                stream_epoch: SourceEpoch::new(1),
                sequence: 0,
                start_time: minutes * 60.,
                end_time: minutes * 60. + 1.,
                text: "Hello.".into(),
                confidence: None,
                finality: TranscriptFinality::Final,
                revision: 1,
            }]
            .into(),
            context_limited,
            ..Default::default()
        };
        assert_eq!(missing_start(&transcript(12., false), english), None);
        for (minutes, en, ru) in [
            (
                0.5,
                "The beginning may be missing.",
                "Начало могло не войти.",
            ),
            (
                1.5,
                "The first minute is not included.",
                "Первая минута не вошла.",
            ),
            (
                12.2,
                "The first 12 minutes are not included.",
                "Первые 12 минут не вошли.",
            ),
            (
                21.,
                "The first 21 minutes are not included.",
                "Первая 21 минута не вошла.",
            ),
            (
                43.,
                "The first 43 minutes are not included.",
                "Первые 43 минуты не вошли.",
            ),
        ] {
            let transcript = transcript(minutes, true);
            assert_eq!(missing_start(&transcript, english).as_deref(), Some(en));
            assert_eq!(missing_start(&transcript, russian).as_deref(), Some(ru));
        }
    }
}
