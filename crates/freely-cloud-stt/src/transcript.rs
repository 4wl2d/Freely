//! Map one provider utterance to Freely's ordered, revisioned transcript.
//!
//! Adapters decide which messages describe the same utterance. Sequence
//! numbers belong to the source, so the caller retains the counter across
//! connections. A partial, its final and any retraction share one identity.

use freely_audio::{StreamingSpeechOutput, StreamingSpeechSource};
use freely_core::{SegmentId, TranscriptEvent, TranscriptFinality, TranscriptSegment};
use freely_stt::CloudSpeechError;
use std::ops::Range;

pub(super) const MAX_TRANSCRIPT_BYTES: usize = StreamingSpeechOutput::MAX_TRANSCRIPT_BYTES;

pub(super) fn take_sequence(next: &mut u64) -> Result<u64, CloudSpeechError> {
    let sequence = *next;
    *next = sequence.checked_add(1).ok_or(CloudSpeechError::Protocol)?;
    Ok(sequence)
}

pub(super) fn next_revision(segment: &TranscriptSegment) -> Result<u64, CloudSpeechError> {
    segment
        .revision
        .checked_add(1)
        .ok_or(CloudSpeechError::Protocol)
}

pub(super) fn segment(
    source: StreamingSpeechSource,
    previous: Option<&TranscriptSegment>,
    next_sequence: &mut u64,
    time: Range<f64>,
    text: String,
    confidence: Option<f64>,
    finality: TranscriptFinality,
) -> Result<TranscriptSegment, CloudSpeechError> {
    let (id, sequence, revision) = match previous {
        Some(segment) => (segment.id, segment.sequence, next_revision(segment)?),
        None => (SegmentId::new(), take_sequence(next_sequence)?, 1),
    };
    Ok(TranscriptSegment {
        id,
        source: source.source,
        stream_epoch: source.stream_epoch,
        sequence,
        start_time: time.start,
        end_time: time.end,
        text,
        confidence,
        finality,
        revision,
    })
}

pub(super) fn retraction(segment: &TranscriptSegment) -> TranscriptEvent {
    TranscriptEvent::Retract {
        id: segment.id,
        source: segment.source,
        stream_epoch: segment.stream_epoch,
        revision: segment.revision.saturating_add(1),
        sequence: Some(segment.sequence),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_core::{AudioSource, SourceEpoch};

    #[test]
    fn an_exhausted_counter_never_wraps_or_consumes_another_identity() {
        let source = StreamingSpeechSource {
            source: AudioSource::SystemAudio,
            stream_epoch: SourceEpoch::new(1),
            session_id: None,
        };
        let mut next = u64::MAX - 1;
        let mut partial = segment(
            source,
            None,
            &mut next,
            0.0..1.0,
            "one".into(),
            None,
            TranscriptFinality::Partial,
        )
        .unwrap();
        assert_eq!(next, u64::MAX);
        assert_eq!(take_sequence(&mut next), Err(CloudSpeechError::Protocol));
        assert_eq!(next, u64::MAX);
        partial.revision = u64::MAX;
        assert_eq!(next_revision(&partial), Err(CloudSpeechError::Protocol));
        assert!(matches!(
            retraction(&partial),
            TranscriptEvent::Retract {
                revision: u64::MAX,
                ..
            }
        ));
    }
}
