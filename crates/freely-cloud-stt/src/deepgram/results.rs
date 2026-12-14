use crate::transcript::{self, MAX_TRANSCRIPT_BYTES};
use freely_audio::StreamingSpeechSource;
use freely_core::{TranscriptEvent, TranscriptFinality, TranscriptSegment};
use freely_stt::CloudSpeechError;
use serde::Deserialize;
use std::ops::Range;

const CURSOR_TOLERANCE_SECS: f64 = 0.050;
const BOUNDARY_TOLERANCE_SECS: f64 = 0.0001;

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Message {
    Results(NovaResult),
    Error,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct NovaResult {
    channel_index: [u8; 2],
    start: f64,
    duration: f64,
    is_final: bool,
    channel: Channel,
}

#[derive(Deserialize)]
struct Channel {
    alternatives: Vec<Alternative>,
}

#[derive(Deserialize)]
struct Alternative {
    transcript: String,
    confidence: Option<f64>,
}

struct Pending {
    provider_start: f64,
    segment: TranscriptSegment,
}

pub(super) struct Results {
    source: StreamingSpeechSource,
    origin: f64,
    pending: Option<Pending>,
    committed: Option<Range<f64>>,
}

impl Results {
    pub(super) fn new(source: StreamingSpeechSource, origin: f64) -> Self {
        Self {
            source,
            origin,
            pending: None,
            committed: None,
        }
    }

    pub(super) fn receive(
        &mut self,
        text: &str,
        latest_sent_seconds: f64,
        next_sequence: &mut u64,
    ) -> Result<Vec<TranscriptEvent>, CloudSpeechError> {
        let result = match serde_json::from_str(text).map_err(|_| CloudSpeechError::Protocol)? {
            Message::Results(result) => result,
            Message::Error => return Err(CloudSpeechError::Rejected),
            Message::Other => return Ok(Vec::new()),
        };
        let end = result.start + result.duration;
        if result.channel_index != [0, 1]
            || result.start < 0.0
            || result.duration < 0.0
            || !end.is_finite()
            || !latest_sent_seconds.is_finite()
            || latest_sent_seconds < 0.0
            || end > latest_sent_seconds + CURSOR_TOLERANCE_SECS
            || !(self.origin + end).is_finite()
        {
            return Err(CloudSpeechError::Protocol);
        }
        let mut alternatives = result.channel.alternatives.into_iter();
        let best = alternatives.next();
        if best.as_ref().is_some_and(|alternative| {
            alternative.transcript.len() > MAX_TRANSCRIPT_BYTES
                || alternative
                    .confidence
                    .is_some_and(|confidence| !(0.0..=1.0).contains(&confidence))
        }) {
            return Err(CloudSpeechError::Protocol);
        }
        // Each finalized audio range is consumed once, even if a delayed interim
        // included words beyond its end. The next range starts at that final end.
        if self.committed.as_ref().is_some_and(|range| {
            result.start <= range.start || result.start + BOUNDARY_TOLERANCE_SECS < range.end
        }) || self
            .pending
            .as_ref()
            .is_some_and(|pending| result.start + BOUNDARY_TOLERANCE_SECS < pending.provider_start)
        {
            return Ok(Vec::new());
        }

        let best = best.filter(|alternative| !alternative.transcript.trim().is_empty());
        if best.is_none() && (!result.is_final || result.duration == 0.0) {
            return Ok(Vec::new());
        }
        if result.duration == 0.0 {
            return Err(CloudSpeechError::Protocol);
        }
        // Quantized provider timestamps may round past the last packet. Committing
        // that overhang would incorrectly discard a contiguous following result.
        let end = end.min(latest_sent_seconds);
        if result.start >= end {
            return Err(CloudSpeechError::Protocol);
        }

        let mut events = Vec::new();
        if self.pending.as_ref().is_some_and(|pending| {
            result.start - pending.provider_start > BOUNDARY_TOLERANCE_SECS || best.is_none()
        }) {
            events.extend(self.retract());
        }
        // speech_final is an utterance boundary. is_final independently commits
        // each segment, including every segment in a long utterance.
        if result.is_final {
            self.committed = Some(result.start..end);
        }
        let Some(best) = best else {
            return Ok(events);
        };
        let start_time = (self.origin + result.start).max(0.0);
        let end_time = (self.origin + end).max(0.0);
        let previous = self.pending.as_ref().map(|pending| &pending.segment);
        if let Some(previous) = previous {
            if !result.is_final
                && (end_time < previous.end_time
                    || (previous.start_time == start_time
                        && previous.end_time == end_time
                        && previous.text == best.transcript
                        && previous.confidence == best.confidence))
            {
                return Ok(events);
            }
        }
        let segment = transcript::segment(
            self.source,
            previous,
            next_sequence,
            start_time..end_time,
            best.transcript,
            best.confidence,
            if result.is_final {
                TranscriptFinality::Final
            } else {
                TranscriptFinality::Partial
            },
        )?;
        if result.is_final {
            self.pending = None;
            events.push(TranscriptEvent::Finalize(segment));
        } else {
            self.pending = Some(Pending {
                provider_start: result.start,
                segment: segment.clone(),
            });
            events.push(TranscriptEvent::Upsert(segment));
        }
        Ok(events)
    }

    pub(super) fn retract(&mut self) -> Option<TranscriptEvent> {
        Some(transcript::retraction(&self.pending.take()?.segment))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_core::{AudioSource, SourceEpoch};

    fn source() -> StreamingSpeechSource {
        StreamingSpeechSource {
            source: AudioSource::SystemAudio,
            stream_epoch: SourceEpoch::new(7),
            session_id: None,
        }
    }

    fn message(
        start: f64,
        duration: f64,
        transcript: &str,
        is_final: bool,
        speech_final: bool,
    ) -> String {
        serde_json::json!({
            "type": "Results",
            "channel_index": [0, 1],
            "start": start,
            "duration": duration,
            "channel": { "alternatives": [{ "transcript": transcript, "confidence": 0.9 }] },
            "is_final": is_final,
            "speech_final": speech_final,
        })
        .to_string()
    }

    #[test]
    fn preserves_identity_and_finalizes_all_segments_in_a_mixed_utterance() {
        let mut results = Results::new(source(), 40.0);
        let mut sequence = 12;
        let events = results
            .receive(
                &message(0.0, 1.8, "Where is", false, false),
                2.0,
                &mut sequence,
            )
            .unwrap();
        let [TranscriptEvent::Upsert(first)] = events.as_slice() else {
            panic!("expected partial");
        };
        assert_eq!(first.source, source().source);
        assert_eq!(first.stream_epoch, source().stream_epoch);
        assert_eq!(first.sequence, 12);
        assert_eq!(first.revision, 1);
        assert_eq!(first.start_time, 40.0);

        let intermediate = message(0.0, 2.2, "Where is станция", false, false);
        let events = results.receive(&intermediate, 3.0, &mut sequence).unwrap();
        let [TranscriptEvent::Upsert(changed)] = events.as_slice() else {
            panic!("expected updated partial");
        };
        assert_eq!(changed.id, first.id);
        assert_eq!(changed.revision, 2);
        assert_eq!(changed.text, "Where is станция");
        assert!(results
            .receive(&intermediate, 3.0, &mut sequence)
            .unwrap()
            .is_empty());

        let committed = message(0.0, 2.0, "Where is", true, false);
        let events = results.receive(&committed, 3.0, &mut sequence).unwrap();
        let [TranscriptEvent::Finalize(finalized)] = events.as_slice() else {
            panic!("expected final for the first segment");
        };
        assert_eq!(finalized.id, first.id);
        assert_eq!(finalized.revision, 3);
        assert_eq!(finalized.end_time, 42.0);
        assert_eq!(finalized.finality, TranscriptFinality::Final);
        assert!(results
            .receive(&committed, 3.0, &mut sequence)
            .unwrap()
            .is_empty());
        assert!(results
            .receive(&intermediate, 3.0, &mut sequence)
            .unwrap()
            .is_empty());

        let events = results
            .receive(
                &message(2.0, 0.5, "станция?", true, true),
                3.0,
                &mut sequence,
            )
            .unwrap();
        let [TranscriptEvent::Finalize(second)] = events.as_slice() else {
            panic!("expected the utterance's final segment");
        };
        assert_ne!(second.id, first.id);
        assert_eq!(second.sequence, 13);
        assert_eq!(second.start_time, finalized.end_time);
        assert_eq!(second.text, "станция?");
        assert_eq!(sequence, 14);
    }

    #[test]
    fn retracts_uncommitted_results_at_a_new_interval_or_connection_reset() {
        let mut results = Results::new(source(), 2.0);
        let mut sequence = 0;
        let events = results
            .receive(
                &message(0.0, 0.3, "Maybe", false, false),
                1.0,
                &mut sequence,
            )
            .unwrap();
        let [TranscriptEvent::Upsert(first)] = events.as_slice() else {
            panic!("expected partial");
        };

        let events = results
            .receive(
                &message(0.5, 0.3, "Теперь", false, false),
                1.0,
                &mut sequence,
            )
            .unwrap();
        let [TranscriptEvent::Retract { id, revision, .. }, TranscriptEvent::Upsert(second)] =
            events.as_slice()
        else {
            panic!("expected retraction and next partial");
        };
        assert_eq!(*id, first.id);
        assert_eq!(*revision, 2);
        assert_ne!(second.id, first.id);
        assert!(
            matches!(results.retract(), Some(TranscriptEvent::Retract { id, revision: 2, .. }) if id == second.id)
        );
        assert!(results.retract().is_none());
    }

    #[test]
    fn timestamp_rounding_cannot_consume_the_next_audio_interval() {
        let mut results = Results::new(source(), 2.0);
        let mut sequence = 0;
        let first = results
            .receive(&message(0.0, 0.21, "First", true, true), 0.2, &mut sequence)
            .unwrap();
        let second = results
            .receive(&message(0.2, 0.2, "Second", true, true), 0.4, &mut sequence)
            .unwrap();
        let ([TranscriptEvent::Finalize(a)], [TranscriptEvent::Finalize(b)]) =
            (first.as_slice(), second.as_slice())
        else {
            panic!("a rounded end must leave the next interval available");
        };
        assert_eq!(a.end_time, 2.2);
        assert_eq!(a.end_time, b.start_time);
        assert_eq!(sequence, 2);
    }

    #[test]
    fn ignores_control_messages_and_rejects_malformed_or_out_of_range_results() {
        let mut results = Results::new(source(), 0.0);
        let mut sequence = 0;
        for control in [
            r#"{"type":"Metadata","channels":1}"#,
            r#"{"type":"UtteranceEnd","channel":[0],"last_word_end":0.25}"#,
            r#"{"type":"SpeechStarted","channel":[0],"timestamp":0.0}"#,
        ] {
            assert!(results
                .receive(control, 1.0, &mut sequence)
                .unwrap()
                .is_empty());
        }
        for malformed in [
            "not JSON".to_string(),
            r#"{"type":"Results","start":0.0}"#.to_string(),
            message(0.0, 0.2, "channel", true, false).replace("[0,1]", "[1,2]"),
            message(-0.5, 0.2, "negative", true, false),
            message(3.0, 0.2, "future", true, false),
            message(0.0, 0.2, "confidence", true, false).replace("0.9", "1.9"),
        ] {
            assert!(matches!(
                results.receive(&malformed, 1.0, &mut sequence),
                Err(CloudSpeechError::Protocol)
            ));
        }
        assert!(matches!(
            results.receive(
                r#"{"type":"Error","variant":"SchemaError","description":"private"}"#,
                1.0,
                &mut sequence
            ),
            Err(CloudSpeechError::Rejected)
        ));
        assert_eq!(sequence, 0);
        assert!(results.retract().is_none());
    }
}
