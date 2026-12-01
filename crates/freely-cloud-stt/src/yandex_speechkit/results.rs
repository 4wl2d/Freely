use super::{
    wire::{response::Event, Alternative, AlternativeUpdate, AudioCursors, StreamingResponse},
    SAMPLE_RATE,
};
use freely_audio::StreamingSpeechSource;
use freely_core::{SegmentId, TranscriptEvent, TranscriptFinality, TranscriptSegment};
use freely_stt::CloudSpeechError;
use std::{collections::VecDeque, ops::Range};

const MAX_TRANSCRIPT_BYTES: usize = 64 * 1024;
const MAX_REFINABLE_FINALS: usize = 16;
const CLOCK_TOLERANCE_MS: i64 = 50;

pub(super) struct Results {
    source: StreamingSpeechSource,
    origin: f64,
    pending: Option<(i64, TranscriptSegment)>,
    final_index: Option<i64>,
    final_time_ms: i64,
    recent_finals: VecDeque<(i64, TranscriptSegment)>,
}

impl Results {
    pub(super) fn new(source: StreamingSpeechSource, origin: f64) -> Self {
        Self {
            source,
            origin,
            pending: None,
            final_index: None,
            final_time_ms: 0,
            recent_finals: VecDeque::new(),
        }
    }

    pub(super) fn receive(
        &mut self,
        response: StreamingResponse,
        sent_samples: u64,
        next_sequence: &mut u64,
    ) -> Result<Vec<TranscriptEvent>, CloudSpeechError> {
        let sent_ms = i64::try_from(u128::from(sent_samples) * 1000 / u128::from(SAMPLE_RATE))
            .map_err(|_| CloudSpeechError::Protocol)?;
        if !self.origin.is_finite() {
            return Err(CloudSpeechError::Protocol);
        }
        let event = match response.event {
            Some(Event::Partial(update)) => {
                let cursors = audio_cursors(response.audio_cursors, sent_ms)?;
                self.partial(update, cursors, sent_ms, next_sequence)?
            }
            Some(Event::Final(update)) => {
                let cursors = audio_cursors(response.audio_cursors, sent_ms)?;
                self.finalize(update, cursors, sent_ms, next_sequence)?
            }
            Some(Event::Refinement(refinement)) => {
                self.refine(refinement.final_index, refinement.normalized_text)?
            }
            Some(Event::EndOfUtterance(boundary)) => {
                let boundary_ms = checked_time(boundary.time_ms, sent_ms)?;
                if self
                    .pending
                    .as_ref()
                    .is_some_and(|(start_ms, _)| *start_ms < boundary_ms)
                {
                    self.retract()
                } else {
                    None
                }
            }
            _ => None,
        };
        Ok(event.into_iter().collect())
    }

    fn partial(
        &mut self,
        update: AlternativeUpdate,
        cursors: AudioCursors,
        sent_ms: i64,
        next_sequence: &mut u64,
    ) -> Result<Option<TranscriptEvent>, CloudSpeechError> {
        if self
            .final_index
            .is_some_and(|index| cursors.final_index < index)
        {
            return Ok(None);
        }
        let Some(alternative) = best_alternative(update)? else {
            return Ok(None);
        };
        let range = self.alternative_range(&alternative, cursors.partial_time_ms, sent_ms)?;
        let Some(segment) = self.segment(
            alternative.text,
            &range,
            TranscriptFinality::Partial,
            next_sequence,
        )?
        else {
            return Ok(None);
        };
        self.pending = Some((range.start, segment.clone()));
        Ok(Some(TranscriptEvent::Upsert(segment)))
    }

