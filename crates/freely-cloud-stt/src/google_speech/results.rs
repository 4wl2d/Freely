use super::protocol::{RecognitionResult, StreamingResponse, TimeOffset};
use freely_audio::StreamingSpeechSource;
use freely_core::{SegmentId, TranscriptEvent, TranscriptFinality, TranscriptSegment};
use freely_stt::CloudSpeechError;

const MAX_RESULTS: usize = 64;
const MAX_TEXT_BYTES: usize = 64 * 1024;
const CURSOR_TOLERANCE: f64 = 0.050;

pub(super) struct Results {
    source: StreamingSpeechSource,
    origin: f64,
    committed_end: f64,
    pending: Option<TranscriptSegment>,
}

impl Results {
    pub(super) fn new(source: StreamingSpeechSource, origin: f64) -> Self {
        Self {
            source,
            origin,
            committed_end: 0.0,
            pending: None,
        }
    }

    pub(super) fn receive(
        &mut self,
        response: StreamingResponse,
        sent_seconds: f64,
        next_sequence: &mut u64,
    ) -> Result<Vec<TranscriptEvent>, CloudSpeechError> {
        if !sent_seconds.is_finite()
            || sent_seconds < 0.0
            || !self.origin.is_finite()
            || !(self.origin + sent_seconds).is_finite()
            || response.results.len() > MAX_RESULTS
        {
            return Err(CloudSpeechError::Protocol);
        }

        // Google sends at most one new final, ahead of its current interim suffix.
        let mut interim = response.results.as_slice();
        let finalized = match interim.split_first() {
            Some((first, rest)) if first.is_final => {
                interim = rest;
                portion(first, self.committed_end, sent_seconds)?
            }
            _ => None,
        };
        let interim_floor = finalized
            .as_ref()
            .map_or(self.committed_end, |result| result.end);
        let mut interim_end = interim_floor;
        let mut interim_start = None;
        let mut interim_text = String::new();
        let mut received_interim = false;
        for result in interim {
            if result.is_final {
                return Err(CloudSpeechError::Protocol);
            }
            if let Some(part) = portion(result, interim_floor, sent_seconds)? {
                if part.end < interim_end {
                    return Err(CloudSpeechError::Protocol);
                }
                received_interim = true;
                if !part.text.trim().is_empty() {
                    interim_start.get_or_insert(part.start.max(interim_end));
                }
                interim_end = part.end;
                if interim_text.len() + part.text.len() > MAX_TEXT_BYTES {
                    return Err(CloudSpeechError::Protocol);
                }
                // A response may split contiguous text into results with different stability.
                // Preserve the provider's spacing between those portions.
                interim_text.push_str(part.text);
            }
        }

        let mut events = Vec::new();
        if let Some(part) = finalized {
            self.committed_end = part.end;
            let (start, end) = self.session_range(part.start, part.end);
            if start < end && !part.text.trim().is_empty() {
                let segment = self.make_segment(
                    start,
                    end,
                    part.text.trim().to_owned(),
                    part.confidence,
                    TranscriptFinality::Final,
                    next_sequence,
                )?;
                self.pending = None;
                events.push(TranscriptEvent::Finalize(segment));
            } else {
                events.extend(self.retract());
            }
        }

        if let Some(start) = interim_start {
            let (start, end) = self.session_range(start, interim_end);
            let text = interim_text.trim();
            if start < end
                && !self.pending.as_ref().is_some_and(|segment| {
                    segment.start_time == start && segment.end_time == end && segment.text == text
                })
            {
                let segment = self.make_segment(
                    start,
                    end,
                    text.to_owned(),
                    None,
                    TranscriptFinality::Partial,
                    next_sequence,
                )?;
                self.pending = Some(segment.clone());
                events.push(TranscriptEvent::Upsert(segment));
            }
        } else if received_interim {
            events.extend(self.retract());
        }
        Ok(events)
    }

    fn session_range(&self, start: f64, end: f64) -> (f64, f64) {
        ((self.origin + start).max(0.0), (self.origin + end).max(0.0))
    }

