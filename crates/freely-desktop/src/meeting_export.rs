//! Localized, literal rendering for both native export dialogs.
use freely_app::TranscriptSlice;
use freely_core::{
    AudioDiscontinuity, AudioSource, MeetingPeriod, TranscriptFinality, TranscriptSegment,
};
use freely_storage::InterfaceLanguage;
use std::fmt::Write as _;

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
        let source = match source {
            AudioSource::LocalUser => text("Microphone", "Микрофон"),
            AudioSource::SystemAudio => text("Meeting audio", "Звук встречи"),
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

fn ordered_entries<'a>(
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

/// Bound panel layout and IPC independently of retained history. The transcript
/// store already orders speech by start time. Gaps can arrive out of order.
pub fn panel_entries(transcript: &TranscriptSlice) -> impl Iterator<Item = Entry<'_>> {
    const LIMIT: usize = 24;
    let segments = &transcript.segments;
    let entries = ordered_entries(
        &segments[segments.len().saturating_sub(LIMIT)..],
        &transcript.gaps,
    );
    let skip = entries.len().saturating_sub(LIMIT);
    entries.into_iter().skip(skip)
}

pub fn format_transcript(
    transcript: &TranscriptSlice,
    markdown: bool,
    language: InterfaceLanguage,
) -> String {
    let text = |english, russian| match language {
        InterfaceLanguage::English => english,
        InterfaceLanguage::Russian => russian,
    };
    let title = text("Retained meeting excerpt", "Сохранённый фрагмент встречи");
    let note = if transcript.context_limited {
        text(
            "Older conversation may have been evicted.",
            "Часть предыдущих реплик могла быть удалена.",
        )
    } else {
        text(
            "Excerpt from the currently retained transcript.",
            "Фрагмент доступного транскрипта встречи.",
        )
    };
    let prefix = if markdown { "    " } else { "" };
    let mut output = if markdown {
        format!("# {title}\n\n{note}\n\n")
    } else {
        format!("{title}\n{note}\n\n")
    };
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
    markdown: bool,
    language: InterfaceLanguage,
) -> String {
    let (title, period_label) = match language {
        InterfaceLanguage::English => ("Generated meeting summary", "Period"),
        InterfaceLanguage::Russian => ("Сгенерированные итоги встречи", "Период"),
    };
    let heading = if markdown { "# " } else { "" };
    let mut output = format!(
        "{heading}{title}\n\n{period_label} · {}\n\n",
        period.label()
    );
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