    fn finalize(
        &mut self,
        update: AlternativeUpdate,
        cursors: AudioCursors,
        sent_ms: i64,
        next_sequence: &mut u64,
    ) -> Result<Option<TranscriptEvent>, CloudSpeechError> {
        if self
            .final_index
            .is_some_and(|index| cursors.final_index <= index)
        {
            return Ok(None);
        }
        let mut final_time_ms = self.final_time_ms.max(cursors.final_time_ms);
        let mut segment = None;
        if let Some(alternative) = best_alternative(update)? {
            let range = self.alternative_range(&alternative, cursors.final_time_ms, sent_ms)?;
            final_time_ms = final_time_ms.max(range.end);
            segment = self.segment(
                alternative.text,
                &range,
                TranscriptFinality::Final,
                next_sequence,
            )?;
        }
        self.final_index = Some(cursors.final_index);
        self.final_time_ms = final_time_ms;
        let Some(segment) = segment else {
            if self
                .pending
                .as_ref()
                .is_some_and(|(start_ms, _)| *start_ms < final_time_ms)
            {
                return Ok(self.retract());
            }
            return Ok(None);
        };
        self.pending = None;
        if self.recent_finals.len() == MAX_REFINABLE_FINALS {
            self.recent_finals.pop_front();
        }
        self.recent_finals
            .push_back((cursors.final_index, segment.clone()));
        Ok(Some(TranscriptEvent::Finalize(segment)))
    }

    fn refine(
        &mut self,
        final_index: i64,
        update: Option<AlternativeUpdate>,
    ) -> Result<Option<TranscriptEvent>, CloudSpeechError> {
        let Some((_, previous)) = self
            .recent_finals
            .iter_mut()
            .find(|(index, _)| *index == final_index)
        else {
            return Ok(None);
        };
        let Some(update) = update else {
            return Ok(None);
        };
        let Some(alternative) = best_alternative(update)? else {
            return Ok(None);
        };
        if alternative.text == previous.text {
            return Ok(None);
        }
        previous.revision = next_revision(previous)?;
        previous.text = alternative.text;
        Ok(Some(TranscriptEvent::Revise(previous.clone())))
    }

    fn alternative_range(
        &self,
        alternative: &Alternative,
        cursor_ms: i64,
        sent_ms: i64,
    ) -> Result<Range<i64>, CloudSpeechError> {
        let mut start = alternative.start_time_ms;
        let mut end = alternative.end_time_ms;
        if start == 0 && end == 0 {
            // The provider can omit aggregate timings. Prefer word timings
            // when present, otherwise use its processed-audio cursor.
            if let Some(first) = alternative.words.first() {
                start = first.start_time_ms;
                end = first.end_time_ms;
                let mut previous_start = start;
                for word in &alternative.words {
                    if word.start_time_ms < previous_start || word.end_time_ms < word.start_time_ms
                    {
                        return Err(CloudSpeechError::Protocol);
                    }
                    previous_start = word.start_time_ms;
                    end = end.max(word.end_time_ms);
                }
            } else {
                return Ok(self.final_time_ms..cursor_ms);
            }
        }
        if end < start {
            return Err(CloudSpeechError::Protocol);
        }
        let start = checked_time(start, sent_ms)?.max(self.final_time_ms);
        let end = checked_time(end, sent_ms)?;
        Ok(start..end)
    }

    fn segment(
        &self,
        text: String,
        range: &Range<i64>,
        finality: TranscriptFinality,
        next_sequence: &mut u64,
    ) -> Result<Option<TranscriptSegment>, CloudSpeechError> {
        let start_time = (self.origin + range.start as f64 / 1000.0).max(0.0);
        let end_time = (self.origin + range.end as f64 / 1000.0).max(0.0);
        if start_time >= end_time {
            return Ok(None);
        }
        let (id, sequence, revision) = if let Some((_, previous)) = &self.pending {
            if finality == TranscriptFinality::Partial
                && previous.text == text
                && previous.start_time == start_time
                && previous.end_time == end_time
            {
                return Ok(None);
            }
            (previous.id, previous.sequence, next_revision(previous)?)
        } else {
            let sequence = *next_sequence;
            *next_sequence = sequence.checked_add(1).ok_or(CloudSpeechError::Protocol)?;
            (SegmentId::new(), sequence, 1)
        };
        Ok(Some(TranscriptSegment {
            id,
            source: self.source.source,
            stream_epoch: self.source.stream_epoch,
            sequence,
            start_time,
            end_time,
            text,
            confidence: None,
            finality,
            revision,
        }))
    }

    pub(super) fn retract(&mut self) -> Option<TranscriptEvent> {
        let (_, segment) = self.pending.take()?;
        Some(TranscriptEvent::Retract {
            id: segment.id,
            source: segment.source,
            stream_epoch: segment.stream_epoch,
            revision: segment.revision.saturating_add(1),
            sequence: Some(segment.sequence),
        })
    }
}

