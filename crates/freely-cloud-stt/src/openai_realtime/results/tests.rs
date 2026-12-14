use super::*;
use freely_core::{AudioSource, DiscontinuityCause, SourceEpoch};
use serde_json::{json, Value};

const ORIGIN: f64 = 2.0;
const DELTA: &str = "conversation.item.input_audio_transcription.delta";
const COMPLETED: &str = "conversation.item.input_audio_transcription.completed";
const FAILED: &str = "conversation.item.input_audio_transcription.failed";

struct Fixture {
    results: TurnLedger,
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
            results: TurnLedger::new(source, ORIGIN),
            sequence: 40,
        }
    }

    fn receive(&mut self, event: Value) -> Result<Vec<TranscriptEvent>, CloudSpeechError> {
        match self
            .results
            .receive(&event.to_string(), &mut self.sequence)?
        {
            Response::Events(events) => Ok(events),
            Response::SessionExpired => panic!("unexpected session expiry"),
        }
    }

    fn capture_until(&mut self, end: u64) {
        self.results
            .record_audio(end - self.results.sent_samples)
            .unwrap();
    }

    fn commit(&mut self, end: u64) {
        self.capture_until(end);
        self.results.record_commit(Instant::now());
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
    assert!(fixture.results.expire().is_empty());
    fixture.commit(48_000);
    fixture.commit(72_000);
    fixture.capture_until(84_000);
    fixture.receive(ack("b", Some("a"))).unwrap();
    let events = fixture.results.expire();
    let [TranscriptEvent::Gap(acknowledged), TranscriptEvent::Gap(tail)] = events.as_slice() else {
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
    fixture.capture_until(12_000);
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
    fixture.capture_until(36_000);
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

    let cleanup = fixture.results.retire();
    assert!(matches!(
        cleanup.as_slice(),
        [TranscriptEvent::Retract { id, revision, sequence: Some(40), .. }, TranscriptEvent::Gap(gap)]
        if *id == a.id && *revision == next.revision + 1
            && gap.start_time == ORIGIN && gap.end_time == ORIGIN + 1.0
    ));
    assert!(!fixture.results.has_pending_results());
}

#[test]
fn unintelligible_item_retracts_its_partial_and_marks_only_its_range() {
    let mut fixture = Fixture::new();
    fixture.capture_until(12_000);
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

#[test]
fn the_oldest_unfinished_audio_range_owns_its_timeout_until_release() {
    let mut fixture = Fixture::new();
    let first = Instant::now();
    let second = first + std::time::Duration::from_millis(200);
    for sent in [first, second] {
        fixture.results.record_audio(24_000).unwrap();
        fixture.results.record_commit(sent);
    }
    assert_eq!(fixture.results.oldest_commit(), Some(first));
    fixture.receive(ack("a", None)).unwrap();
    fixture.receive(ack("b", Some("a"))).unwrap();
    assert_eq!(fixture.results.oldest_commit(), Some(first));
    fixture.receive(final_text("a", "First")).unwrap();
    assert_eq!(fixture.results.oldest_commit(), Some(second));
    fixture.receive(final_text("b", "Second")).unwrap();
    assert_eq!(fixture.results.oldest_commit(), None);
}

#[test]
fn acknowledgements_keep_the_commit_limit_until_the_final_arrives() {
    let mut fixture = Fixture::new();
    for index in 1..=MAX_PENDING_ITEMS {
        fixture.commit(index as u64 * 24_000);
    }
    assert!(fixture.results.commits_full());
    fixture.receive(ack("a", None)).unwrap();
    assert!(fixture.results.commits_full());
    fixture.receive(final_text("a", "First")).unwrap();
    assert!(!fixture.results.commits_full());
    fixture.commit((MAX_PENDING_ITEMS as u64 + 1) * 24_000);
    assert!(fixture.results.commits_full());
}

#[test]
fn a_bad_acknowledgement_cannot_consume_a_pending_audio_range() {
    let mut fixture = Fixture::new();
    fixture.results.record_audio(12_000).unwrap();
    fixture.receive(delta("a", "early", "Draft")).unwrap();
    fixture.commit(24_000);
    assert_eq!(
        fixture.receive(ack("b", None)).unwrap_err(),
        CloudSpeechError::Protocol
    );
    let events = fixture.results.expire();
    assert!(matches!(
        events.as_slice(), [TranscriptEvent::Retract { .. }, TranscriptEvent::Gap(gap)]
        if gap.start_time == ORIGIN && gap.end_time == ORIGIN + 1.0
    ));
}
