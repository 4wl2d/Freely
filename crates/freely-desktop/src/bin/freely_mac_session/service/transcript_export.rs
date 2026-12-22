//! Export reviewed meeting content and prepare the bounded transcript excerpt.

use freely_app::{AppStateSlices, TranscriptSlice, WrittenSummary};
use freely_core::{AudioSource, SessionPhase, TranscriptFinality};
use freely_desktop::macos_export::ExportDestination;
use freely_desktop::meeting_export::{
    format_summary, format_transcript, panel_entries, Entry, Held,
};
use freely_mac_host::protocol::{
    ExportDocument, MeetingAudioSource, MeetingLanguage, SummaryExport, TranscriptDetail,
    TranscriptExport, TranscriptExportError, TranscriptExportFormat, TranscriptLine,
    TranscriptSceneIdentity, TranscriptTiming,
};
use freely_storage::InterfaceLanguage;
use std::time::SystemTime;

/// Names the summary that the End page can save.
pub(super) fn summary_target(summary: &WrittenSummary, session_id: &str) -> SummaryExport {
    SummaryExport {
        session_id: session_id.to_string(),
        answer_id: summary.generation.raw_value().to_string(),
        period_label: summary.period.label(),
    }
}

pub fn save(
    slices: &AppStateSlices,
    started: SystemTime,
    export: &TranscriptExport,
) -> Result<(), TranscriptExportError> {
    let (valid_session, seconds) = {
        let current = slices.session_status.borrow();
        let valid = matches!(
            current.phase,
            SessionPhase::Running | SessionPhase::Paused | SessionPhase::Recovering
        ) && current
            .session_id
            .is_some_and(|id| id.to_string() == export.session_id);
        (valid, current.elapsed_seconds)
    };
    if !valid_session {
        return Err(TranscriptExportError::Unavailable);
    }
    let destination = ExportDestination::new(&export.destination, export.format.extension())?;
    let language = match export.language {
        MeetingLanguage::English => InterfaceLanguage::English,
        MeetingLanguage::Russian => InterfaceLanguage::Russian,
    };
    let markdown = export.format == TranscriptExportFormat::Markdown;
    let held = Held::new(started, seconds);
    let transcript = |held| {
        let transcript = slices.transcript.borrow().clone();
        if transcript.segments.is_empty() && transcript.gaps.is_empty() {
            return Err(TranscriptExportError::Unavailable);
        }
        Ok(format_transcript(&transcript, held, markdown, language))
    };
    let summary = |answer_id: &str| {
        let answer = slices.answer.borrow();
        let summary = answer
            .written_summary
            .as_ref()
            .filter(|summary| summary.generation.raw_value().to_string() == answer_id)
            .ok_or(TranscriptExportError::Unavailable)?;
        Ok(format_summary(
            summary.period,
            &summary.text,
            Some(held),
            markdown,
            language,
        ))
    };
    let text = match &export.document {
        ExportDocument::Transcript => transcript(Some(held))?,
        ExportDocument::TranscriptWithSummary { answer_id } => {
            format!("{}\n{}", summary(answer_id)?, transcript(None)?)
        }
        ExportDocument::Summary { answer_id } => summary(answer_id)?,
    };
    destination.write_utf8(&text)
}

