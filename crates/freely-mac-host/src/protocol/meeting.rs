use super::{AnswerGenerationId, AudioSourceRetry};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeetingLanguage {
    #[default]
    English,
    Russian,
}

impl MeetingLanguage {
    pub fn answer_preference(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::Russian => "Russian",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptExportFormat {
    Text,
    Markdown,
}

impl TranscriptExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Text => "txt",
            Self::Markdown => "md",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscriptExport {
    pub session_id: String,
    #[serde(default)]
    pub document: ExportDocument,
    pub format: TranscriptExportFormat,
    pub language: MeetingLanguage,
    pub destination: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportDocument {
    #[default]
    Transcript,
    /// One file with the written summary above everything that was heard.
    TranscriptWithSummary {
        answer_id: String,
    },
    Summary {
        answer_id: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptExportError {
    Unavailable,
    Destination,
    ManagedDestination,
    WriteFailed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeetingMicrophone {
    Off,
    SystemDefault,
    Device { uid: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeetingSystemAudio {
    Off,
    Application { bundle_id: String },
    AllSystemAudio,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeetingPreparation {
    pub onboarding_completed: bool,
    pub interface_language: MeetingLanguage,
    /// A local draft on `StartPrepared`. The exact persisted fallback approved
    /// for the provider on `StartWithCloudSpeech`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speech_language: Option<String>,
    pub microphone: MeetingMicrophone,
    pub system_audio: MeetingSystemAudio,
}

/// Session-only inputs travel over helper pipes and never through the settings store.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeetingStartContext {
    pub notes: String,
    pub pinned_facts: String,
}

impl MeetingStartContext {
    pub const MAX_FIELD_BYTES: usize = 900;

    pub fn is_valid(&self) -> bool {
        [&self.notes, &self.pinned_facts]
            .into_iter()
            .all(|field| field.len() <= Self::MAX_FIELD_BYTES)
    }
}

impl std::fmt::Debug for MeetingStartContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MeetingStartContext")
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeetingStart {
    pub request_id: MeetingStartId,
    pub preparation: MeetingPreparation,
    pub transcription_only: bool,
    /// Exactly the metadata reviewed by the panel. No credentials or
    /// browser grants cross this pipe. Omitted for a transcript-only start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewed_answer: Option<Box<super::AnswerRouteSelection>>,
    #[serde(default)]
    pub context: MeetingStartContext,
}

impl std::fmt::Debug for MeetingStart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MeetingStart")
            .field("request_id", &self.request_id)
            .field("transcription_only", &self.transcription_only)
            .finish_non_exhaustive()
    }
}

pub type MeetingStartId = [u8; 16];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeetingQuickAction {
    Hint,
    Say,
    Clarify,
    Summary,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellAction {
    Show,
    Hide,
    Toggle,
    FocusQuestion,
    Start,
    End,
    ConfirmEnd,
    ToggleSession,
    EnableShortcuts,
    TogglePause,
    Ask { question: String },
    QuickAction { action: MeetingQuickAction },
    StopAnswer { generation: AnswerGenerationId },
    RetryAnswer { generation: AnswerGenerationId },
    ToggleMicrophone,
    ToggleSystemAudio,
    RetryAudioSource(AudioSourceRetry),
    ClearAnswer,
    TogglePin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LanguageSaveError {
    Busy,
    SaveFailed,
    ReloadRequired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhisperLanguage {
    Auto,
    English,
    Russian,
}

impl WhisperLanguage {
    pub fn preference(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::English => "en",
            Self::Russian => "ru",
        }
    }
}
