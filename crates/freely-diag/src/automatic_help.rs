use super::{DiagnosticEvent, DiagnosticField, DiagnosticName, DiagnosticRecorder};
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

impl DiagnosticRecorder {
    /// Extract a single ended session without exporting the general diagnostic ring.
    pub fn automatic_help_trace(&self, session_id: Uuid) -> AutomaticHelpTrace {
        let mut trace = AutomaticHelpTrace {
            schema_version: 1,
            session_id,
            trace_complete: false,
            session_start: None,
            session_stop: None,
            automatic_help: Vec::new(),
        };
        let mut valid = true;
        let state = self.state.lock();
        // Retention is a contiguous suffix. With both boundaries present,
        // no matching Info-level event inside the interval was evicted.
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
                    start.record_id < stop.record_id
                        && start.capture_clock_seconds <= stop.capture_clock_seconds
                        && trace.automatic_help.iter().all(|event| {
                            start.record_id < event.record_id
                                && event.record_id < stop.record_id
                                && (start.capture_clock_seconds..=stop.capture_clock_seconds)
                                    .contains(&event.capture_clock_seconds)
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
    let seconds: f64 = event
        .fields
        .get(DiagnosticField::CaptureClockSeconds.raw_value())?
        .parse()
        .ok()?;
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
}
