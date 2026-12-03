use super::{MAX_MESSAGE_BYTES, STREAMING_DELAY_MS};
use freely_audio::StreamingSpeechSource;
use freely_core::{SegmentId, TranscriptEvent, TranscriptFinality, TranscriptSegment};
use freely_stt::CloudSpeechError;
use serde::Deserialize;
use std::time::Duration;
use tokio::time::Instant;

const TURN_TAIL_DELAY: Duration = Duration::from_millis(STREAMING_DELAY_MS);
const CURSOR_TOLERANCE_SECONDS: f64 = 0.050;
const MAX_SEGMENT_BYTES: usize = 64 * 1024;

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Message {
    #[serde(rename = "transcription.text.delta")]
    Delta { text: String },
    #[serde(rename = "transcription.done")]
    Done { text: String },
    #[serde(rename = "turn.start")]
    Start { time_s: f64 },
    #[serde(rename = "turn.end")]
    End { time_s: f64 },
    #[serde(rename = "error")]
    Error { error: ProviderError },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct ProviderError {
    code: Option<serde_json::Value>,
}

impl ProviderError {
    fn classify(&self) -> CloudSpeechError {
        classify_error_code(self.code.as_ref())
    }
}

pub(super) fn classify_error_code(code: Option<&serde_json::Value>) -> CloudSpeechError {
    match code.and_then(|value| value.as_u64()) {
        Some(401 | 403) => CloudSpeechError::Authentication,
        Some(408) => CloudSpeechError::TimedOut,
        Some(429) => CloudSpeechError::RateLimited,
        Some(500..=599) => CloudSpeechError::Unavailable,
        _ => CloudSpeechError::Rejected,
    }
}

#[derive(Default)]
pub(super) struct Received {
    pub(super) events: Vec<TranscriptEvent>,
    pub(super) done: bool,
}

struct Boundary {
    end: f64,
    deadline: Instant,
}

struct Turn {
    start: f64,
    provider_start: bool,
    boundary: Option<Boundary>,
    text: String,
    shown: Option<TranscriptSegment>,
}

impl Turn {
    fn new(start: f64, provider_start: bool) -> Self {
        Self {
            start,
            provider_start,
            boundary: None,
            text: String::new(),
            shown: None,
        }
    }

    fn retraction(self) -> Option<TranscriptEvent> {
        let shown = self.shown?;
        Some(TranscriptEvent::Retract {
            id: shown.id,
            source: shown.source,
            stream_epoch: shown.stream_epoch,
            revision: shown.revision + 1,
            sequence: Some(shown.sequence),
        })
    }
}

pub(super) struct Results {
    source: StreamingSpeechSource,
    origin: f64,
    turn: Option<Turn>,
    last_provider_time: Option<f64>,
    last_end: f64,
    committed_text: String,
}

impl Results {
    pub(super) fn new(source: StreamingSpeechSource, origin: f64) -> Self {
        Self {
            source,
            origin,
            turn: None,
            last_provider_time: None,
            last_end: 0.0,
            committed_text: String::new(),
        }
    }

    pub(super) fn receive(
        &mut self,
        text: &str,
        sent_secs: f64,
        next_sequence: &mut u64,
    ) -> Result<Received, CloudSpeechError> {
        if !self.origin.is_finite()
            || self.origin < 0.0
            || !sent_secs.is_finite()
            || sent_secs < 0.0
            || !(self.origin + sent_secs).is_finite()
        {
            return Err(CloudSpeechError::Protocol);
        }
        let message = serde_json::from_str(text).map_err(|_| CloudSpeechError::Protocol)?;
        let mut received = Received::default();
        match message {
            Message::Delta { text } => {
                if !text.is_empty() {
                    let turn = self
                        .turn
                        .get_or_insert_with(|| Turn::new(self.last_end, false));
                    let length = turn.text.len().saturating_add(text.len());
                    validate_text_budget(self.committed_text.len(), length)?;
                    turn.text.push_str(&text);
                    received.events.extend(self.show(
                        sent_secs,
                        TranscriptFinality::Partial,
                        next_sequence,
                    )?);
                }
            }
            Message::Done { text } => {
                let tail = text
                    .strip_prefix(self.committed_text.as_str())
                    .ok_or(CloudSpeechError::Protocol)?;
                validate_text_budget(self.committed_text.len(), tail.len())?;
                received.done = true;
                if tail.is_empty() && self.turn.is_none() {
                    return Ok(received);
                }
                // A flush snapshot can arrive after further append-only deltas.
                // Preserve the newer tail rather than assigning it to that flush.
                if self
                    .turn
                    .as_ref()
                    .is_some_and(|turn| turn.text.len() > tail.len() && turn.text.starts_with(tail))
                {
                    return Ok(received);
                }
                let turn = self
                    .turn
                    .get_or_insert_with(|| Turn::new(self.last_end, false));
                turn.text = tail.to_owned();
                // The final snapshot can supply words that never appeared as deltas.
                if turn.shown.is_none() && !turn.text.trim().is_empty() {
                    received.events.extend(self.show(
                        sent_secs,
                        TranscriptFinality::Final,
                        next_sequence,
                    )?);
                    let turn = self.turn.take().expect("published turn");
                    self.committed_text.push_str(&turn.text);
                    self.last_end = turn
                        .boundary
                        .map_or(sent_secs, |boundary| boundary.end)
                        .max(turn.start);
                } else {
                    received.events.extend(self.finish_turn(sent_secs));
                }
            }
            Message::Start { time_s } => {
                let start = self.provider_time(time_s, sent_secs)?;
                if let Some(turn) = &self.turn {
                    if turn.provider_start && turn.boundary.is_none() {
                        if (turn.start - start).abs() > f64::EPSILON {
                            return Err(CloudSpeechError::Protocol);
                        }
                        return Ok(received);
                    }
                    if turn.boundary.is_none() && self.last_provider_time.is_none() {
                        // The API usually starts the turn before its text. If the first
                        // delta was ahead of the marker, retain the same caption ID.
                        let turn = self.turn.as_mut().expect("open turn");
                        turn.start = start;
                        turn.provider_start = true;
                        self.last_provider_time = Some(start);
                        received.events.extend(self.show(
                            sent_secs,
                            TranscriptFinality::Partial,
                            next_sequence,
                        )?);
                        return Ok(received);
                    }
                    received.events.extend(self.finish_turn(start));
                }
                self.last_provider_time = Some(start);
                self.turn = Some(Turn::new(start, true));
            }
            Message::End { time_s } => {
                let end = self.provider_time(time_s, sent_secs)?;
                if let Some(turn) = &mut self.turn {
                    if turn.boundary.is_none() {
                        turn.boundary = Some(Boundary {
                            end: end.max(turn.start),
                            deadline: Instant::now() + TURN_TAIL_DELAY,
                        });
                    }
                }
                self.last_provider_time = Some(end);
            }
            Message::Error { error } => return Err(error.classify()),
            Message::Other => {}
        }
        Ok(received)
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        Some(self.turn.as_ref()?.boundary.as_ref()?.deadline)
    }

    pub(super) fn finalize_due(&mut self) -> Option<TranscriptEvent> {
        self.finalize_at(Instant::now())
    }

    fn finalize_at(&mut self, now: Instant) -> Option<TranscriptEvent> {
        let boundary = self.turn.as_ref()?.boundary.as_ref()?;
        if boundary.deadline <= now {
            let end = boundary.end;
            self.finish_turn(end)
        } else {
            None
        }
    }

    pub(super) fn retract(&mut self) -> Option<TranscriptEvent> {
        self.turn.take()?.retraction()
    }

    fn provider_time(&self, time: f64, sent_secs: f64) -> Result<f64, CloudSpeechError> {
        if !time.is_finite()
            || time < 0.0
            || time > sent_secs + CURSOR_TOLERANCE_SECONDS
            || self
                .last_provider_time
                .is_some_and(|previous| time + f64::EPSILON < previous)
        {
            return Err(CloudSpeechError::Protocol);
        }
        Ok(time.min(sent_secs))
    }

    fn show(
        &mut self,
        sent_secs: f64,
        finality: TranscriptFinality,
        next_sequence: &mut u64,
    ) -> Result<Option<TranscriptEvent>, CloudSpeechError> {
        let turn = self.turn.as_mut().expect("open turn");
        let text = turn.text.trim();
        if text.is_empty() {
            return Ok(None);
        }
        let start_time = self.origin + turn.start;
        let end = turn
            .boundary
            .as_ref()
            .map_or(sent_secs, |boundary| boundary.end);
        let end_time = self.origin + end.max(turn.start);
        let (id, sequence, revision) = if let Some(previous) = &turn.shown {
            if previous.start_time == start_time
                && previous.end_time == end_time
                && previous.text.as_str() == text
            {
                return Ok(None);
            }
            (previous.id, previous.sequence, previous.revision + 1)
        } else {
            let sequence = *next_sequence;
            *next_sequence = sequence.checked_add(1).ok_or(CloudSpeechError::Protocol)?;
            (SegmentId::new(), sequence, 1)
        };
        let segment = TranscriptSegment {
            id,
            source: self.source.source,
            stream_epoch: self.source.stream_epoch,
            sequence,
            start_time,
            end_time,
            text: text.into(),
            confidence: None,
            finality,
            revision,
        };
        if finality == TranscriptFinality::Final {
            Ok(Some(TranscriptEvent::Finalize(segment)))
        } else {
            turn.shown = Some(segment.clone());
            Ok(Some(TranscriptEvent::Upsert(segment)))
        }
    }

    fn finish_turn(&mut self, fallback_end: f64) -> Option<TranscriptEvent> {
        let mut turn = self.turn.take()?;
        let end = turn
            .boundary
            .as_ref()
            .map_or(fallback_end, |boundary| boundary.end)
            .max(turn.start);
        self.last_end = end;
        self.committed_text.push_str(&turn.text);
        let text = turn.text.trim();
        if text.is_empty() {
            return turn.retraction();
        }
        let mut segment = turn.shown.take()?;
        segment.end_time = self.origin + end;
        segment.text.clear();
        segment.text.push_str(text);
        segment.revision += 1;
        segment.finality = TranscriptFinality::Final;
        Some(TranscriptEvent::Finalize(segment))
    }
}

fn validate_text_budget(
    committed_bytes: usize,
    pending_bytes: usize,
) -> Result<(), CloudSpeechError> {
    if pending_bytes > MAX_SEGMENT_BYTES
        || committed_bytes.saturating_add(pending_bytes) > MAX_MESSAGE_BYTES
    {
        Err(CloudSpeechError::Protocol)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_core::{AudioSource, SourceEpoch};
    use serde_json::json;

    fn results() -> Results {
        Results::new(
            StreamingSpeechSource {
                source: AudioSource::SystemAudio,
                stream_epoch: SourceEpoch::new(7),
                session_id: None,
            },
            12.0,
        )
    }

    fn segment(event: &TranscriptEvent) -> &TranscriptSegment {
        match event {
            TranscriptEvent::Upsert(segment) | TranscriptEvent::Finalize(segment) => segment,
            _ => panic!("expected a transcript segment"),
        }
    }

    #[test]
    fn delayed_tail_updates_the_same_turn_before_finalization() {
        let mut state = results();
        let mut sequence = 9;
        state
            .receive(r#"{"type":"turn.start","time_s":0.25}"#, 1.0, &mut sequence)
            .unwrap();
        let first = state
            .receive(
                r#"{"type":"transcription.text.delta","text":" Good"}"#,
                1.0,
                &mut sequence,
            )
            .unwrap();
        state
            .receive(r#"{"type":"turn.end","time_s":1.25}"#, 2.0, &mut sequence)
            .unwrap();
        let deadline = state.deadline().unwrap();
        assert!(state
            .finalize_at(deadline - Duration::from_millis(1))
            .is_none());
        let tail = state
            .receive(
                r#"{"type":"transcription.text.delta","text":" morning."}"#,
                2.0,
                &mut sequence,
            )
            .unwrap();
        let committed = state.finalize_at(deadline).unwrap();
        let first = segment(&first.events[0]);
        let tail = segment(&tail.events[0]);
        let final_turn = segment(&committed);
        assert_eq!(first.id, tail.id);
        assert_eq!(tail.id, final_turn.id);
        assert_eq!(final_turn.source, AudioSource::SystemAudio);
        assert_eq!(final_turn.stream_epoch, SourceEpoch::new(7));
        assert_eq!(final_turn.sequence, 9);
        assert_eq!(final_turn.revision, 3);
        assert_eq!(final_turn.start_time, 12.25);
        assert_eq!(final_turn.end_time, 13.25);
        assert_eq!(final_turn.text, "Good morning.");
        assert_eq!(final_turn.finality, TranscriptFinality::Final);
        assert_eq!(sequence, 10);
    }

    #[test]
    fn next_start_closes_the_previous_turn_and_done_reconciles_the_tail() {
        let mut state = results();
        let mut sequence = 0;
        for event in [
            r#"{"type":"turn.start","time_s":0.0}"#,
            r#"{"type":"transcription.text.delta","text":"First."}"#,
            r#"{"type":"turn.end","time_s":1.0}"#,
        ] {
            state.receive(event, 2.0, &mut sequence).unwrap();
        }
        let next = state
            .receive(r#"{"type":"turn.start","time_s":1.5}"#, 2.0, &mut sequence)
            .unwrap();
        assert_eq!(segment(&next.events[0]).text, "First.");
        let partial = state
            .receive(
                r#"{"type":"transcription.text.delta","text":" Se"}"#,
                2.0,
                &mut sequence,
            )
            .unwrap();
        let done = state
            .receive(
                r#"{"type":"transcription.done","text":"First. Second."}"#,
                2.0,
                &mut sequence,
            )
            .unwrap();
        assert!(done.done);
        let old = segment(&partial.events[0]);
        let final_turn = segment(&done.events[0]);
        assert_eq!(old.id, final_turn.id);
        assert_eq!(final_turn.revision, old.revision + 1);
        assert_eq!(final_turn.start_time, 13.5);
        assert_eq!(final_turn.text, "Second.");
        assert!(state.retract().is_none());

        let duplicate = state
            .receive(
                r#"{"type":"transcription.done","text":"First. Second."}"#,
                2.0,
                &mut sequence,
            )
            .unwrap();
        assert!(duplicate.done);
        assert!(duplicate.events.is_empty());
    }

    #[test]
    fn done_can_supply_missing_deltas_but_cannot_replace_finalized_text() {
        let mut state = results();
        let mut sequence = 0;
        let done = state
            .receive(
                r#"{"type":"transcription.done","text":"Звука достаточно."}"#,
                1.0,
                &mut sequence,
            )
            .unwrap();
        assert_eq!(segment(&done.events[0]).text, "Звука достаточно.");
        assert_eq!(segment(&done.events[0]).revision, 1);
        assert!(matches!(
            state.receive(
                r#"{"type":"transcription.done","text":"Звука нет."}"#,
                1.0,
                &mut sequence,
            ),
            Err(CloudSpeechError::Protocol)
        ));
    }

    #[test]
    fn retract_and_protocol_failures_do_not_synthesize_final_text() {
        let mut state = results();
        let mut sequence = 2;
        assert!(matches!(
            state.receive(r#"{"type":"turn.start","time_s":3.0}"#, 1.0, &mut sequence),
            Err(CloudSpeechError::Protocol)
        ));
        let partial = state
            .receive(
                r#"{"type":"transcription.text.delta","text":"pending"}"#,
                1.0,
                &mut sequence,
            )
            .unwrap();
        let partial = segment(&partial.events[0]);
        let oversized = json!({
            "type": "transcription.text.delta",
            "text": "x".repeat(MAX_SEGMENT_BYTES)
        });
        assert!(matches!(
            state.receive(&oversized.to_string(), 1.0, &mut sequence),
            Err(CloudSpeechError::Protocol)
        ));
        assert!(matches!(
            state.retract(),
            Some(TranscriptEvent::Retract { id, revision: 2, sequence: Some(2), .. })
                if id == partial.id
        ));
        assert!(matches!(
            state.receive(
                r#"{"type":"error","error":{"code":429,"message":"private payload"}}"#,
                1.0,
                &mut sequence,
            ),
            Err(CloudSpeechError::RateLimited)
        ));
    }
}
