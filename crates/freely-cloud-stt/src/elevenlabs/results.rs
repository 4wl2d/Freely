use super::SAMPLE_RATE;
use freely_audio::StreamingSpeechSource;
use freely_core::{SegmentId, TranscriptEvent, TranscriptFinality, TranscriptSegment};
use freely_stt::CloudSpeechError;
use serde::Deserialize;
use std::{collections::VecDeque, ops::Range, time::Duration};
use tokio::time::Instant;

const TIMESTAMP_WAIT: Duration = Duration::from_millis(1_500);
const MAX_WAITING_COMMITS: usize = 8;
const MAX_TRANSCRIPT_BYTES: usize = 64 * 1024;
const CURSOR_TOLERANCE_SECONDS: f64 = 0.25;

#[derive(Deserialize)]
pub(super) struct SessionConfig {
    pub model_id: String,
    pub audio_format: String,
    pub sample_rate: u32,
    pub language_code: Option<String>,
    pub commit_strategy: Option<String>,
    pub include_timestamps: Option<bool>,
}

#[derive(Deserialize)]
pub(super) struct TimedWord {
    #[serde(rename = "type")]
    kind: String,
    start: Option<f64>,
    end: Option<f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", tag = "message_type")]
pub(super) enum Event {
    SessionStarted {
        session_id: String,
        config: SessionConfig,
    },
    PartialTranscript {
        text: String,
    },
    CommittedTranscript {
        text: String,
    },
    CommittedTranscriptWithTimestamps {
        text: String,
        words: Option<Vec<TimedWord>>,
    },
    AuthError,
    QuotaExceeded,
    CommitThrottled,
    RateLimited,
    QueueOverflow,
    TranscriberError,
    ResourceExhausted,
    InvalidRequest,
    UnacceptedTerms,
    UnacceptedTermsError,
    InputError,
    ChunkSizeExceeded,
    SessionTimeLimitExceeded,
    InsufficientAudioActivity,
    Error,
    #[serde(other)]
    Ignored,
}

impl Event {
    pub(super) fn parse(message: &str) -> Result<Self, CloudSpeechError> {
        let event = serde_json::from_str(message).map_err(|_| CloudSpeechError::Protocol)?;
        Err(match event {
            Self::AuthError => CloudSpeechError::Authentication,
            Self::QuotaExceeded
            | Self::CommitThrottled
            | Self::RateLimited
            | Self::QueueOverflow => CloudSpeechError::RateLimited,
            Self::TranscriberError | Self::ResourceExhausted => CloudSpeechError::Unavailable,
            Self::InvalidRequest => CloudSpeechError::Configuration,
            Self::UnacceptedTerms | Self::UnacceptedTermsError | Self::Error => {
                CloudSpeechError::Rejected
            }
            Self::InputError | Self::ChunkSizeExceeded => CloudSpeechError::InvalidAudio,
            Self::InsufficientAudioActivity => CloudSpeechError::Disconnected,
            other => return Ok(other),
        })
    }
}

struct Commit {
    segment: TranscriptSegment,
    deadline: Instant,
    // Some(None) means the timing companion arrived but supplied no aligned words.
    timing: Option<Option<Range<f64>>>,
}

pub(super) struct Results {
    source: StreamingSpeechSource,
    origin: f64,
    approximate_start: f64,
    partial: Option<TranscriptSegment>,
    commits: VecDeque<Commit>,
    last_native: Option<Range<f64>>,
    timing_enabled: bool,
}

impl Results {
    pub(super) fn new(source: StreamingSpeechSource, origin: f64) -> Self {
        Self {
            source,
            origin,
            approximate_start: 0.0,
            partial: None,
            commits: VecDeque::new(),
            last_native: None,
            timing_enabled: true,
        }
    }

    pub(super) fn receive(
        &mut self,
        event: Event,
        samples_sent: u64,
        next_sequence: &mut u64,
    ) -> Result<Vec<TranscriptEvent>, CloudSpeechError> {
        let sent = samples_sent as f64 / f64::from(SAMPLE_RATE);
        match event {
            Event::PartialTranscript { text } => {
                validate_text(&text)?;
                // An empty or repeated partial may be a server keepalive.
                if text.trim().is_empty()
                    || self.partial.as_ref().is_some_and(|old| old.text == text)
                {
                    return Ok(Vec::new());
                }
                let segment =
                    self.segment(text, sent, next_sequence, TranscriptFinality::Partial)?;
                self.partial = Some(segment.clone());
                Ok(vec![TranscriptEvent::Upsert(segment)])
            }
            Event::CommittedTranscript { text } => {
                validate_text(&text)?;
                if text.trim().is_empty() {
                    return Ok(self.retract().into_iter().collect());
                }
                if self.commits.len() == MAX_WAITING_COMMITS {
                    return Err(CloudSpeechError::Protocol);
                }
                let segment = self.segment(text, sent, next_sequence, TranscriptFinality::Final)?;
                self.approximate_start = sent;
                if !self.timing_enabled {
                    return Ok(vec![TranscriptEvent::Finalize(segment)]);
                }
                self.commits.push_back(Commit {
                    segment,
                    deadline: Instant::now() + TIMESTAMP_WAIT,
                    timing: None,
                });
                Ok(Vec::new())
            }
            Event::CommittedTranscriptWithTimestamps { text, words } => {
                validate_text(&text)?;
                if !self.timing_enabled || text.trim().is_empty() {
                    return Ok(Vec::new());
                }
                let timing = word_range(words.unwrap_or_default(), sent)?;
                if timing.as_ref().is_some_and(|range| {
                    self.last_native
                        .as_ref()
                        .is_some_and(|previous| range.end <= previous.end)
                        || self.commits.iter().any(|commit| {
                            commit.timing.as_ref().and_then(Option::as_ref) == Some(range)
                        })
                }) {
                    return Ok(Vec::new());
                }
                if let Some(commit) = self
                    .commits
                    .iter_mut()
                    .find(|commit| commit.timing.is_none() && commit.segment.text == text)
                {
                    commit.timing = Some(timing);
                }
                Ok(self.release_ready())
            }
            Event::Ignored => Ok(Vec::new()),
            _ => Err(CloudSpeechError::Protocol),
        }
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.commits.front().map(|commit| commit.deadline)
    }

