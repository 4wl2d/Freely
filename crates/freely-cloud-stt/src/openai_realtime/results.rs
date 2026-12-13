use freely_audio::StreamingSpeechSource;
use freely_core::{SegmentId, TranscriptEvent, TranscriptFinality, TranscriptSegment};
use freely_stt::CloudSpeechError;
use serde::Deserialize;
use std::{
    collections::{HashMap, VecDeque},
    ops::Range,
};

const SAMPLE_RATE: f64 = 24_000.0;
pub(super) const MAX_PENDING_ITEMS: usize = 16;
const MAX_TRANSCRIPT_BYTES: usize = 64 * 1024;
const MAX_IDENTIFIER_BYTES: usize = 256;
const RECENT_IDS: usize = 512;

#[derive(Default)]
pub(super) struct AudioClock {
    pub(super) sent_samples: u64,
    pub(super) turn_start: u64,
    pub(super) awaiting_ack: VecDeque<Range<u64>>,
}

#[derive(Deserialize)]
struct ServerError {
    code: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
}

impl ServerError {
    fn classify(&self) -> CloudSpeechError {
        match self.code.as_deref() {
            Some("rate_limit_exceeded" | "insufficient_quota" | "quota_exceeded") => {
                CloudSpeechError::RateLimited
            }
            Some(
                "invalid_api_key" | "invalid_authentication" | "invalid_token" | "unauthorized",
            ) => CloudSpeechError::Authentication,
            Some("server_error" | "service_unavailable" | "engine_overloaded") => {
                CloudSpeechError::Unavailable
            }
            Some("session_expired") => CloudSpeechError::Disconnected,
            Some("invalid_audio" | "input_audio_buffer_commit_empty" | "audio_unintelligible") => {
                CloudSpeechError::InvalidAudio
            }
            _ => match self.kind.as_deref() {
                Some("authentication_error" | "permission_error") => {
                    CloudSpeechError::Authentication
                }
                Some("rate_limit_error" | "insufficient_quota") => CloudSpeechError::RateLimited,
                Some("server_error") => CloudSpeechError::Unavailable,
                _ => CloudSpeechError::Rejected,
            },
        }
    }
}

