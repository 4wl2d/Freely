use freely_app::{AppStateSlices, TranscriptSlice};
use freely_core::{
    AudioDiscontinuity, AudioSource, SessionPhase, TranscriptFinality, TranscriptSegment,
};
use freely_mac_host::protocol::{
    MeetingLanguage, TranscriptExport, TranscriptExportError, TranscriptExportFormat,
};
use objc2::rc::autoreleasepool;
use objc2_foundation::{NSString, NSUTF8StringEncoding, NSURL};
use std::fmt::Write as _;
use std::path::Path;

pub fn save(
    slices: &AppStateSlices,
    export: &TranscriptExport,
) -> Result<(), TranscriptExportError> {
    let valid_session = {
        let current = slices.session_status.borrow();
        matches!(
            current.phase,
            SessionPhase::Running | SessionPhase::Paused | SessionPhase::Recovering
        ) && current
            .session_id
            .is_some_and(|id| id.to_string() == export.session_id)
    };
    if !valid_session {
        return Err(TranscriptExportError::Unavailable);
    }
    let transcript = slices.transcript.borrow().clone();
    if transcript.segments.is_empty() && transcript.gaps.is_empty() {
        return Err(TranscriptExportError::Unavailable);
    }
    if !valid_destination(&export.destination, export.format) {
        return Err(TranscriptExportError::Destination);
    }
    let text = format_transcript(&transcript, export.format, export.language);
    autoreleasepool(|_| {
        let url = NSURL::fileURLWithPath(&NSString::from_str(&export.destination));
        NSString::from_str(&text)
            .writeToURL_atomically_encoding_error(&url, true, NSUTF8StringEncoding)
            .map_err(|_| TranscriptExportError::WriteFailed)
    })
}

fn valid_destination(destination: &str, format: TranscriptExportFormat) -> bool {
    let path = Path::new(destination);
    path.is_absolute()
        && !destination.contains('\0')
        && path
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case(format.extension()))
}

enum Entry<'a> {
    Speech(&'a TranscriptSegment),
    Gap(&'a AudioDiscontinuity),
}

impl Entry<'_> {
    fn start(&self) -> f64 {
        match self {
            Self::Speech(segment) => segment.start_time,
            Self::Gap(gap) => gap.start_time,
        }
    }
}

