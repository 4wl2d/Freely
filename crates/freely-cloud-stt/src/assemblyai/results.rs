use super::SESSION_RATE_LIMIT_REASON;
use freely_audio::StreamingSpeechSource;
use freely_core::{SegmentId, TranscriptEvent, TranscriptFinality, TranscriptSegment};
use freely_stt::CloudSpeechError;
use serde::{Deserialize, Deserializer};

const MAX_TRANSCRIPT_BYTES: usize = 64 * 1024;
const CLOCK_TOLERANCE_SECONDS: f64 = 0.050;

#[derive(Deserialize)]
#[serde(tag = "type")]
pub(super) enum ServerMessage {
    Begin {
        id: String,
        expires_at: u64,
        configuration: Configuration,
    },
    Turn(Turn),
    Termination {
        audio_duration_seconds: f64,
        session_duration_seconds: f64,
    },
    Error {
        error_code: Option<u16>,
        #[serde(default, rename = "error", deserialize_with = "rate_limit_reason")]
        rate_limit_reason: bool,
    },
    #[serde(other)]
    Other,
}

fn rate_limit_reason<'de, D: Deserializer<'de>>(input: D) -> Result<bool, D::Error> {
    // Retain only the protocol match, discarding the provider detail.
    Ok(serde_json::Value::deserialize(input)?.as_str() == Some(SESSION_RATE_LIMIT_REASON))
}

#[derive(Deserialize)]
pub(super) struct Configuration {
    pub(super) model: String,
    pub(super) api_version: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct Turn {
    turn_order: u64,
    end_of_turn: bool,
    turn_is_formatted: bool,
    transcript: String,
    #[serde(default)]
    words: Vec<Word>,
}

#[derive(Deserialize)]
struct Word {
    start: u64,
    end: u64,
    confidence: Option<f64>,
    word_is_final: Option<bool>,
}

pub(super) struct Results {
    source: StreamingSpeechSource,
    origin: f64,
    completed_order: Option<u64>,
    pending: Option<(u64, TranscriptSegment)>,
}

impl Results {
    pub(super) fn new(source: StreamingSpeechSource, origin: f64) -> Self {
        Self {
            source,
            origin,
            completed_order: None,
            pending: None,
        }
    }

    pub(super) fn receive(
        &mut self,
        turn: Turn,
        sent_seconds: f64,
        next_sequence: &mut u64,
    ) -> Result<Vec<TranscriptEvent>, CloudSpeechError> {
        let order = turn.turn_order;
        let complete = turn.end_of_turn && turn.turn_is_formatted;
        if self.completed_order.is_some_and(|done| order <= done)
            || self
                .pending
                .as_ref()
                .is_some_and(|(active, _)| order < *active)
        {
            return Ok(Vec::new());
        }
        if turn.transcript.len() > MAX_TRANSCRIPT_BYTES {
            return Err(CloudSpeechError::Protocol);
        }
        let empty = turn.transcript.trim().is_empty();
        if empty && !complete {
            return Ok(Vec::new());
        }
        let bounds = if empty {
            None
        } else {
            Some(word_bounds(&turn.words, sent_seconds, turn.end_of_turn)?)
        };

        let mut events = Vec::new();
        if self
            .pending
            .as_ref()
            .is_some_and(|(active, _)| *active != order || empty)
        {
            events.extend(self.retract());
        }
        if complete {
            self.completed_order = Some(order);
        }
        let Some((start, end, confidence)) = bounds else {
            return Ok(events);
        };
        let start_time = (self.origin + start).max(0.0);
        let end_time = (self.origin + end).max(0.0);
        if start_time >= end_time {
            // The capture can contain a short pre-roll from before the meeting starts.
            if complete {
                events.extend(self.retract());
            }
            return Ok(events);
        }
        let (id, sequence, revision) = match &self.pending {
            Some((_, previous)) => {
                if !complete
                    && previous.text == turn.transcript
                    && previous.start_time == start_time
                    && previous.end_time == end_time
                    && previous.confidence == confidence
                {
                    return Ok(events);
                }
                (previous.id, previous.sequence, previous.revision + 1)
            }
            None => {
                let sequence = *next_sequence;
                *next_sequence = sequence.checked_add(1).ok_or(CloudSpeechError::Protocol)?;
                (SegmentId::new(), sequence, 1)
            }
        };
        let segment = TranscriptSegment {
            id,
            source: self.source.source,
            stream_epoch: self.source.stream_epoch,
            sequence,
            start_time,
            end_time,
            text: turn.transcript,
            confidence,
            finality: if complete {
                TranscriptFinality::Final
            } else {
                TranscriptFinality::Partial
            },
            revision,
        };
        // The vendor's smaller `utterance` events can occur mid-turn. Preserve the
        // cumulative transcript and commit only the final formatted message.
        if complete {
            self.pending = None;
            events.push(TranscriptEvent::Finalize(segment));
        } else {
            self.pending = Some((order, segment.clone()));
            events.push(TranscriptEvent::Upsert(segment));
        }
        Ok(events)
    }

    pub(super) fn retract(&mut self) -> Option<TranscriptEvent> {
        let (_, segment) = self.pending.take()?;
        Some(TranscriptEvent::Retract {
            id: segment.id,
            source: segment.source,
            stream_epoch: segment.stream_epoch,
            revision: segment.revision + 1,
            sequence: Some(segment.sequence),
        })
    }
}

fn word_bounds(
    words: &[Word],
    sent_seconds: f64,
    end_of_turn: bool,
) -> Result<(f64, f64, Option<f64>), CloudSpeechError> {
    // Partial transcripts can omit a trailing, still tentative word present
    // in the word array. Prefer timings of the text already in the transcript.
    let confirmed_only = !end_of_turn && words.iter().any(|word| word.word_is_final == Some(true));
    let mut timed = words
        .iter()
        .filter(|word| !confirmed_only || word.word_is_final != Some(false))
        .peekable();
    let start_millis = timed
        .peek()
        .map(|word| word.start)
        .ok_or(CloudSpeechError::Protocol)?;
    let mut end_millis = start_millis;
    let mut previous_start = start_millis;
    let mut confidence = 0.0;
    let mut count = 0;
    for word in timed {
        if word.start < previous_start || word.end < word.start {
            return Err(CloudSpeechError::Protocol);
        }
        previous_start = word.start;
        end_millis = end_millis.max(word.end);
        if let Some(value) = word.confidence {
            if !(0.0..=1.0).contains(&value) {
                return Err(CloudSpeechError::Protocol);
            }
            confidence += value;
            count += 1;
        }
    }
    let start = start_millis as f64 / 1_000.0;
    let end = end_millis as f64 / 1_000.0;
    if !sent_seconds.is_finite()
        || end <= start
        || start >= sent_seconds
        || end > sent_seconds + CLOCK_TOLERANCE_SECONDS
    {
        return Err(CloudSpeechError::Protocol);
    }
    let confidence = (count > 0).then(|| confidence / f64::from(count));
    // A quantized last word may extend a few milliseconds beyond the delivered
    // bytes. Keep the visible interval on the actual captured-audio timeline.
    Ok((start, end.min(sent_seconds), confidence))
}