pub(super) fn server_error(text: &str) -> Result<Option<CloudSpeechError>, CloudSpeechError> {
    #[derive(Deserialize)]
    #[serde(tag = "type")]
    enum Envelope {
        #[serde(rename = "error")]
        Error { error: ServerError },
        #[serde(other)]
        Other,
    }

    match serde_json::from_str(text).map_err(|_| CloudSpeechError::Protocol)? {
        Envelope::Error { error } => Ok(Some(error.classify())),
        Envelope::Other => Ok(None),
    }
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum ServerEvent {
    #[serde(rename = "input_audio_buffer.committed")]
    Committed {
        event_id: Option<String>,
        item_id: String,
        previous_item_id: Option<String>,
    },
    #[serde(rename = "conversation.item.input_audio_transcription.delta")]
    Delta {
        event_id: Option<String>,
        item_id: String,
        content_index: u32,
        delta: String,
    },
    #[serde(rename = "conversation.item.input_audio_transcription.completed")]
    Completed {
        event_id: Option<String>,
        item_id: String,
        content_index: u32,
        transcript: String,
    },
    #[serde(rename = "conversation.item.input_audio_transcription.failed")]
    Failed {
        event_id: Option<String>,
        item_id: String,
        content_index: u32,
        error: ServerError,
    },
    #[serde(rename = "error")]
    Error { error: ServerError },
    #[serde(other)]
    Other,
}

enum Terminal {
    Complete(String),
    Unintelligible,
}

struct Position {
    sequence: u64,
    start: u64,
    end: Option<u64>,
}

struct Item {
    id: SegmentId,
    position: Option<Position>,
    text: String,
    revision: u64,
    terminal: Option<Terminal>,
}

impl Item {
    fn new() -> Self {
        Self {
            id: SegmentId::new(),
            position: None,
            text: String::new(),
            revision: 0,
            terminal: None,
        }
    }

    fn retraction(&self, source: StreamingSpeechSource) -> Option<TranscriptEvent> {
        let sequence = self.position.as_ref()?.sequence;
        (self.revision > 0).then_some(TranscriptEvent::Retract {
            id: self.id,
            source: source.source,
            stream_epoch: source.stream_epoch,
            revision: self.revision + 1,
            sequence: Some(sequence),
        })
    }

    fn segment(
        &mut self,
        source: StreamingSpeechSource,
        origin: f64,
        end: u64,
        text: String,
        finality: TranscriptFinality,
    ) -> Option<TranscriptSegment> {
        let position = self.position.as_ref()?;
        self.revision += 1;
        Some(TranscriptSegment {
            id: self.id,
            source: source.source,
            stream_epoch: source.stream_epoch,
            sequence: position.sequence,
            start_time: capture_time(origin, position.start),
            end_time: capture_time(origin, end),
            text,
            confidence: None,
            finality,
            revision: self.revision,
        })
    }
}

pub(super) struct Results {
    source: StreamingSpeechSource,
    origin: f64,
    items: HashMap<String, Item>,
    recent_events: VecDeque<String>,
    finished_items: VecDeque<String>,
    last_acknowledged: Option<String>,
    acknowledged: VecDeque<String>,
}

pub(super) enum Response {
    Events(Vec<TranscriptEvent>),
    SessionExpired,
}

impl Results {
    pub(super) fn new(source: StreamingSpeechSource, origin: f64) -> Self {
        Self {
            source,
            origin,
            items: HashMap::new(),
            recent_events: VecDeque::new(),
            finished_items: VecDeque::new(),
            last_acknowledged: None,
            acknowledged: VecDeque::new(),
        }
    }

    pub(super) fn receive(
        &mut self,
        text: &str,
        clock: &mut AudioClock,
        next_sequence: &mut u64,
    ) -> Result<Response, CloudSpeechError> {
        let event: ServerEvent =
            serde_json::from_str(text).map_err(|_| CloudSpeechError::Protocol)?;
        if matches!(&event, ServerEvent::Error { error } if error.code.as_deref() == Some("session_expired"))
        {
            return Ok(Response::SessionExpired);
        }
        self.apply(event, clock, next_sequence)
            .map(Response::Events)
    }

    fn apply(
        &mut self,
        event: ServerEvent,
        clock: &mut AudioClock,
        next_sequence: &mut u64,
    ) -> Result<Vec<TranscriptEvent>, CloudSpeechError> {
        match event {
            ServerEvent::Committed {
                event_id,
                item_id,
                previous_item_id,
            } => {
                if !self.accept(event_id, &item_id, 0)? {
                    return Ok(Vec::new());
                }
                self.acknowledge(item_id, previous_item_id, clock, next_sequence)
            }
            ServerEvent::Delta {
                event_id,
                item_id,
                content_index,
                delta,
            } => {
                if !self.accept(event_id, &item_id, content_index)? || delta.is_empty() {
                    return Ok(Vec::new());
                }
                self.delta(item_id, delta, clock, next_sequence)
            }
            ServerEvent::Completed {
                event_id,
                item_id,
                content_index,
                transcript,
            } => {
                if !self.accept(event_id, &item_id, content_index)? {
                    return Ok(Vec::new());
                }
                if transcript.len() > MAX_TRANSCRIPT_BYTES {
                    return Err(CloudSpeechError::Protocol);
                }
                self.terminal(item_id, Terminal::Complete(transcript), clock)
            }
            ServerEvent::Failed {
                event_id,
                item_id,
                content_index,
                error,
            } => {
                if !self.accept(event_id, &item_id, content_index)? {
                    return Ok(Vec::new());
                }
                if error.code.as_deref() != Some("audio_unintelligible") {
                    return Err(error.classify());
                }
                self.terminal(item_id, Terminal::Unintelligible, clock)
            }
            ServerEvent::Error { error } => Err(error.classify()),
            ServerEvent::Other => Ok(Vec::new()),
        }
    }

    pub(super) fn pending_commits(&self) -> usize {
        self.acknowledged.len()
    }

    pub(super) fn expire(&mut self, clock: &AudioClock) -> Vec<TranscriptEvent> {
        // A later acknowledged item may already be complete, waiting only
        // for a preceding item that can no longer finish on this socket.
        let mut events = Vec::new();
        while let Some(id) = self.acknowledged.pop_front() {
            events.extend(self.finish(&id));
        }
        events.extend(self.retract());
        // Unacknowledged items have no trusted audio assignment. Mark those
        // commits and the current open turn as one unfinished tail.
        let start = clock
            .awaiting_ack
            .front()
            .map(|range| range.start)
            .unwrap_or(clock.turn_start);
        if start < clock.sent_samples {
            events.push(crate::decoding_gap(
                self.source,
                capture_time(self.origin, start),
                capture_time(self.origin, clock.sent_samples),
            ));
        }
        events
    }

    #[cfg(test)]
    fn has_pending_results(&self) -> bool {
        !self.items.is_empty()
    }

    pub(super) fn retract(&mut self) -> Vec<TranscriptEvent> {
        self.acknowledged.clear();
        self.items
            .drain()
            .filter_map(|(_, item)| item.retraction(self.source))
            .collect()
    }

    fn accept(
        &mut self,
        event_id: Option<String>,
        item_id: &str,
        content_index: u32,
    ) -> Result<bool, CloudSpeechError> {
        if content_index != 0 || !valid_id(item_id) {
            return Err(CloudSpeechError::Protocol);
        }
        if let Some(event_id) = event_id {
            if !valid_id(&event_id) {
                return Err(CloudSpeechError::Protocol);
            }
            if self.recent_events.contains(&event_id) {
                return Ok(false);
            }
            remember(&mut self.recent_events, event_id);
        }
        Ok(!self
            .finished_items
            .iter()
            .any(|finished| finished == item_id))
    }

    fn item(&mut self, item_id: String) -> Result<&mut Item, CloudSpeechError> {
        if self.items.len() >= MAX_PENDING_ITEMS && !self.items.contains_key(&item_id) {
            return Err(CloudSpeechError::Protocol);
        }
        Ok(self.items.entry(item_id).or_insert_with(Item::new))
    }

    fn acknowledge(
        &mut self,
        item_id: String,
        previous_item_id: Option<String>,
        clock: &mut AudioClock,
        next_sequence: &mut u64,
    ) -> Result<Vec<TranscriptEvent>, CloudSpeechError> {
        if self.items.get(&item_id).is_some_and(|item| {
            item.position
                .as_ref()
                .is_some_and(|position| position.end.is_some())
        }) {
            return Ok(Vec::new());
        }
        if let Some(previous) = previous_item_id {
            if self.last_acknowledged.as_deref() != Some(previous.as_str()) {
                return Err(CloudSpeechError::Protocol);
            }
        }
        let range = clock
            .awaiting_ack
            .pop_front()
            .ok_or(CloudSpeechError::Protocol)?;
        if range.start >= range.end
            || range.end > clock.turn_start
            || clock.turn_start > clock.sent_samples
        {
            return Err(CloudSpeechError::Protocol);
        }
        // An early delta has already bound this audio range to an item. A conflicting
        // acknowledgement would misattribute published text, so fail closed.
        if self.items.iter().any(|(id, item)| {
            id != &item_id
                && item
                    .position
                    .as_ref()
                    .is_some_and(|position| position.start == range.start && position.end.is_none())
        }) {
            return Err(CloudSpeechError::Protocol);
        }
        self.last_acknowledged = Some(item_id.clone());
        let source = self.source;
        let origin = self.origin;
        let item = self.item(item_id.clone())?;
        if let Some(position) = &mut item.position {
            if position.start != range.start {
                return Err(CloudSpeechError::Protocol);
            }
            position.end = Some(range.end);
        } else {
            item.position = Some(Position {
                sequence: take_sequence(next_sequence)?,
                start: range.start,
                end: Some(range.end),
            });
        }
        let mut events = if item.terminal.is_none() && item.revision == 0 {
            emit_partial(item, source, origin, range.end)
        } else {
            Vec::new()
        };
        self.acknowledged.push_back(item_id);
        self.finish_ready(&mut events);
        Ok(events)
    }

    fn delta(
        &mut self,
        item_id: String,
        delta: String,
        clock: &AudioClock,
        next_sequence: &mut u64,
    ) -> Result<Vec<TranscriptEvent>, CloudSpeechError> {
        let can_bind_current = clock.awaiting_ack.is_empty()
            && clock.turn_start < clock.sent_samples
            && !self.items.iter().any(|(id, item)| {
                id != &item_id
                    && item
                        .position
                        .as_ref()
                        .is_none_or(|position| position.end.is_none())
            });
        if !self.items.contains_key(&item_id) && !can_bind_current && clock.awaiting_ack.is_empty()
        {
            return Err(CloudSpeechError::Protocol);
        }
        let source = self.source;
        let origin = self.origin;
        let item = self.item(item_id)?;
        if item.terminal.is_some() {
            return Ok(Vec::new());
        }
        if item.text.len().saturating_add(delta.len()) > MAX_TRANSCRIPT_BYTES {
            return Err(CloudSpeechError::Protocol);
        }
        item.text.push_str(&delta);
        if item.position.is_none() && can_bind_current {
            item.position = Some(Position {
                sequence: take_sequence(next_sequence)?,
                start: clock.turn_start,
                end: None,
            });
        }
        let Some(position) = &item.position else {
            // This item stays private until an acknowledgement assigns its range.
            return Ok(Vec::new());
        };
        let end = position
            .end
            .or_else(|| {
                clock
                    .awaiting_ack
                    .iter()
                    .find(|range| range.start == position.start)
                    .map(|range| range.end)
            })
            .unwrap_or(clock.sent_samples);
        Ok(emit_partial(item, source, origin, end))
    }

    fn terminal(
        &mut self,
        item_id: String,
        terminal: Terminal,
        clock: &AudioClock,
    ) -> Result<Vec<TranscriptEvent>, CloudSpeechError> {
        let committed = self.items.get(&item_id).is_some_and(|item| {
            item.position
                .as_ref()
                .is_some_and(|position| position.end.is_some())
        });
        if !committed && clock.awaiting_ack.is_empty() {
            return Err(CloudSpeechError::Protocol);
        }
        let item = self.item(item_id)?;
        if item.terminal.is_none() {
            item.text.clear();
            item.terminal = Some(terminal);
        }
        let mut events = Vec::new();
        self.finish_ready(&mut events);
        Ok(events)
    }

    fn finish_ready(&mut self, events: &mut Vec<TranscriptEvent>) {
        // OpenAI may finish turn B before A. Keep B private until every
        // preceding committed item is ready, even if B's audio range is known.
        while self.acknowledged.front().is_some_and(|id| {
            self.items
                .get(id)
                .is_some_and(|item| item.terminal.is_some())
        }) {
            let id = self.acknowledged.pop_front().expect("ready committed item");
            events.extend(self.finish(&id));
        }
    }

    fn finish(&mut self, item_id: &str) -> Vec<TranscriptEvent> {
        let Some((id, mut item)) = self.items.remove_entry(item_id) else {
            return Vec::new();
        };
        remember(&mut self.finished_items, id);
        let Some((start, end)) = item
            .position
            .as_ref()
            .and_then(|position| position.end.map(|end| (position.start, end)))
        else {
            return Vec::new();
        };
        match item.terminal.take() {
            Some(Terminal::Complete(text)) if !text.trim().is_empty() => item
                .segment(
                    self.source,
                    self.origin,
                    end,
                    text,
                    TranscriptFinality::Final,
                )
                .map(TranscriptEvent::Finalize)
                .into_iter()
                .collect(),
            Some(Terminal::Unintelligible) | None => item
                .retraction(self.source)
                .into_iter()
                .chain(std::iter::once(crate::decoding_gap(
                    self.source,
                    capture_time(self.origin, start),
                    capture_time(self.origin, end),
                )))
                .collect(),
            _ => item.retraction(self.source).into_iter().collect(),
        }
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_IDENTIFIER_BYTES
        && id.bytes().all(|byte| byte.is_ascii_graphic())
}

fn remember(ids: &mut VecDeque<String>, id: String) {
    if ids.len() == RECENT_IDS {
        ids.pop_front();
    }
    ids.push_back(id);
}

fn take_sequence(next: &mut u64) -> Result<u64, CloudSpeechError> {
    let sequence = *next;
    *next = sequence.checked_add(1).ok_or(CloudSpeechError::Protocol)?;
    Ok(sequence)
}

fn capture_time(origin: f64, sample: u64) -> f64 {
    (origin + sample as f64 / SAMPLE_RATE).max(0.0)
}

fn emit_partial(
    item: &mut Item,
    source: StreamingSpeechSource,
    origin: f64,
    end: u64,
) -> Vec<TranscriptEvent> {
    if item.text.trim().is_empty() {
        return Vec::new();
    }
    item.segment(
        source,
        origin,
        end,
        item.text.clone(),
        TranscriptFinality::Partial,
    )
    .map(TranscriptEvent::Upsert)
    .into_iter()
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_core::{AudioSource, DiscontinuityCause, SourceEpoch};
    use serde_json::{json, Value};

    const ORIGIN: f64 = 2.0;
    const DELTA: &str = "conversation.item.input_audio_transcription.delta";
    const COMPLETED: &str = "conversation.item.input_audio_transcription.completed";
    const FAILED: &str = "conversation.item.input_audio_transcription.failed";

    struct Fixture {
        results: Results,
        clock: AudioClock,
        sequence: u64,
    }

    impl Fixture {
        fn new() -> Self {
            let source = StreamingSpeechSource {
                source: AudioSource::SystemAudio,
                stream_epoch: SourceEpoch::new(7),
                session_id: None,
            };
            Self {
                results: Results::new(source, ORIGIN),
                clock: AudioClock::default(),
                sequence: 40,
            }
        }

        fn receive(&mut self, event: Value) -> Result<Vec<TranscriptEvent>, CloudSpeechError> {
            match self
                .results
                .receive(&event.to_string(), &mut self.clock, &mut self.sequence)?
            {
                Response::Events(events) => Ok(events),
                Response::SessionExpired => panic!("unexpected session expiry"),
            }
        }

        fn commit(&mut self, end: u64) {
            self.clock.sent_samples = end;
            self.clock
                .awaiting_ack
                .push_back(self.clock.turn_start..end);
            self.clock.turn_start = end;
        }
    }

    fn delta(item: &str, event: &str, text: &str) -> Value {
        json!({"type": DELTA, "item_id": item, "event_id": event, "content_index": 0, "delta": text})
    }

    fn final_text(item: &str, text: &str) -> Value {
        json!({"type": COMPLETED, "item_id": item, "content_index": 0, "transcript": text})
    }

    fn ack(item: &str, previous: Option<&str>) -> Value {
        json!({"type": "input_audio_buffer.committed", "item_id": item, "previous_item_id": previous})
    }

    #[test]
    fn expired_audio_excludes_published_finals_but_includes_pending_turns() {
        let mut fixture = Fixture::new();
        fixture.commit(24_000);
        fixture.receive(ack("a", None)).unwrap();
        fixture.receive(final_text("a", "Finished.")).unwrap();
        assert!(fixture.results.expire(&fixture.clock).is_empty());
        fixture.commit(48_000);
        fixture.commit(72_000);
        fixture.clock.sent_samples = 84_000;
        fixture.receive(ack("b", Some("a"))).unwrap();
        let events = fixture.results.expire(&fixture.clock);
        let [TranscriptEvent::Gap(acknowledged), TranscriptEvent::Gap(tail)] = events.as_slice()
        else {
            panic!("expected gaps for the unfinished commit and unacknowledged tail");
        };
        assert_eq!(acknowledged.start_time, ORIGIN + 1.0);
        assert_eq!(acknowledged.end_time, ORIGIN + 2.0);
        assert_eq!(tail.start_time, acknowledged.end_time);
        assert_eq!(tail.end_time, ORIGIN + 3.5);
    }

    #[test]
    fn ledger_preserves_audio_order_when_finals_and_acknowledgements_interleave() {
        let mut fixture = Fixture::new();
        fixture.clock.sent_samples = 12_000;
        let events = fixture.receive(delta("a", "event_a", "Добрый")).unwrap();
        let [TranscriptEvent::Upsert(a)] = events.as_slice() else {
            panic!("expected an early live delta");
        };
        assert_eq!(a.sequence, 40);
        assert_eq!((a.start_time, a.end_time), (ORIGIN, ORIGIN + 0.5));
        assert_eq!(a.source, AudioSource::SystemAudio);
        assert_eq!(a.stream_epoch, SourceEpoch::new(7));
        assert!(fixture
            .receive(delta("a", "event_a", "Добрый"))
            .unwrap()
            .is_empty());

        fixture.commit(24_000);
        fixture.clock.sent_samples = 36_000;
        assert!(fixture
            .receive(delta("b", "event_b", "Hello"))
            .unwrap()
            .is_empty());
        assert!(fixture.receive(ack("a", None)).unwrap().is_empty());
        fixture.commit(48_000);
        assert!(fixture
            .receive(final_text("b", "Hello there."))
            .unwrap()
            .is_empty());

        assert!(fixture.receive(ack("b", Some("a"))).unwrap().is_empty());

        let events = fixture.receive(final_text("a", "Добрый день.")).unwrap();
        let [TranscriptEvent::Finalize(final_a), TranscriptEvent::Finalize(b)] = events.as_slice()
        else {
            panic!("expected ordered terminals for both committed items");
        };
        assert_eq!(final_a.id, a.id);
        assert_eq!(final_a.sequence, a.sequence);
        assert_eq!(final_a.revision, a.revision + 1);
        assert_eq!(
            (final_a.start_time, final_a.end_time),
            (ORIGIN, ORIGIN + 1.0)
        );
        assert_eq!(b.sequence, 41);
        assert_eq!((b.start_time, b.end_time), (ORIGIN + 1.0, ORIGIN + 2.0));
        assert_eq!(b.text, "Hello there.");
        assert_ne!(b.id, a.id);
        assert!(fixture
            .receive(final_text("b", "duplicate"))
            .unwrap()
            .is_empty());
        assert!(fixture
            .receive(delta("a", "late_a", "late delta"))
            .unwrap()
            .is_empty());
        assert!(!fixture.results.has_pending_results());
    }

    #[test]
    fn acknowledges_and_extends_a_buffered_delta_without_merging_items() {
        let mut fixture = Fixture::new();
        fixture.commit(24_000);
        assert!(fixture
            .receive(delta("a", "event_a", "один"))
            .unwrap()
            .is_empty());
        let events = fixture.receive(ack("a", None)).unwrap();
        let [TranscriptEvent::Upsert(a)] = events.as_slice() else {
            panic!("expected a partial after attribution");
        };
        assert_eq!(a.text, "один");
        let events = fixture.receive(delta("a", "event_b", " два")).unwrap();
        let [TranscriptEvent::Upsert(next)] = events.as_slice() else {
            panic!("expected another revision");
        };
        assert_eq!(next.id, a.id);
        assert_eq!(next.text, "один два");
        assert_eq!(next.revision, a.revision + 1);

        let cleanup = fixture.results.retract();
        assert!(matches!(
            cleanup.as_slice(),
            [TranscriptEvent::Retract { id, revision, sequence: Some(40), .. }]
            if *id == a.id && *revision == next.revision + 1
        ));
        assert!(!fixture.results.has_pending_results());
    }

    #[test]
    fn handshake_error_discards_provider_payload_and_keeps_failure_type() {
        let error = json!({
            "type": "error",
            "error": {
                "code": "invalid_api_key",
                "message": "private fixture text"
            }
        });
        assert_eq!(
            server_error(&error.to_string()),
            Ok(Some(CloudSpeechError::Authentication))
        );
        assert_eq!(
            server_error(r#"{"type":"session.created","session":{}}"#),
            Ok(None)
        );
        assert_eq!(
            server_error(r#"{"type":"error"}"#),
            Err(CloudSpeechError::Protocol)
        );
    }

    #[test]
    fn unintelligible_item_retracts_its_partial_and_marks_only_its_range() {
        let mut fixture = Fixture::new();
        fixture.clock.sent_samples = 12_000;
        let partial = fixture.receive(delta("a", "event_a", "…")).unwrap();
        let [TranscriptEvent::Upsert(heard)] = partial.as_slice() else {
            panic!("expected a partial");
        };
        fixture.commit(24_000);
        fixture.receive(ack("a", None)).unwrap();
        let events = fixture
            .receive(json!({
                "type": FAILED,
                "item_id": "a",
                "content_index": 0,
                "error": {"code": "audio_unintelligible", "message": "private fixture data"}
            }))
            .unwrap();
        assert!(matches!(
            events.as_slice(),
            [TranscriptEvent::Retract { id, .. }, TranscriptEvent::Gap(gap)]
                if *id == heard.id && gap.start_time == ORIGIN && gap.end_time == ORIGIN + 1.0
                    && gap.cause == DiscontinuityCause::DecodingFailure
        ));
        assert!(!fixture.results.has_pending_results());
    }

    #[test]
    fn rejects_bad_attribution_and_keeps_payload_errors_typed() {
        let mut fixture = Fixture::new();
        assert_eq!(
            fixture
                .receive(final_text("uncommitted", "not attributed"))
                .unwrap_err(),
            CloudSpeechError::Protocol
        );
        fixture.commit(24_000);
        assert_eq!(
            fixture
                .receive(ack("a", Some("unknown_previous")))
                .unwrap_err(),
            CloudSpeechError::Protocol
        );
        assert_eq!(
            fixture
                .receive(json!({
                    "type": DELTA, "item_id": "a", "content_index": 1, "delta": "wrong channel"
                }))
                .unwrap_err(),
            CloudSpeechError::Protocol
        );
        assert_eq!(
            fixture.receive(json!({
                "type": "error", "error": {"code": "rate_limit_exceeded", "message": "private fixture text"}
            })).unwrap_err(),
            CloudSpeechError::RateLimited
        );
    }
}