fn format_transcript(
    transcript: &TranscriptSlice,
    format: TranscriptExportFormat,
    language: MeetingLanguage,
) -> String {
    let text = |english, russian| match language {
        MeetingLanguage::English => english,
        MeetingLanguage::Russian => russian,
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
    let prefix = match format {
        TranscriptExportFormat::Text => "",
        TranscriptExportFormat::Markdown => "    ",
    };
    let mut output = match format {
        TranscriptExportFormat::Text => format!("{title}\n{note}\n\n"),
        TranscriptExportFormat::Markdown => format!("# {title}\n\n{note}\n\n"),
    };
    let source_label = |source| match source {
        AudioSource::LocalUser => text("Microphone", "Микрофон"),
        AudioSource::SystemAudio => text("Meeting audio", "Звук встречи"),
    };
    let mut entries = transcript
        .segments
        .iter()
        .map(Entry::Speech)
        .chain(transcript.gaps.iter().map(Entry::Gap))
        .collect::<Vec<_>>();
    entries.sort_by(|a, b| a.start().total_cmp(&b.start()));
    for entry in entries {
        match entry {
            Entry::Speech(segment) => {
                let interim = if segment.finality == TranscriptFinality::Partial {
                    text(" · Interim", " · Промежуточно")
                } else {
                    ""
                };
                writeln!(
                    output,
                    "{prefix}[{}] {}{interim}",
                    time(segment.start_time),
                    source_label(segment.source)
                )
                .unwrap();
                if format == TranscriptExportFormat::Markdown {
                    // Indent every Markdown line, including lines with bare CR endings.
                    for line in segment
                        .text
                        .split('\n')
                        .flat_map(|line| line.strip_suffix('\r').unwrap_or(line).split('\r'))
                    {
                        writeln!(output, "{prefix}{line}").unwrap();
                    }
                } else {
                    writeln!(output, "{}", segment.text).unwrap();
                }
            }
            Entry::Gap(gap) => {
                let label = text("Audio gap", "Пропуск аудио");
                let seconds = text("s", "с");
                writeln!(
                    output,
                    "{prefix}[{}–{}] {} · {label} ({:.1} {seconds})",
                    time(gap.start_time),
                    time(gap.end_time),
                    source_label(gap.source),
                    gap.dropped_duration()
                )
                .unwrap();
            }
        }
        output.push('\n');
    }
    output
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
    use freely_core::{DiscontinuityCause, SegmentId, SessionId, SourceEpoch};

    fn segment(index: u64, text: String) -> TranscriptSegment {
        TranscriptSegment {
            id: SegmentId::new(),
            source: if index == 0 {
                AudioSource::LocalUser
            } else {
                AudioSource::SystemAudio
            },
            stream_epoch: SourceEpoch::new(1),
            sequence: index,
            start_time: index as f64 * 2.0,
            end_time: index as f64 * 2.0 + 1.0,
            text,
            confidence: None,
            finality: if index == 0 {
                TranscriptFinality::Partial
            } else {
                TranscriptFinality::Final
            },
            revision: 1,
        }
    }

    #[test]
    fn exports_all_retained_text_and_gaps_with_literal_markdown() {
        const SPOKEN_MARKDOWN: &str = "[Слова](https://example.com)\r<img src=\"x\">\r\n<iframe>";
        let first = format!("{}\n{SPOKEN_MARKDOWN}", "слова ".repeat(200));
        let mut segments = vec![segment(0, first.clone())];
        segments.extend((1..26).map(|index| segment(index, format!("Speech {index}"))));
        let transcript = TranscriptSlice {
            segments: segments.into(),
            gaps: vec![AudioDiscontinuity {
                source: AudioSource::SystemAudio,
                stream_epoch: SourceEpoch::new(1),
                start_time: 1.0,
                end_time: 2.0,
                cause: DiscontinuityCause::Overflow,
                lost_duration: Some(0.4),
            }],
            context_limited: true,
            ..Default::default()
        };
        let plain = format_transcript(
            &transcript,
            TranscriptExportFormat::Text,
            MeetingLanguage::English,
        );
        assert!(plain.contains(&first) && plain.contains("Speech 25"));
        assert!(plain.contains("[00:00:00] Microphone · Interim"));
        let gap = plain
            .find("[00:00:01–00:00:02] Meeting audio · Audio gap (0.4 s)")
            .unwrap();
        assert!(gap > plain.find(SPOKEN_MARKDOWN).unwrap());
        assert!(gap < plain.find("Speech 1").unwrap());

        let markdown = format_transcript(
            &transcript,
            TranscriptExportFormat::Markdown,
            MeetingLanguage::Russian,
        );
        assert!(markdown.starts_with("# Сохранённый фрагмент встречи\n"));
        assert!(markdown.contains("Часть предыдущих реплик могла быть удалена."));
        for line in SPOKEN_MARKDOWN
            .split(['\r', '\n'])
            .filter(|line| !line.is_empty())
        {
            assert!(markdown
                .lines()
                .any(|rendered| rendered == format!("    {line}")));
        }
    }

    #[test]
    fn validates_session_and_format_before_writing_utf8() {
        let session_id = SessionId::new().raw_value();
        let directory = std::env::temp_dir().join(format!("freely-export-{session_id}"));
        std::fs::create_dir(&directory).unwrap();
        let destination = directory.join("Фрагмент.txt");
        let slices = AppStateSlices::new();
        slices.session_status.send_modify(|status| {
            status.phase = SessionPhase::Running;
            status.session_id = Some(session_id);
        });
        slices.transcript.send_modify(|transcript| {
            transcript.segments = vec![segment(0, "Привет".into())].into();
        });
        let mut export = TranscriptExport {
            session_id: SessionId::new().raw_value().to_string(),
            format: TranscriptExportFormat::Text,
            language: MeetingLanguage::Russian,
            destination: destination.to_str().unwrap().into(),
        };
        assert_eq!(
            save(&slices, &export),
            Err(TranscriptExportError::Unavailable)
        );
        assert!(!destination.exists());
        export.session_id = session_id.to_string();
        export.format = TranscriptExportFormat::Markdown;
        assert_eq!(
            save(&slices, &export),
            Err(TranscriptExportError::Destination)
        );
        assert!(!destination.exists());
        export.format = TranscriptExportFormat::Text;
        export.destination = directory
            .join("missing/Фрагмент.txt")
            .to_str()
            .unwrap()
            .into();
        assert_eq!(
            save(&slices, &export),
            Err(TranscriptExportError::WriteFailed)
        );
        export.destination = destination.to_str().unwrap().into();
        assert_eq!(save(&slices, &export), Ok(()));
        assert!(std::fs::read_to_string(&destination)
            .unwrap()
            .contains("Привет"));
        std::fs::remove_file(destination).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }
}
