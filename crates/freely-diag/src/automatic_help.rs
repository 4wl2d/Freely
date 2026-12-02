use super::{DiagnosticEvent, DiagnosticField, DiagnosticName, DiagnosticRecorder};
use freely_core::AudioSource;
use serde::Serialize;
use uuid::Uuid;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomaticHelpTrace {
    schema_version: u8,
    session_id: Uuid,
    trace_complete: bool,
    session_start: Option<CaptureBoundary>,
    session_stop: Option<CaptureBoundary>,
    automatic_help: Vec<Admission>,
    answer_timing: Vec<AnswerTiming>,
    #[serde(skip_serializing_if = "Option::is_none")]
    transcript_timing: Option<Vec<TranscriptTiming>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CaptureBoundary {
    record_id: u64,
    capture_clock_seconds: f64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Admission {
    record_id: u64,
    generation_id: Uuid,
    question_id: Uuid,
    revision: u64,
    capture_clock_seconds: f64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AnswerTiming {
    generation_id: Uuid,
    event: DiagnosticName,
    #[serde(flatten)]
    boundary: CaptureBoundary,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TranscriptTiming {
    segment_id: Uuid,
    revision: u64,
    source: AudioSource,
    event: DiagnosticName,
    audio_end_session_seconds: f64,
    #[serde(flatten)]
    boundary: CaptureBoundary,
}

impl DiagnosticRecorder {
    /// Extract a single ended session without exporting the general diagnostic ring.
    pub fn automatic_help_trace(&self, session_id: Uuid) -> AutomaticHelpTrace {
        let state = self.state.lock();
        let mut trace = AutomaticHelpTrace {
            schema_version: 1,
            session_id,
            trace_complete: false,
            session_start: None,
            session_stop: None,
            automatic_help: Vec::new(),
            answer_timing: Vec::new(),
            transcript_timing: state.verbose.then_some(Vec::new()),
        };
        let mut valid = true;
        // Retention is a contiguous suffix. With both boundaries present,
        // no recorded event inside the interval was evicted.
        let (earlier, later) = state.ring.split_at(state.cursor);
        for event in later
            .iter()
            .chain(earlier)
            .filter(|event| event.scope.session == Some(session_id))
        {
            match event.name {
                DiagnosticName::SessionStarted => {
                    let boundary = capture_boundary(event);
                    valid &= boundary.is_some() && trace.session_start.is_none();
                    trace.session_start = boundary;
                }
                DiagnosticName::SessionStopped => {
                    let boundary = capture_boundary(event);
                    valid &= boundary.is_some() && trace.session_stop.is_none();
                    trace.session_stop = boundary;
                }
                DiagnosticName::AutomaticHelpAdmitted => match admission(event) {
                    Some(admission) => trace.automatic_help.push(admission),
                    None => valid = false,
                },
                DiagnosticName::GenerationProviderRequestAdmitted
                | DiagnosticName::GenerationProviderFirstText
                | DiagnosticName::GenerationFirstText => match answer_timing(event) {
                    Some(timing) => trace.answer_timing.push(timing),
                    None => valid = false,
                },
                DiagnosticName::TranscriptPartial | DiagnosticName::TranscriptFinal => {
                    if let Some(timings) = &mut trace.transcript_timing {
                        match transcript_timing(event) {
                            Some(timing) => timings.push(timing),
                            None => valid = false,
                        }
                    }
                }
                _ => {}
            }
        }
        drop(state);
        trace.trace_complete = valid
            && trace
                .session_start
                .as_ref()
                .zip(trace.session_stop.as_ref())
                .is_some_and(|(start, stop)| {
                    let within_session = |record_id, clock| {
                        start.record_id < record_id
                            && record_id < stop.record_id
                            && (start.capture_clock_seconds..=stop.capture_clock_seconds)
                                .contains(&clock)
                    };
                    start.record_id < stop.record_id
                        && start.capture_clock_seconds <= stop.capture_clock_seconds
                        && trace.automatic_help.iter().all(|event| {
                            within_session(event.record_id, event.capture_clock_seconds)
                        })
                        && trace.answer_timing.iter().all(|timing| {
                            within_session(
                                timing.boundary.record_id,
                                timing.boundary.capture_clock_seconds,
                            )
                        })
                        && trace.transcript_timing.iter().flatten().all(|timing| {
                            within_session(
                                timing.boundary.record_id,
                                timing.boundary.capture_clock_seconds,
                            )
                        })
                });
        trace
    }
}

fn capture_boundary(event: &DiagnosticEvent) -> Option<CaptureBoundary> {
    Some(CaptureBoundary {
        record_id: event.id,
        capture_clock_seconds: capture_clock(event)?,
    })
}

fn answer_timing(event: &DiagnosticEvent) -> Option<AnswerTiming> {
    Some(AnswerTiming {
        generation_id: event.scope.request?,
        event: event.name,
        boundary: capture_boundary(event)?,
    })
}

fn transcript_timing(event: &DiagnosticEvent) -> Option<TranscriptTiming> {
    Some(TranscriptTiming {
        segment_id: event
            .fields
            .get(DiagnosticField::SegmentId.raw_value())?
            .parse()
            .ok()?,
        revision: event
            .fields
            .get(DiagnosticField::Revision.raw_value())?
            .parse()
            .ok()?,
        source: event.scope.source?,
        event: event.name,
        audio_end_session_seconds: nonnegative_number(
            event,
            DiagnosticField::AudioEndSessionSeconds,
        )?,
        boundary: capture_boundary(event)?,
    })
}

fn admission(event: &DiagnosticEvent) -> Option<Admission> {
    Some(Admission {
        record_id: event.id,
        generation_id: event.scope.request?,
        question_id: event
            .fields
            .get(DiagnosticField::QuestionId.raw_value())?
            .parse()
            .ok()?,
        revision: event
            .fields
            .get(DiagnosticField::Revision.raw_value())?
            .parse()
            .ok()?,
        capture_clock_seconds: capture_clock(event)?,
    })
}

fn capture_clock(event: &DiagnosticEvent) -> Option<f64> {
    nonnegative_number(event, DiagnosticField::CaptureClockSeconds)
}

fn nonnegative_number(event: &DiagnosticEvent, field: DiagnosticField) -> Option<f64> {
    let seconds: f64 = event.fields.get(field.raw_value())?.parse().ok()?;
    (seconds.is_finite() && seconds >= 0.0).then_some(seconds)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DiagnosticLevel, DiagnosticScope, DiagnosticValue};

    #[test]
    fn exports_only_the_selected_session_and_flags_an_evicted_start() {
        let recorder = DiagnosticRecorder::new(4, false);
        let session = Uuid::from_u128(1);
        let other_session = Uuid::from_u128(2);
        let question = Uuid::from_u128(3);
        let request = Uuid::from_u128(4);
        let record = |name, owner, clock| {
            recorder.record(
                name,
                DiagnosticLevel::Info,
                DiagnosticScope {
                    session: Some(owner),
                    request: Some(request),
                    source: None,
                },
                &[
                    (DiagnosticField::QuestionId, DiagnosticValue::id(question)),
                    (DiagnosticField::Revision, DiagnosticValue::int(2)),
                    (
                        DiagnosticField::CaptureClockSeconds,
                        DiagnosticValue::number(clock),
                    ),
                ],
                None,
            );
        };
        record(DiagnosticName::SessionStarted, session, 1000.0);
        record(DiagnosticName::AutomaticHelpAdmitted, other_session, 1000.1);
        record(DiagnosticName::AutomaticHelpAdmitted, session, 1000.2);
        record(DiagnosticName::SessionStopped, session, 1001.0);

        let trace = recorder.automatic_help_trace(session);
        assert!(trace.trace_complete);
        let encoded = serde_json::to_value(trace).unwrap();
        assert!(encoded.get("transcriptTiming").is_none());
        assert_eq!(encoded["sessionStart"]["captureClockSeconds"], 1000.0);
        assert_eq!(encoded["sessionStop"]["captureClockSeconds"], 1001.0);
        assert_eq!(
            encoded["automaticHelp"],
            serde_json::json!([{
                "recordId": 3,
                "generationId": request,
                "questionId": question,
                "revision": 2,
                "captureClockSeconds": 1000.2,
            }]),
        );

        record(DiagnosticName::SessionStopped, other_session, 1001.2);
        let truncated = recorder.automatic_help_trace(session);
        assert!(!truncated.trace_complete);
        assert!(truncated.session_start.is_none());
        assert!(truncated.session_stop.is_some());
        assert_eq!(truncated.automatic_help.len(), 1);
    }

    #[test]
    fn exports_ordered_answer_stages_for_the_selected_session() {
        let recorder = DiagnosticRecorder::new(8, false);
        let session = Uuid::from_u128(1);
        let other_session = Uuid::from_u128(2);
        let generation = Uuid::from_u128(3);
        let record = |name, owner, clock| {
            recorder.record(
                name,
                DiagnosticLevel::Info,
                DiagnosticScope {
                    session: Some(owner),
                    request: Some(generation),
                    source: None,
                },
                &[(
                    DiagnosticField::CaptureClockSeconds,
                    DiagnosticValue::number(clock),
                )],
                None,
            );
        };
        record(DiagnosticName::SessionStarted, session, 1000.0);
        record(
            DiagnosticName::GenerationProviderRequestAdmitted,
            session,
            1000.1,
        );
        record(
            DiagnosticName::GenerationProviderFirstText,
            other_session,
            1000.2,
        );
        record(DiagnosticName::GenerationProviderFirstText, session, 1000.3);
        record(DiagnosticName::GenerationFirstText, session, 1000.4);
        record(DiagnosticName::SessionStopped, session, 1001.0);

        let trace = recorder.automatic_help_trace(session);
        assert!(trace.trace_complete);
        let report = serde_json::to_value(trace).unwrap();
        assert_eq!(
            report["answerTiming"],
            serde_json::json!([
                { "recordId": 2, "generationId": generation, "event": "llm.provider_request_admitted", "captureClockSeconds": 1000.1 },
                { "recordId": 4, "generationId": generation, "event": "llm.provider_first_text", "captureClockSeconds": 1000.3 },
                { "recordId": 5, "generationId": generation, "event": "llm.first_text_published", "captureClockSeconds": 1000.4 },
            ]),
        );
    }

    #[test]
    fn exports_partial_and_final_transcript_revisions_with_session_clock_bounds() {
        use DiagnosticLevel::{Debug, Info};
        use DiagnosticName::{SessionStarted, SessionStopped, TranscriptFinal, TranscriptPartial};

        let recorder = DiagnosticRecorder::new(8, true);
        let session = Uuid::from_u128(1);
        let other_session = Uuid::from_u128(2);
        let segment = Uuid::from_u128(0xabcd);
        let record = |name, level, owner, clock, revision, audio_end| {
            recorder.record(
                name,
                level,
                DiagnosticScope {
                    session: Some(owner),
                    request: None,
                    source: Some(AudioSource::SystemAudio),
                },
                &[
                    (DiagnosticField::SegmentId, DiagnosticValue::id(segment)),
                    (DiagnosticField::Revision, DiagnosticValue::int(revision)),
                    (
                        DiagnosticField::CaptureClockSeconds,
                        DiagnosticValue::number(clock),
                    ),
                    (
                        DiagnosticField::AudioEndSessionSeconds,
                        DiagnosticValue::number(audio_end),
                    ),
                ],
                None,
            );
        };
        record(SessionStarted, Info, session, 1000.0, 0, 0.0);
        record(TranscriptPartial, Debug, session, 1000.4, 1, 0.2);
        record(TranscriptFinal, Debug, other_session, 1000.6, 2, 0.3);
        record(TranscriptFinal, Debug, session, 1000.8, 2, 0.4);
        record(SessionStopped, Info, session, 1001.0, 0, 0.0);

        let trace = recorder.automatic_help_trace(session);
        assert!(trace.trace_complete);
        let report = serde_json::to_value(trace).unwrap();
        assert_eq!(
            report["transcriptTiming"],
            serde_json::json!([
                { "recordId": 2, "segmentId": segment, "revision": 1, "source": "systemAudio", "event": "transcript.partial", "captureClockSeconds": 1000.4, "audioEndSessionSeconds": 0.2 },
                { "recordId": 4, "segmentId": segment, "revision": 2, "source": "systemAudio", "event": "transcript.final", "captureClockSeconds": 1000.8, "audioEndSessionSeconds": 0.4 },
            ]),
        );

        record(TranscriptFinal, Debug, session, 1001.1, 3, 0.4);
        assert!(!recorder.automatic_help_trace(session).trace_complete);
    }
}
