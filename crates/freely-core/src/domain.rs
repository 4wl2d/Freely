//! Platform-independent audio, transcript, question, and error values.
//!
//! IDs denote an object. Epochs distinguish successive owners of callbacks.
//! A session epoch covers the whole meeting, a source epoch covers a single
//! recognizer stream, and a selection epoch covers a chosen screen source.
//! Transcript times are elapsed meeting seconds shared by both audio sources.

use serde::{Deserialize, Serialize};
use std::fmt;
use uuid::Uuid;

macro_rules! uuid_id {
    ($name:ident) => {
        #[derive(
            Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name(pub Uuid);

        impl $name {
            pub fn new() -> Self {
                Self(Uuid::new_v4())
            }
            pub fn from_uuid(uuid: Uuid) -> Self {
                Self(uuid)
            }
            pub fn raw_value(self) -> Uuid {
                self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }
    };
}

uuid_id!(SessionId);
uuid_id!(SegmentId);
uuid_id!(TurnId);
uuid_id!(QuestionId);
uuid_id!(GenerationId);
uuid_id!(VisualSnapshotId);

#[derive(
    Debug, Default, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct SessionEpoch(pub u64);

impl SessionEpoch {
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }
    pub const fn raw_value(self) -> u64 {
        self.0
    }
    pub const fn advanced(self) -> Self {
        Self(self.0.wrapping_add(1))
    }
}

#[derive(
    Debug, Default, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct SourceEpoch(pub u64);

impl SourceEpoch {
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }
    pub const fn raw_value(self) -> u64 {
        self.0
    }
}

#[derive(
    Debug, Default, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct SelectionEpoch(pub u64);