pub(super) fn panel_excerpt(
    transcript: &TranscriptSlice,
    trace_scene: bool,
) -> Vec<TranscriptLine> {
    panel_entries(transcript)
        .map(|entry| {
            let start_seconds = entry.start() as u64;
            let (source, text, detail, scene) = match entry {
                Entry::Speech(segment) => (
                    segment.source,
                    super::snapshot::limited(&segment.text, 1024).to_owned(),
                    if segment.finality == TranscriptFinality::Partial {
                        TranscriptDetail::Interim
                    } else {
                        TranscriptDetail::Final
                    },
                    trace_scene.then(|| TranscriptSceneIdentity {
                        segment_id: segment.id.raw_value().to_string(),
                        revision: segment.revision,
                        final_text: segment.finality == TranscriptFinality::Final,
                    }),
                ),
                Entry::Gap(gap) => (
                    gap.source,
                    String::new(),
                    TranscriptDetail::Gap {
                        end_seconds: gap.end_time as u64,
                        lost_tenths: (gap.dropped_duration() * 10.0).round() as u64,
                    },
                    None,
                ),
            };
            TranscriptLine {
                source: source.label().into(),
                text,
                timing: Some(TranscriptTiming {
                    source: match source {
                        AudioSource::LocalUser => MeetingAudioSource::Microphone,
                        AudioSource::SystemAudio => MeetingAudioSource::SystemAudio,
                    },
                    start_seconds,
                    detail,
                }),
                scene,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_core::{
        AudioDiscontinuity, DiscontinuityCause, GenerationId, MeetingPeriod, SegmentId, SessionId,
        SourceEpoch, TranscriptSegment,
    };
    use std::time::Duration;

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
    fn panel_orders_gaps_and_interim_speech_without_exceeding_its_bound() {
        let mut transcript = TranscriptSlice {
            segments: vec![segment(0, "я".repeat(800)), segment(1, "next".into())].into(),
            gaps: vec![AudioDiscontinuity {
                source: AudioSource::SystemAudio,
                stream_epoch: SourceEpoch::new(1),
                start_time: 1.0,
                end_time: 2.0,
                cause: DiscontinuityCause::Overflow,
                lost_duration: Some(0.4),
            }],
            ..Default::default()
        };
        let rows = panel_excerpt(&transcript, false);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].text.len(), 1024);
        assert_eq!(rows[0].timing.unwrap().detail, TranscriptDetail::Interim);
        assert_eq!(
            rows[1].timing.unwrap().detail,
            TranscriptDetail::Gap {
                end_seconds: 2,
                lost_tenths: 4,
            }
        );
        assert_eq!(rows[2].text, "next");
        assert!(rows.iter().all(|line| line.scene.is_none()));
        let traced = panel_excerpt(&transcript, true);
        assert!(!traced[0].scene.as_ref().unwrap().final_text);
        assert!(traced[1].scene.is_none());
        assert!(traced[2].scene.as_ref().unwrap().final_text);

        transcript.segments = (0..100)
            .map(|i| segment(i, i.to_string()))
            .collect::<Vec<_>>()
            .into();
        let rows = panel_excerpt(&transcript, false);
        assert_eq!(rows.len(), 24);
        assert_eq!(rows[0].text, "76");
        assert_eq!(rows[23].text, "99");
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
        let plain = format_transcript(&transcript, None, false, InterfaceLanguage::English);
        assert!(plain.contains(&first) && plain.contains("Speech 25"));
        assert!(plain.contains("[00:00:00] You · Interim"));
        let gap = plain
            .find("[00:00:01–00:00:02] Others · Audio gap (0.4 s)")
            .unwrap();
        assert!(gap > plain.find(SPOKEN_MARKDOWN).unwrap());
        assert!(gap < plain.find("Speech 1").unwrap());

        let markdown = format_transcript(&transcript, None, true, InterfaceLanguage::Russian);
        assert!(markdown.starts_with("# Транскрипт встречи\n"));
        assert!(markdown.contains("Начало могло не войти."));
        assert!(markdown.contains("[00:00:00] Вы · Промежуточно"));
        assert!(markdown.contains("[00:00:01–00:00:02] Собеседники · Пропуск аудио (0.4 с)"));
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
            document: ExportDocument::Transcript,
            format: TranscriptExportFormat::Text,
            language: MeetingLanguage::Russian,
            destination: destination.to_str().unwrap().into(),
        };
        assert_eq!(
            save(&slices, SystemTime::now(), &export),
            Err(TranscriptExportError::Unavailable)
        );
        assert!(!destination.exists());
        export.session_id = session_id.to_string();
        export.format = TranscriptExportFormat::Markdown;
        assert_eq!(
            save(&slices, SystemTime::now(), &export),
            Err(TranscriptExportError::Destination)
        );
        assert!(!destination.exists());
        export.format = TranscriptExportFormat::Text;
        export.document = ExportDocument::Summary {
            answer_id: GenerationId::new().raw_value().to_string(),
        };
        assert_eq!(
            save(&slices, SystemTime::now(), &export),
            Err(TranscriptExportError::Unavailable)
        );
        // A file never misses the summary it was said to hold.
        export.document = ExportDocument::TranscriptWithSummary {
            answer_id: GenerationId::new().raw_value().to_string(),
        };
        assert_eq!(
            save(&slices, SystemTime::now(), &export),
            Err(TranscriptExportError::Unavailable)
        );
        assert!(!destination.exists());
        export.document = ExportDocument::Transcript;
        export.destination = directory
            .join("missing/Фрагмент.txt")
            .to_str()
            .unwrap()
            .into();
        assert_eq!(
            save(&slices, SystemTime::now(), &export),
            Err(TranscriptExportError::WriteFailed)
        );
        export.destination = destination.to_str().unwrap().into();
        assert_eq!(save(&slices, SystemTime::now(), &export), Ok(()));
        assert!(std::fs::read_to_string(&destination)
            .unwrap()
            .contains("Привет"));
        std::fs::remove_file(destination).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn a_written_summary_can_be_saved_after_a_newer_answer_took_its_place() {
        let summary = WrittenSummary {
            generation: GenerationId::new(),
            period: MeetingPeriod::trailing(Duration::from_secs(90), Duration::from_secs(60)),
            text: "The rollout starts in March.".into(),
        };
        let session_id = SessionId::new().raw_value();
        let directory = std::env::temp_dir().join(format!("freely-summary-{session_id}"));
        std::fs::create_dir(&directory).unwrap();
        let destination = directory.join("Summary.txt");
        let slices = AppStateSlices::new();
        slices.session_status.send_modify(|status| {
            status.phase = SessionPhase::Running;
            status.session_id = Some(session_id);
            status.elapsed_seconds = 125.;
        });
        // The page may show a newer answer by now.
        slices.answer.send_modify(|answer| {
            answer.written_summary = Some(std::sync::Arc::new(summary.clone()));
        });
        let mut export = TranscriptExport {
            session_id: session_id.to_string(),
            document: ExportDocument::Summary {
                answer_id: summary_target(&summary, &session_id.to_string()).answer_id,
            },
            format: TranscriptExportFormat::Text,
            language: MeetingLanguage::English,
            destination: destination.to_str().unwrap().into(),
        };
        let started = SystemTime::now();
        assert_eq!(save(&slices, started, &export), Ok(()));
        let file = std::fs::read_to_string(&destination).unwrap();
        assert!(file.starts_with("Meeting summary\n"));
        assert!(file.contains(" · 2 min\n\nPeriod · 00:30–01:30\n\n"));
        assert!(file.ends_with("The rollout starts in March.\n"));
        // Another summary than the chosen one is never written.
        export.document = ExportDocument::Summary {
            answer_id: GenerationId::new().raw_value().to_string(),
        };
        assert_eq!(
            save(&slices, started, &export),
            Err(TranscriptExportError::Unavailable)
        );
        std::fs::remove_file(destination).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn summary_marks_the_period_and_preserves_literal_utf8() {
        let period = MeetingPeriod::trailing(Duration::from_secs(90), Duration::from_secs(60));
        let summary = "Решение принято.\r![remote](https://example.com/fixture)\r\n<iframe>";
        let plain = format_summary(period, summary, None, false, InterfaceLanguage::English);
        assert_eq!(
            plain,
            format!("Meeting summary\n\nPeriod · 00:30–01:30\n\n{summary}\n")
        );
        let markdown = format_summary(period, summary, None, true, InterfaceLanguage::Russian);
        assert_eq!(markdown, "# Итоги встречи\n\nПериод · 00:30–01:30\n\n    Решение принято.\n    ![remote](https://example.com/fixture)\n    <iframe>\n");
    }
}
