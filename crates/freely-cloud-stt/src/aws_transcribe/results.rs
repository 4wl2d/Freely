use freely_audio::StreamingSpeechSource;
use freely_core::{SegmentId, TranscriptEvent, TranscriptFinality, TranscriptSegment};
use freely_stt::CloudSpeechError;
use serde::Deserialize;
use std::{collections::VecDeque, ops::Range};

const MAX_EVENT_BYTES: usize = 256 * 1024;
const MAX_TRANSCRIPT_BYTES: usize = 64 * 1024;
const MAX_RESULTS_PER_EVENT: usize = 64;
const MAX_RESULT_ID_BYTES: usize = 128;
const MAX_COMPLETED_IDS: usize = 64;
const CURSOR_TOLERANCE_SECONDS: f64 = 0.050;
const BOUNDARY_TOLERANCE_SECONDS: f64 = 0.001;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct TranscriptEventPayload {
    transcript: Option<Transcript>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Transcript {
    #[serde(default)]
    results: Vec<SpeechResult>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct SpeechResult {
    result_id: Option<String>,
    start_time: Option<f64>,
    end_time: Option<f64>,
    is_partial: Option<bool>,
    #[serde(default)]
    alternatives: Vec<Alternative>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Alternative {
    transcript: Option<String>,
    #[serde(default)]
    items: Vec<Item>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Item {
    confidence: Option<f64>,
    #[serde(rename = "Type")]
    kind: Option<String>,
}

struct Pending {
    provider_id: Option<String>,
    provider_range: Range<f64>,
    segment: TranscriptSegment,
}

pub(super) struct Results {
    source: StreamingSpeechSource,
    origin: f64,
    pending: Option<Pending>,
    committed: Option<Range<f64>>,
    completed_ids: VecDeque<String>,
}

impl Results {
    pub(super) fn new(source: StreamingSpeechSource, origin: f64) -> Self {
        Self {
            source,
            origin,
            pending: None,
            committed: None,
            completed_ids: VecDeque::new(),
        }
    }

    pub(super) fn receive(
        &mut self,
        payload: &[u8],
        sent_seconds: f64,
        next_sequence: &mut u64,
    ) -> Result<Vec<TranscriptEvent>, CloudSpeechError> {
        if payload.len() > MAX_EVENT_BYTES
            || !sent_seconds.is_finite()
            || sent_seconds < 0.0
            || !self.origin.is_finite()
        {
            return Err(CloudSpeechError::Protocol);
        }
        let event: TranscriptEventPayload =
            serde_json::from_slice(payload).map_err(|_| CloudSpeechError::Protocol)?;
        let Some(transcript) = event.transcript else {
            return Ok(Vec::new());
        };
        if transcript.results.len() > MAX_RESULTS_PER_EVENT {
            return Err(CloudSpeechError::Protocol);
        }
        let mut events = Vec::new();
        for result in transcript.results {
            self.receive_result(result, sent_seconds, next_sequence, &mut events)?;
        }
        Ok(events)
    }

    fn receive_result(
        &mut self,
        result: SpeechResult,
        sent_seconds: f64,
        next_sequence: &mut u64,
        events: &mut Vec<TranscriptEvent>,
    ) -> Result<(), CloudSpeechError> {
        let result_id = result.result_id.filter(|id| !id.is_empty());
        if result_id
            .as_ref()
            .is_some_and(|id| id.len() > MAX_RESULT_ID_BYTES || id.chars().any(char::is_control))
        {
            return Err(CloudSpeechError::Protocol);
        }
        if result_id
            .as_ref()
            .is_some_and(|id| self.completed_ids.contains(id))
        {
            return Ok(());
        }

        let is_same_segment = self.pending.as_ref().is_some_and(|pending| {
            // A final may have a different ResultId from its partial results.
            same_result(pending.provider_id.as_deref(), result_id.as_deref())
                || result.start_time.is_some_and(|start| {
                    (pending.provider_range.start - start).abs() <= BOUNDARY_TOLERANCE_SECONDS
                })
        });
        let best = result.alternatives.into_iter().next();
        let Some(best) = best.filter(|alternative| {
            alternative
                .transcript
                .as_ref()
                .is_some_and(|text| !text.trim().is_empty())
        }) else {
            if result.is_partial == Some(false) && is_same_segment {
                if let Some(pending) = self.pending.take() {
                    events.push(retraction(&pending.segment));
                    self.commit_range(pending.provider_range, result_id, pending.provider_id);
                }
            }
            return Ok(());
        };
        let text = best.transcript.ok_or(CloudSpeechError::Protocol)?;
        if text.len() > MAX_TRANSCRIPT_BYTES {
            return Err(CloudSpeechError::Protocol);
        }
        let partial = result.is_partial.ok_or(CloudSpeechError::Protocol)?;
        let start = result.start_time.ok_or(CloudSpeechError::Protocol)?;
        let end = result.end_time.ok_or(CloudSpeechError::Protocol)?;
        if !start.is_finite()
            || !end.is_finite()
            || start < 0.0
            || end <= start
            || start >= sent_seconds
            || end > sent_seconds + CURSOR_TOLERANCE_SECONDS
        {
            return Err(CloudSpeechError::Protocol);
        }
        let end = end.min(sent_seconds);
        if self.committed.as_ref().is_some_and(|range| {
            start <= range.start || start + BOUNDARY_TOLERANCE_SECONDS < range.end
        }) || (!is_same_segment
            && self.pending.as_ref().is_some_and(|pending| {
                start + BOUNDARY_TOLERANCE_SECONDS < pending.provider_range.start
            }))
        {
            return Ok(());
        }
        let start_time = (self.origin + start).max(0.0);
        let end_time = (self.origin + end).max(0.0);
        if !start_time.is_finite() || !end_time.is_finite() {
            return Err(CloudSpeechError::Protocol);
        }
        if start_time >= end_time {
            // Audio can begin with pre-roll from before session zero.
            if !partial {
                if is_same_segment {
                    events.extend(self.retract());
                }
                self.commit_range(start..end, result_id, None);
            }
            return Ok(());
        }
        let confidence = confidence(&best.items)?;
        if !is_same_segment {
            events.extend(self.retract());
        }
        let (id, sequence, revision) = if let Some(pending) = &self.pending {
            let previous = &pending.segment;
            if partial
                && start_time == previous.start_time
                && end_time == previous.end_time
                && text == previous.text
                && confidence == previous.confidence
            {
                return Ok(());
            }
            (
                previous.id,
                previous.sequence,
                previous
                    .revision
                    .checked_add(1)
                    .ok_or(CloudSpeechError::Protocol)?,
            )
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
            text,
            confidence,
            finality: if partial {
                TranscriptFinality::Partial
            } else {
                TranscriptFinality::Final
            },
            revision,
        };
        let previous_id = self.pending.take().and_then(|pending| pending.provider_id);
        if partial {
            self.pending = Some(Pending {
                provider_id: result_id.or(previous_id),
                provider_range: start..end,
                segment: segment.clone(),
            });
            events.push(TranscriptEvent::Upsert(segment));
        } else {
            self.commit_range(start..end, result_id, previous_id);
            events.push(TranscriptEvent::Finalize(segment));
        }
        Ok(())
    }

    fn commit_range(
        &mut self,
        range: Range<f64>,
        result_id: Option<String>,
        previous_id: Option<String>,
    ) {
        self.committed = Some(range);
        for id in [result_id, previous_id].into_iter().flatten() {
            if !self.completed_ids.contains(&id) {
                if self.completed_ids.len() == MAX_COMPLETED_IDS {
                    self.completed_ids.pop_front();
                }
                self.completed_ids.push_back(id);
            }
        }
    }

    pub(super) fn retract(&mut self) -> Option<TranscriptEvent> {
        let pending = self.pending.take()?;
        Some(retraction(&pending.segment))
    }
}

fn same_result(left: Option<&str>, right: Option<&str>) -> bool {
    left.is_some() && left == right
}

fn retraction(segment: &TranscriptSegment) -> TranscriptEvent {
    TranscriptEvent::Retract {
        id: segment.id,
        source: segment.source,
        stream_epoch: segment.stream_epoch,
        revision: segment.revision.saturating_add(1),
        sequence: Some(segment.sequence),
    }
}

fn confidence(items: &[Item]) -> Result<Option<f64>, CloudSpeechError> {
    let mut sum = 0.0;
    let mut count = 0_u32;
    for value in items
        .iter()
        .filter(|item| item.kind.as_deref() != Some("punctuation"))
        .filter_map(|item| item.confidence)
    {
        if !(0.0..=1.0).contains(&value) {
            return Err(CloudSpeechError::Protocol);
        }
        sum += value;
        count += 1;
    }
    Ok((count != 0).then(|| sum / f64::from(count)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_core::{AudioSource, SourceEpoch};
    use serde_json::json;

    fn source() -> StreamingSpeechSource {
        StreamingSpeechSource {
            source: AudioSource::SystemAudio,
            stream_epoch: SourceEpoch::new(4),
            session_id: None,
        }
    }

    fn result(id: &str, start: f64, end: f64, partial: bool, text: &str) -> serde_json::Value {
        json!({
            "ResultId": id,
            "StartTime": start,
            "EndTime": end,
            "IsPartial": partial,
            "Alternatives": [{
                "Transcript": text,
                "Items": [
                    { "Type": "pronunciation", "Confidence": 0.8 },
                    { "Type": "pronunciation", "Confidence": 0.6 },
                    { "Type": "punctuation", "Confidence": 0.1 }
                ]
            }]
        })
    }

    fn event(results: &[serde_json::Value]) -> Vec<u8> {
        serde_json::to_vec(&json!({ "Transcript": { "Results": results } })).unwrap()
    }

    #[test]
    fn preserves_scope_sequence_and_identity_when_the_final_changes_provider_id() {
        let mut results = Results::new(source(), 10.0);
        let mut sequence = 7;
        let partial = result("partial-a", 0.025, 0.8, true, "blue");
        let output = results
            .receive(&event(&[partial.clone()]), 1.0, &mut sequence)
            .unwrap();
        let [TranscriptEvent::Upsert(first)] = output.as_slice() else {
            panic!("expected a partial event");
        };
        assert_eq!(
            (first.source, first.stream_epoch),
            (source().source, source().stream_epoch)
        );
        assert_eq!(
            (first.sequence, first.revision, first.start_time),
            (7, 1, 10.025)
        );
        assert!(results
            .receive(&event(&[partial]), 1.0, &mut sequence)
            .unwrap()
            .is_empty());

        let update = result("partial-b", 0.025, 1.12, true, "blue block");
        let output = results
            .receive(&event(&[update]), 1.2, &mut sequence)
            .unwrap();
        let [TranscriptEvent::Upsert(update)] = output.as_slice() else {
            panic!("expected updated partial");
        };
        assert_eq!(
            (update.id, update.sequence, update.revision),
            (first.id, first.sequence, 2)
        );
        let done = result("final-id", 0.025, 1.21, false, "blue block.");
        let output = results
            .receive(&event(&[done.clone()]), 1.2, &mut sequence)
            .unwrap();
        let [TranscriptEvent::Finalize(finalized)] = output.as_slice() else {
            panic!("expected a final event");
        };
        assert_eq!(
            (finalized.id, finalized.sequence, finalized.revision),
            (first.id, first.sequence, 3)
        );
        assert_eq!(finalized.finality, TranscriptFinality::Final);
        assert_eq!(finalized.end_time, 11.2);
        assert!((finalized.confidence.unwrap() - 0.7).abs() < 1e-12);
        assert!(results
            .receive(&event(&[done]), 1.2, &mut sequence)
            .unwrap()
            .is_empty());
        let late = result("partial-a", 0.025, 0.9, true, "blue");
        assert!(results
            .receive(&event(&[late]), 1.2, &mut sequence)
            .unwrap()
            .is_empty());
        assert_eq!(sequence, 8);
    }

    #[test]
    fn handles_batched_segments_and_retracts_an_abandoned_partial() {
        let mut results = Results::new(source(), 0.0);
        let mut sequence = 1;
        let payload = event(&[
            result("final-one", 0.0, 0.4, false, "one"),
            result("partial-two", 0.4, 0.8, true, "two"),
        ]);
        let output = results.receive(&payload, 1.0, &mut sequence).unwrap();
        let [TranscriptEvent::Finalize(first), TranscriptEvent::Upsert(second)] = output.as_slice()
        else {
            panic!("expected both segments");
        };
        assert_eq!((first.sequence, second.sequence), (1, 2));
        let superseding = result("partial-three", 0.8, 1.1, true, "three");
        let output = results
            .receive(&event(&[superseding]), 1.2, &mut sequence)
            .unwrap();
        let [TranscriptEvent::Retract { id, revision, .. }, TranscriptEvent::Upsert(third)] =
            output.as_slice()
        else {
            panic!("expected retraction and new partial");
        };
        assert_eq!((*id, *revision, third.sequence), (second.id, 2, 3));
        assert!(
            matches!(results.retract(), Some(TranscriptEvent::Retract { id, revision: 2, .. }) if id == third.id)
        );
        assert!(results.retract().is_none());
    }

    #[test]
    fn accepts_empty_results_and_does_not_invent_out_of_range_time() {
        let mut results = Results::new(source(), 2.0);
        let mut sequence = 1;
        assert!(results
            .receive(&event(&[]), 0.0, &mut sequence)
            .unwrap()
            .is_empty());
        assert_eq!(
            results
                .receive(
                    &event(&[result("bad", 0.2, 0.9, true, "text")]),
                    0.5,
                    &mut sequence
                )
                .unwrap_err(),
            CloudSpeechError::Protocol
        );
        assert_eq!(sequence, 1);
    }

    #[test]
    fn accepts_a_shorter_partial_revision_and_an_empty_final_for_its_id() {
        let mut results = Results::new(source(), 0.0);
        let mut sequence = 1;
        let first = event(&[result("changing", 0.0, 1.0, true, "blue or white")]);
        let output = results.receive(&first, 1.0, &mut sequence).unwrap();
        let [TranscriptEvent::Upsert(first)] = output.as_slice() else {
            panic!("expected a partial");
        };
        let update = event(&[result("changing", 0.0, 0.9, true, "blue")]);
        let output = results.receive(&update, 1.0, &mut sequence).unwrap();
        let [TranscriptEvent::Upsert(update)] = output.as_slice() else {
            panic!("expected the provider's shorter revision");
        };
        assert_eq!(
            (update.id, update.revision, update.end_time),
            (first.id, 2, 0.9)
        );
        let empty = event(&[json!({ "ResultId": "changing", "IsPartial": false })]);
        let output = results.receive(&empty, 1.0, &mut sequence).unwrap();
        assert!(
            matches!(output.as_slice(), [TranscriptEvent::Retract { id, revision: 3, .. }] if *id == first.id)
        );
        assert!(results.retract().is_none());
    }
}