fn audio_cursors(
    cursors: Option<AudioCursors>,
    sent_ms: i64,
) -> Result<AudioCursors, CloudSpeechError> {
    let mut cursors = cursors.ok_or(CloudSpeechError::Protocol)?;
    if cursors.final_index < 0 {
        return Err(CloudSpeechError::Protocol);
    }
    checked_time(cursors.received_data_ms, sent_ms)?;
    cursors.partial_time_ms = checked_time(cursors.partial_time_ms, sent_ms)?;
    cursors.final_time_ms = checked_time(cursors.final_time_ms, sent_ms)?;
    Ok(cursors)
}

fn checked_time(time_ms: i64, sent_ms: i64) -> Result<i64, CloudSpeechError> {
    if time_ms < 0 || time_ms > sent_ms.saturating_add(CLOCK_TOLERANCE_MS) {
        return Err(CloudSpeechError::Protocol);
    }
    Ok(time_ms.min(sent_ms))
}

fn best_alternative(update: AlternativeUpdate) -> Result<Option<Alternative>, CloudSpeechError> {
    let Some(alternative) = update.alternatives.into_iter().next() else {
        return Ok(None);
    };
    if alternative.text.len() > MAX_TRANSCRIPT_BYTES {
        return Err(CloudSpeechError::Protocol);
    }
    Ok((!alternative.text.trim().is_empty()).then_some(alternative))
}

fn next_revision(segment: &TranscriptSegment) -> Result<u64, CloudSpeechError> {
    segment
        .revision
        .checked_add(1)
        .ok_or(CloudSpeechError::Protocol)
}

#[cfg(test)]
mod tests {
    use super::super::wire::{EouUpdate, FinalRefinement, Word};
    use super::*;
    use freely_core::{AudioSource, SourceEpoch};

    fn source() -> StreamingSpeechSource {
        StreamingSpeechSource {
            source: AudioSource::SystemAudio,
            stream_epoch: SourceEpoch::new(3),
            session_id: None,
        }
    }

    fn alternative(text: &str, start: i64, end: i64) -> AlternativeUpdate {
        AlternativeUpdate {
            alternatives: vec![Alternative {
                text: text.to_owned(),
                start_time_ms: start,
                end_time_ms: end,
                words: Vec::new(),
            }],
        }
    }

    fn response(event: Event, final_index: i64, processed_ms: i64) -> StreamingResponse {
        StreamingResponse {
            event: Some(event),
            audio_cursors: Some(AudioCursors {
                received_data_ms: processed_ms,
                partial_time_ms: processed_ms,
                final_time_ms: processed_ms,
                final_index,
            }),
        }
    }

    fn one(
        results: &mut Results,
        response: StreamingResponse,
        sent_samples: u64,
        sequence: &mut u64,
    ) -> TranscriptEvent {
        let mut events = results.receive(response, sent_samples, sequence).unwrap();
        assert_eq!(events.len(), 1);
        events.remove(0)
    }

    #[test]
    fn keeps_one_segment_across_partials_final_and_normalization() {
        let mut results = Results::new(source(), 8.0);
        let mut sequence = 7;
        let sent = u64::from(SAMPLE_RATE);
        let TranscriptEvent::Upsert(first) = one(
            &mut results,
            response(Event::Partial(alternative("два", 100, 400)), 0, 400),
            sent,
            &mut sequence,
        ) else {
            panic!("expected a partial");
        };
        let TranscriptEvent::Upsert(updated) = one(
            &mut results,
            response(Event::Partial(alternative("два часа", 130, 620)), 0, 620),
            sent,
            &mut sequence,
        ) else {
            panic!("expected a partial update");
        };
        assert!(results
            .receive(
                response(Event::Partial(alternative("два часа", 130, 620)), 0, 620),
                sent,
                &mut sequence,
            )
            .unwrap()
            .is_empty());
        let TranscriptEvent::Finalize(finalized) = one(
            &mut results,
            response(Event::Final(alternative("два часа", 129, 640)), 1, 680),
            sent,
            &mut sequence,
        ) else {
            panic!("expected a final");
        };
        let TranscriptEvent::Revise(normalized) = one(
            &mut results,
            response(
                Event::Refinement(FinalRefinement {
                    final_index: 1,
                    normalized_text: Some(alternative("2 часа", 0, 0)),
                }),
                1,
                680,
            ),
            sent,
            &mut sequence,
        ) else {
            panic!("expected a normalized revision");
        };
        assert_eq!(first.id, updated.id);
        assert_eq!(first.id, finalized.id);
        assert_eq!(first.id, normalized.id);
        assert_eq!(sequence, 8);
        assert_eq!(normalized.sequence, 7);
        assert_eq!(normalized.finality, TranscriptFinality::Final);
        assert_eq!(normalized.revision, 4);
        assert_eq!(normalized.start_time, 8.129);
        assert_eq!(normalized.end_time, 8.64);
        assert_eq!(normalized.text, "2 часа");
    }

