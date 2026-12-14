//! Bounded, content-free diagnostics for one authenticated Windows meeting.

use freely_diag::{
    DiagnosticLevel, DiagnosticName, DiagnosticScope, DiagnosticSnapshot, DiagnosticTiming,
    FREELY_LOG,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use uuid::Uuid;

const MAX_EVENTS: usize = 128;
const MAX_TIMINGS: usize = 64;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Recording {
    session_id: Uuid,
    run_id: Uuid,
    total_recorded: u64,
    suppressed_debug: u64,
    events: Vec<Event>,
    timings: Vec<DiagnosticTiming>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Event {
    id: u64,
    timestamp_ms: i64,
    uptime: f64,
    level: DiagnosticLevel,
    name: DiagnosticName,
    scope: DiagnosticScope,
    duration_seconds: Option<f64>,
    http_status: Option<u16>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

impl Recording {
    pub(super) fn take(session_id: Uuid) -> Self {
        Self::project(FREELY_LOG.snapshot(), session_id)
    }

    fn project(snapshot: DiagnosticSnapshot, session_id: Uuid) -> Self {
        let mut events: Vec<_> = snapshot
            .events
            .into_iter()
            .rev()
            .filter(|event| event.scope.session.is_none_or(|id| id == session_id))
            .take(MAX_EVENTS)
            .map(|event| {
                // Never forward the recorder's rendered string map. Only these
                // fixed numeric fields cross into the user report.
                let duration_seconds = event
                    .fields
                    .get("durationSeconds")
                    .and_then(|value| value.parse::<f64>().ok())
                    .filter(|value| value.is_finite() && *value >= 0.0);
                let http_status = event
                    .fields
                    .get("httpStatus")
                    .and_then(|value| value.parse().ok())
                    .filter(|value| (100..=599).contains(value));
                Event {
                    id: event.id,
                    timestamp_ms: event.date.timestamp_millis(),
                    uptime: event.uptime,
                    level: event.level,
                    name: event.name,
                    scope: event.scope,
                    duration_seconds,
                    http_status,
                    input_tokens: event
                        .fields
                        .get("inputTokens")
                        .and_then(|value| value.parse().ok()),
                    output_tokens: event
                        .fields
                        .get("outputTokens")
                        .and_then(|value| value.parse().ok()),
                }
            })
            .collect();
        events.reverse();
        Self {
            session_id,
            run_id: snapshot.run_id,
            total_recorded: snapshot.total_recorded,
            suppressed_debug: snapshot.suppressed_debug,
            events,
            timings: snapshot.timings.into_iter().take(MAX_TIMINGS).collect(),
        }
    }

    fn validated(self, session_id: Uuid) -> Option<Self> {
        let matches = self.session_id == session_id
            && !session_id.is_nil()
            && !self.run_id.is_nil()
            && self.events.len() <= MAX_EVENTS
            && self.events.len() as u64 <= self.total_recorded
            && self.timings.len() <= MAX_TIMINGS
            && self.events.windows(2).all(|pair| pair[0].id < pair[1].id)
            && self.events.iter().all(|event| {
                event.id > 0
                    && event.scope.session.is_none_or(|id| id == session_id)
                    && event.uptime.is_finite()
                    && event.uptime >= 0.0
                    && event
                        .duration_seconds
                        .is_none_or(|value| value.is_finite() && value >= 0.0)
                    && event
                        .http_status
                        .is_none_or(|value| (100..=599).contains(&value))
            })
            && self.timings.iter().all(|timing| {
                timing.retained_samples as u64 <= timing.count
                    && [timing.p50, timing.p95, timing.maximum]
                        .into_iter()
                        .flatten()
                        .all(|value| value.is_finite() && value >= 0.0)
            });
        matches.then_some(self)
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::windows_app) struct OwnedRecording {
    process_id: u32,
    child_ended_cleanly: bool,
    #[serde(flatten)]
    recording: Recording,
}

struct Request {
    id: Uuid,
    session_id: Uuid,
    reply: oneshot::Sender<()>,
}

#[derive(Default)]
pub(in crate::windows_app) struct OwnerDiagnostics {
    pending: Mutex<Option<Request>>,
    latest: Mutex<Option<OwnedRecording>>,
}

impl OwnerDiagnostics {
    pub(super) fn begin_request(&self, session_id: Uuid) -> Option<(Uuid, oneshot::Receiver<()>)> {
        let mut pending = self.pending.lock();
        if pending.is_some() {
            return None;
        }
        let id = Uuid::new_v4();
        let (reply, wait) = oneshot::channel();
        *pending = Some(Request {
            id,
            session_id,
            reply,
        });
        Some((id, wait))
    }

    pub(super) fn cancel_request(&self, id: Uuid) {
        let _ = self.pending.lock().take_if(|request| request.id == id);
    }

    pub(super) fn accept_reply(
        &self,
        request_id: Uuid,
        process_id: u32,
        session_id: Uuid,
        recording: Recording,
    ) {
        let request = self
            .pending
            .lock()
            .take_if(|request| request.id == request_id && request.session_id == session_id);
        if let Some(request) = request {
            if self.remember(process_id, session_id, recording, false) {
                let _ = request.reply.send(());
            }
        }
    }

    pub(super) fn retain_after_child_end(
        &self,
        process_id: u32,
        session_id: Uuid,
        recording: Recording,
    ) {
        self.remember(process_id, session_id, recording, true);
    }

    fn remember(
        &self,
        process_id: u32,
        session_id: Uuid,
        recording: Recording,
        child_ended_cleanly: bool,
    ) -> bool {
        let Some(recording) = recording.validated(session_id) else {
            return false;
        };
        let mut latest = self.latest.lock();
        if latest.as_ref().is_some_and(|old| {
            old.process_id != process_id
                || old.recording.session_id != session_id
                || old.recording.run_id != recording.run_id
                || old.recording.total_recorded > recording.total_recorded
                || old.child_ended_cleanly
        }) {
            return false;
        }
        *latest = Some(OwnedRecording {
            process_id,
            child_ended_cleanly,
            recording,
        });
        true
    }

    pub(in crate::windows_app) fn latest(&self) -> Option<OwnedRecording> {
        self.latest.lock().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_diag::{DiagnosticField, DiagnosticRecorder, DiagnosticValue};

    #[test]
    fn projection_keeps_safe_counters_and_omits_rendered_text_and_other_sessions() {
        let session = Uuid::new_v4();
        let recorder = DiagnosticRecorder::default();
        let _ = recorder.record(
            DiagnosticName::RequestFailed,
            DiagnosticLevel::Error,
            DiagnosticScope {
                session: Some(session),
                ..Default::default()
            },
            &[
                (
                    DiagnosticField::State,
                    DiagnosticValue::state("fixture private text"),
                ),
                (DiagnosticField::HttpStatus, DiagnosticValue::int(429)),
            ],
            Some(0.25),
        );
        let _ = recorder.record(
            DiagnosticName::SessionStarted,
            DiagnosticLevel::Info,
            DiagnosticScope {
                session: Some(Uuid::new_v4()),
                ..Default::default()
            },
            &[],
            None,
        );
        let projection = Recording::project(recorder.snapshot(), session)
            .validated(session)
            .unwrap();
        assert_eq!(projection.events.len(), 1);
        assert_eq!(projection.events[0].http_status, Some(429));
        assert_eq!(projection.events[0].duration_seconds, Some(0.25));
        let wire = serde_json::to_string(&projection).unwrap();
        assert!(!wire.contains("fixture private text"));
        assert!(!wire.contains("fields"));
        let mut wire: serde_json::Value = serde_json::from_str(&wire).unwrap();
        wire["events"][0]["fields"] = serde_json::json!({"state": "fixture private text"});
        assert!(serde_json::from_value::<Recording>(wire).is_err());
    }

    #[test]
    fn cache_accepts_only_the_requested_live_record_and_its_exact_end() {
        let session = Uuid::new_v4();
        let recorder = DiagnosticRecorder::default();
        let recording = Recording::project(recorder.snapshot(), session);
        let owner = OwnerDiagnostics::default();
        let (request, mut response) = owner.begin_request(session).unwrap();
        owner.accept_reply(Uuid::new_v4(), 11, session, recording.clone());
        owner.accept_reply(request, 11, Uuid::new_v4(), recording.clone());
        assert!(owner.latest().is_none());
        assert!(response.try_recv().is_err());

        owner.accept_reply(request, 11, session, recording.clone());
        response.try_recv().unwrap();
        assert!(!owner.latest().unwrap().child_ended_cleanly);
        owner.retain_after_child_end(12, session, recording.clone());
        assert!(!owner.latest().unwrap().child_ended_cleanly);
        let other_run = Recording::project(DiagnosticRecorder::default().snapshot(), session);
        owner.retain_after_child_end(11, session, other_run);
        assert!(!owner.latest().unwrap().child_ended_cleanly);
        owner.retain_after_child_end(11, session, recording);
        assert!(owner.latest().unwrap().child_ended_cleanly);
    }

    #[test]
    fn receiving_more_than_the_bounded_event_count_refuses_the_record() {
        let session = Uuid::new_v4();
        let recorder = DiagnosticRecorder::new(MAX_EVENTS + 1, false);
        for _ in 0..=MAX_EVENTS {
            let _ = recorder.record(
                DiagnosticName::RequestStarted,
                DiagnosticLevel::Info,
                DiagnosticScope::default(),
                &[],
                None,
            );
        }
        let mut projection = Recording::project(recorder.snapshot(), session);
        assert_eq!(projection.events.len(), MAX_EVENTS);
        projection
            .events
            .push(projection.events.last().unwrap().clone());
        assert!(projection.validated(session).is_none());
    }
}