    fn make_segment(
        &self,
        start_time: f64,
        end_time: f64,
        text: String,
        confidence: Option<f64>,
        finality: TranscriptFinality,
        next_sequence: &mut u64,
    ) -> Result<TranscriptSegment, CloudSpeechError> {
        let (id, sequence, revision) = match &self.pending {
            Some(segment) => (
                segment.id,
                segment.sequence,
                segment
                    .revision
                    .checked_add(1)
                    .ok_or(CloudSpeechError::Protocol)?,
            ),
            None => {
                let sequence = *next_sequence;
                *next_sequence = sequence.checked_add(1).ok_or(CloudSpeechError::Protocol)?;
                (SegmentId::new(), sequence, 1)
            }
        };
        Ok(TranscriptSegment {
            id,
            source: self.source.source,
            stream_epoch: self.source.stream_epoch,
            sequence,
            start_time,
            end_time,
            text,
            confidence,
            finality,
            revision,
        })
    }

    pub(super) fn retract(&mut self) -> Option<TranscriptEvent> {
        let segment = self.pending.take()?;
        Some(TranscriptEvent::Retract {
            id: segment.id,
            source: segment.source,
            stream_epoch: segment.stream_epoch,
            revision: segment.revision.saturating_add(1),
            sequence: Some(segment.sequence),
        })
    }
}

struct Portion<'a> {
    start: f64,
    end: f64,
    text: &'a str,
    confidence: Option<f64>,
}

fn portion(
    result: &RecognitionResult,
    floor: f64,
    sent_seconds: f64,
) -> Result<Option<Portion<'_>>, CloudSpeechError> {
    let best = result.alternatives.first();
    let text = best.map_or("", |alternative| alternative.transcript.as_str());
    if text.len() > MAX_TEXT_BYTES {
        return Err(CloudSpeechError::Protocol);
    }
    let Some(offset) = result.result_end_offset else {
        return if text.trim().is_empty() {
            Ok(None)
        } else {
            Err(CloudSpeechError::Protocol)
        };
    };
    let raw_end = seconds(offset)?;
    if raw_end > sent_seconds + CURSOR_TOLERANCE {
        return Err(CloudSpeechError::Protocol);
    }
    let end = raw_end.min(sent_seconds);
    if end <= floor {
        return Ok(None);
    }

    let word_start = best
        .and_then(|alternative| alternative.words.first())
        .and_then(|word| word.start_offset)
        .map(seconds)
        .transpose()?;
    if word_start.is_some_and(|start| start > raw_end + CURSOR_TOLERANCE) {
        return Err(CloudSpeechError::Protocol);
    }
    // Word offsets may be unavailable for this model or round to the result end.
    let start = word_start.filter(|&start| start < end).unwrap_or(floor);
    let confidence = if result.is_final {
        let value = best.map_or(0.0, |alternative| alternative.confidence);
        if !(0.0..=1.0).contains(&value) {
            return Err(CloudSpeechError::Protocol);
        }
        (value > 0.0).then_some(f64::from(value))
    } else {
        None
    };
    Ok(Some(Portion {
        start: start.max(floor),
        end,
        text,
        confidence,
    }))
}