    #[test]
    fn rejects_overshoot_without_publishing_and_rebases_word_timing() {
        let mut results = Results::new(source(), -0.250);
        let mut sequence = 12;
        let sent = u64::from(SAMPLE_RATE);
        let bad = results.receive(
            response(Event::Partial(alternative("invalid", 300, 1100)), 0, 500),
            sent,
            &mut sequence,
        );
        assert!(matches!(bad, Err(CloudSpeechError::Protocol)));
        assert_eq!(sequence, 12);
        let update = AlternativeUpdate {
            alternatives: vec![Alternative {
                text: "hello".into(),
                start_time_ms: 0,
                end_time_ms: 0,
                words: vec![Word {
                    start_time_ms: 200,
                    end_time_ms: 1030,
                }],
            }],
        };
        let TranscriptEvent::Upsert(segment) = one(
            &mut results,
            response(Event::Partial(update), 0, 1000),
            sent,
            &mut sequence,
        ) else {
            panic!("expected a partial");
        };
        assert_eq!((segment.start_time, segment.end_time), (0.0, 0.75));
    }

    #[test]
    fn end_of_utterance_retracts_only_the_partial_it_covers() {
        let mut results = Results::new(source(), 2.0);
        let mut sequence = 0;
        let sent = u64::from(SAMPLE_RATE);
        let TranscriptEvent::Upsert(partial) = one(
            &mut results,
            response(Event::Partial(alternative("next", 400, 720)), 0, 720),
            sent,
            &mut sequence,
        ) else {
            panic!("expected a partial");
        };
        assert!(results
            .receive(
                response(Event::EndOfUtterance(EouUpdate { time_ms: 400 }), 0, 720),
                sent,
                &mut sequence,
            )
            .unwrap()
            .is_empty());
        let TranscriptEvent::Retract { id, revision, .. } = one(
            &mut results,
            response(Event::EndOfUtterance(EouUpdate { time_ms: 750 }), 0, 750),
            sent,
            &mut sequence,
        ) else {
            panic!("expected a retraction");
        };
        assert_eq!(id, partial.id);
        assert_eq!(revision, partial.revision + 1);
        assert!(results.retract().is_none());
    }

    #[test]
    fn repeated_finals_and_evicted_refinements_cannot_publish_again() {
        let mut results = Results::new(source(), 0.0);
        let mut sequence = 0;
        let sent = 2 * u64::from(SAMPLE_RATE);
        for index in 1..=17 {
            let end = index * 100;
            let event = Event::Final(alternative("final", end - 100, end));
            assert!(matches!(
                one(
                    &mut results,
                    response(event, index, end),
                    sent,
                    &mut sequence
                ),
                TranscriptEvent::Finalize(_)
            ));
        }
        let repeated = response(Event::Final(alternative("old", 0, 100)), 1, 100);
        let evicted = response(
            Event::Refinement(FinalRefinement {
                final_index: 1,
                normalized_text: Some(alternative("changed", 0, 0)),
            }),
            17,
            1700,
        );
        for event in [repeated, evicted] {
            assert!(results
                .receive(event, sent, &mut sequence)
                .unwrap()
                .is_empty());
        }
        assert_eq!(sequence, 17);
    }
}