impl SelectionEpoch {
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }
    pub const fn raw_value(self) -> u64 {
        self.0
    }
    pub const fn advanced(self) -> Self {
        Self(self.0.wrapping_add(1))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AudioSource {
    LocalUser,
    SystemAudio,
}

impl AudioSource {
    pub const ALL: [Self; 2] = [Self::LocalUser, Self::SystemAudio];

    pub const fn raw_value(self) -> &'static str {
        match self {
            Self::LocalUser => "localUser",
            Self::SystemAudio => "systemAudio",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::LocalUser => "Local microphone",
            Self::SystemAudio => "Meeting audio",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioFormat {
    pub sample_rate: f64,
    pub channels: usize,
}

impl Default for AudioFormat {
    fn default() -> Self {
        Self {
            sample_rate: 16_000.0,
            channels: 1,
        }
    }
}

/// Float samples are owned values. Adapters must copy borrowed native sample memory before construction.
#[derive(Debug, Clone)]
pub struct AudioFrame {
    pub source: AudioSource,
    pub epoch: SessionEpoch,
    pub stream_epoch: SourceEpoch,
    pub sequence: u64,
    pub format: AudioFormat,
    pub timestamp: f64,
    pub samples: Vec<f32>,
}

impl AudioFrame {
    pub fn sample_count(&self) -> usize {
        self.samples.len()
    }

    pub fn duration(&self) -> f64 {
        if self.format.sample_rate <= 0.0 || self.format.channels == 0 {
            return 0.0;
        }
        (self.samples.len() as f64) / self.format.sample_rate / (self.format.channels as f64)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiscontinuityCause {
    Overflow,
    DeviceChanged,
    SourceUnavailable,
    Paused,
    DecodingFailure,
}

impl DiscontinuityCause {
    pub const fn raw_value(self) -> &'static str {
        match self {
            Self::Overflow => "overflow",
            Self::DeviceChanged => "deviceChanged",
            Self::SourceUnavailable => "sourceUnavailable",
            Self::Paused => "paused",
            Self::DecodingFailure => "decodingFailure",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioDiscontinuity {
    pub source: AudioSource,
    pub stream_epoch: SourceEpoch,
    pub start_time: f64,
    pub end_time: f64,
    pub cause: DiscontinuityCause,
    /// Measured dropped sample duration, which can be smaller than a coalesced interval's span.
    pub lost_duration: Option<f64>,
}

impl AudioDiscontinuity {
    pub(crate) fn overlaps(
        &self,
        source: AudioSource,
        epoch: SourceEpoch,
        start: f64,
        end: f64,
    ) -> bool {
        self.source == source
            && self.stream_epoch == epoch
            && self.start_time < end
            && self.end_time > start
    }

    pub fn dropped_duration(&self) -> f64 {
        self.lost_duration
            .unwrap_or(self.end_time - self.start_time)
            .max(0.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TranscriptFinality {
    Partial,
    Final,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptSegment {
    pub id: SegmentId,
    pub source: AudioSource,
    pub stream_epoch: SourceEpoch,
    pub sequence: u64,
    pub start_time: f64,
    pub end_time: f64,
    pub text: String,
    pub confidence: Option<f64>,
    pub finality: TranscriptFinality,
    pub revision: u64,
}

/// Segment-bearing variants share the same revision checks. Replacement
/// text keeps its ID, source, stream epoch and sequence. Higher revisions may
/// correct finalized speech, but a partial cannot replace a final.
#[derive(Debug, Clone)]
pub enum TranscriptEvent {
    Upsert(TranscriptSegment),
    Insert(TranscriptSegment),
    Update(TranscriptSegment),
    Finalize(TranscriptSegment),
    Revise(TranscriptSegment),
    Retract {
        id: SegmentId,
        source: AudioSource,
        stream_epoch: SourceEpoch,
        revision: u64,
        /// Required when the retraction arrives before its segment.
        sequence: Option<u64>,
    },
    Gap(AudioDiscontinuity),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConversationTurn {
    pub id: TurnId,
    pub source: AudioSource,
    pub segment_ids: Vec<SegmentId>,
    pub revision: u64,
    pub source_revision_fingerprint: u64,
    pub start_time: f64,
    pub end_time: f64,
    pub text: String,
    pub is_final: bool,
    pub is_stable: bool,
    pub possible_cross_source_duplicate: bool,
    pub has_audio_gap: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum QuestionTrigger {
    Interrogative,
    Imperative,
    FollowUp,
    Manual,
    Speculative,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionState {
    pub id: QuestionId,
    pub revision: u64,
    pub supporting_turn_ids: Vec<TurnId>,
    pub text: String,
    pub trigger_reason: QuestionTrigger,
    pub related_prior_question: Option<QuestionId>,
    pub antecedent: Option<String>,
    pub source: Option<AudioSource>,
}

impl QuestionState {
    pub(crate) const MAX_PROMPT_BYTES: usize = 1_500;

    pub(crate) fn retained_bytes(&self) -> usize {
        self.text.len() + self.antecedent.as_ref().map_or(0, String::len)
    }

    pub fn manual(text: impl Into<String>) -> Self {
        Self {
            id: QuestionId::new(),
            revision: 1,
            supporting_turn_ids: Vec::new(),
            text: text.into(),
            trigger_reason: QuestionTrigger::Manual,
            related_prior_question: None,
            antecedent: None,
            source: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AppErrorDomain {
    Session,
    Audio,
    Transcription,
    Context,
    Generation,
    Network,
    Visual,
    Model,
    Credentials,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AppErrorCategory {
    Unavailable,
    PermissionDenied,
    InvalidConfiguration,
    Capacity,
    Interrupted,
    InvalidData,
    StaleResult,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppError {
    pub domain: AppErrorDomain,
    pub category: AppErrorCategory,
    pub recoverable: bool,
    pub user_action: String,
    /// Only application-authored metadata belongs here, never observed content or credentials.
    pub diagnostic_code: String,
}

impl AppError {
    pub fn new(
        domain: AppErrorDomain,
        category: AppErrorCategory,
        user_action: impl Into<String>,
        diagnostic_code: impl Into<String>,
    ) -> Self {
        Self {
            domain,
            category,
            recoverable: true,
            user_action: user_action.into(),
            diagnostic_code: diagnostic_code.into(),
        }
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.user_action)
    }
}

impl std::error::Error for AppError {}