fn seconds(offset: TimeOffset) -> Result<f64, CloudSpeechError> {
    if offset.seconds < 0 || !(0..1_000_000_000).contains(&offset.nanos) {
        return Err(CloudSpeechError::Protocol);
    }
    Ok(offset.seconds as f64 + f64::from(offset.nanos) / 1e9)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::google_speech::protocol::{Alternative, WordInfo};
    use freely_core::{AudioSource, SourceEpoch};

    fn source() -> StreamingSpeechSource {
        StreamingSpeechSource {
            source: AudioSource::SystemAudio,
            stream_epoch: SourceEpoch::new(7),
            session_id: None,
        }
    }

    fn offset(milliseconds: u32) -> TimeOffset {
        TimeOffset {
            seconds: i64::from(milliseconds / 1000),
            nanos: ((milliseconds % 1000) * 1_000_000) as i32,
        }
    }

    fn result(text: &str, end_ms: u32, is_final: bool) -> RecognitionResult {
        RecognitionResult {
            alternatives: vec![Alternative {
                transcript: text.into(),
                confidence: if is_final { 0.75 } else { 0.0 },
                ..Default::default()
            }],
            is_final,
            result_end_offset: Some(offset(end_ms)),
        }
    }

    fn response(results: Vec<RecognitionResult>) -> StreamingResponse {
        StreamingResponse {
            results,
            ..Default::default()
        }
    }

    #[test]
    fn combines_interim_portions_and_reuses_identity_when_the_prefix_finalizes() {
        let mut state = Results::new(source(), 2.0);
        let mut sequence = 12;
        let update = response(vec![
            result("мы обсудили", 500, false),
            result(" пла", 750, false),
            // Adjacent portions can share an end after cursor clipping.
            result("н", 751, false),
        ]);
        let initial = state.receive(update.clone(), 0.75, &mut sequence).unwrap();
        let [TranscriptEvent::Upsert(initial)] = initial.as_slice() else {
            panic!("expected one combined partial");
        };
        assert_eq!(initial.text, "мы обсудили план");
        assert_eq!((initial.start_time, initial.end_time), (2.0, 2.75));
        assert_eq!(initial.sequence, 12);
        assert!(state
            .receive(update, 0.75, &mut sequence)
            .unwrap()
            .is_empty());

        let update = response(vec![
            result("мы обсудили", 500, true),
            result("план", 750, false),
        ]);
        let events = state.receive(update.clone(), 1.0, &mut sequence).unwrap();
        let [TranscriptEvent::Finalize(first), TranscriptEvent::Upsert(next)] = events.as_slice()
        else {
            panic!("expected a final and its new interim suffix");
        };
        assert_eq!((first.id, first.sequence), (initial.id, initial.sequence));
        assert_eq!(first.revision, initial.revision + 1);
        assert_eq!(first.finality, TranscriptFinality::Final);
        assert_eq!(first.confidence, Some(0.75));
        assert_eq!((next.start_time, next.end_time), (2.5, 2.75));
        assert_ne!(next.id, first.id);
        assert_eq!(next.sequence, first.sequence + 1);
        assert!(state
            .receive(update, 1.0, &mut sequence)
            .unwrap()
            .is_empty());
        assert!(matches!(
            state.retract(),
            Some(TranscriptEvent::Retract { id, revision, .. })
                if id == next.id && revision == next.revision + 1
        ));
    }

    #[test]
    fn clips_pre_roll_to_session_zero_and_uses_available_word_offset() {
        let mut state = Results::new(source(), -0.25);
        let mut sequence = 0;
        assert!(state
            .receive(
                response(vec![result("before", 125, true)]),
                0.5,
                &mut sequence
            )
            .unwrap()
            .is_empty());
        let mut first = result("first", 500, true);
        first.alternatives[0].words.push(WordInfo {
            start_offset: Some(offset(375)),
            ..Default::default()
        });
        let events = state
            .receive(
                response(vec![first, result("second", 750, false)]),
                0.75,
                &mut sequence,
            )
            .unwrap();
        let [TranscriptEvent::Finalize(first), TranscriptEvent::Upsert(second)] = events.as_slice()
        else {
            panic!("expected only segments overlapping the meeting");
        };
        assert_eq!((first.start_time, first.end_time), (0.125, 0.25));
        assert_eq!((second.start_time, second.end_time), (0.25, 0.5));

        let mut overlapping = Results::new(source(), -0.25);
        let events = overlapping
            .receive(
                response(vec![result("at start", 500, true)]),
                0.5,
                &mut sequence,
            )
            .unwrap();
        assert!(matches!(
            events.as_slice(),
            [TranscriptEvent::Finalize(segment)]
                if (segment.start_time, segment.end_time) == (0.0, 0.25)
        ));
    }

    #[test]
    fn rejects_unsent_offsets_and_malformed_order_without_consuming_identity() {
        let mut state = Results::new(source(), 0.0);
        let mut sequence = 0;
        for invalid in [
            vec![result("past cursor", 300, true)],
            vec![
                result("valid prefix", 100, true),
                result("second final", 200, true),
            ],
        ] {
            assert!(matches!(
                state.receive(response(invalid), 0.2, &mut sequence),
                Err(CloudSpeechError::Protocol)
            ));
            assert_eq!(sequence, 0);
        }
        let events = state
            .receive(
                response(vec![result("accepted", 125, false)]),
                0.1,
                &mut sequence,
            )
            .unwrap();
        assert!(matches!(
            events.as_slice(),
            [TranscriptEvent::Upsert(segment)] if segment.end_time == 0.1
        ));
    }
}