    pub(super) fn expire_timestamps(&mut self) -> Vec<TranscriptEvent> {
        // Companions have no segment ID. Once one is missing, a delayed companion
        // could be indistinguishable from a later utterance with the same text.
        self.timing_enabled = false;
        self.release_ready()
    }

    pub(super) fn finish(&mut self, expired_at: Option<u64>) -> Vec<TranscriptEvent> {
        let mut events = self.expire_timestamps();
        events.extend(self.retract());
        if let Some(sent_samples) = expired_at {
            // A late timestamp can place the final well before the PCM cursor
            // at receipt. Use the released turn's endpoint, capped by sent audio.
            let sent = sent_samples as f64 / f64::from(SAMPLE_RATE);
            if self.approximate_start < sent {
                events.push(crate::decoding_gap(
                    self.source,
                    self.origin + self.approximate_start,
                    self.origin + sent,
                ));
            }
        }
        events
    }

    fn release_ready(&mut self) -> Vec<TranscriptEvent> {
        let mut events = Vec::new();
        while self
            .commits
            .front()
            .is_some_and(|commit| !self.timing_enabled || commit.timing.is_some())
        {
            let mut commit = self.commits.pop_front().expect("ready commit");
            if let Some(range) = commit.timing.flatten().filter(|range| {
                self.last_native
                    .as_ref()
                    .is_none_or(|previous| range.end > previous.end)
            }) {
                commit.segment.start_time = self.origin + range.start;
                commit.segment.end_time = self.origin + range.end;
                if self.commits.is_empty() {
                    self.approximate_start = range.end;
                }
                self.last_native = Some(range);
            }
            events.push(TranscriptEvent::Finalize(commit.segment));
        }
        events
    }

    fn segment(
        &mut self,
        text: String,
        end: f64,
        next_sequence: &mut u64,
        finality: TranscriptFinality,
    ) -> Result<TranscriptSegment, CloudSpeechError> {
        let end_time = self.origin + end;
        if end <= 0.0 || !end_time.is_finite() {
            return Err(CloudSpeechError::Protocol);
        }
        let (id, sequence, revision, start_time) = if let Some(previous) = self.partial.take() {
            (
                previous.id,
                previous.sequence,
                previous.revision + 1,
                previous.start_time,
            )
        } else {
            let sequence = *next_sequence;
            *next_sequence = sequence.checked_add(1).ok_or(CloudSpeechError::Protocol)?;
            let start = self
                .approximate_start
                .min((end - 1.0 / f64::from(SAMPLE_RATE)).max(0.0));
            (SegmentId::new(), sequence, 1, self.origin + start)
        };
        Ok(TranscriptSegment {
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
        })
    }

    fn retract(&mut self) -> Option<TranscriptEvent> {
        let segment = self.partial.take()?;
        Some(TranscriptEvent::Retract {
            id: segment.id,
            source: segment.source,
            stream_epoch: segment.stream_epoch,
            revision: segment.revision + 1,
            sequence: Some(segment.sequence),
        })
    }
}

fn validate_text(text: &str) -> Result<(), CloudSpeechError> {
    if text.len() > MAX_TRANSCRIPT_BYTES {
        Err(CloudSpeechError::Protocol)
    } else {
        Ok(())
    }
}

fn word_range(words: Vec<TimedWord>, sent: f64) -> Result<Option<Range<f64>>, CloudSpeechError> {
    let mut range: Option<Range<f64>> = None;
    for word in words.into_iter().filter(|word| word.kind == "word") {
        let (Some(start), Some(end)) = (word.start, word.end) else {
            continue;
        };
        if !start.is_finite()
            || !end.is_finite()
            || start < 0.0
            || end < start
            || end > sent + CURSOR_TOLERANCE_SECONDS
        {
            return Err(CloudSpeechError::Protocol);
        }
        let end = end.min(sent);
        if end <= start {
            continue;
        }
        if let Some(range) = &mut range {
            range.start = range.start.min(start);
            range.end = range.end.max(end);
        } else {
            range = Some(start..end);
        }
    }
    Ok(range)
}
