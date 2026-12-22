//! Reduced meeting state used for rendering, action validation and export.

use super::{ExportDocument, PresentationStatus, ScreenContextRoute};
use serde::{Deserialize, Serialize};

/// Coarse session-helper status for one source. No waveform data enters the panel IPC.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioSourceActivity {
    #[default]
    Off,
    Starting,
    Paused,
    Unavailable,
    Waiting,
    NoAudio,
    Quiet,
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeetingAudioSource {
    Microphone,
    SystemAudio,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioSourceRetry {
    pub session_id: String,
    pub source: MeetingAudioSource,
}

/// Wire phases distinguish an idle host from a helper that has stopped.
/// A missing initial label is the historical empty string. A newer helper
/// may send an unfamiliar label, which must grant no active-session actions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String")]
pub enum SessionStatus {
    #[default]
    #[serde(rename = "")]
    Unspecified,
    Idle,
    Preparing,
    Running,
    Paused,
    Recovering,
    Stopping,
    Stopped,
    Failed,
    #[serde(untagged)]
    Unknown(String),
}

// Decode from a string only. A tagged JSON object is not a valid status.
impl From<String> for SessionStatus {
    fn from(status: String) -> Self {
        match status.as_str() {
            "" => Self::Unspecified,
            "Idle" => Self::Idle,
            "Preparing" => Self::Preparing,
            "Running" => Self::Running,
            "Paused" => Self::Paused,
            "Recovering" => Self::Recovering,
            "Stopping" => Self::Stopping,
            "Stopped" => Self::Stopped,
            "Failed" => Self::Failed,
            _ => Self::Unknown(status),
        }
    }
}

impl SessionStatus {
    /// Paused meetings retain an identity and offer recovery controls.
    pub fn is_active(&self) -> bool {
        self.accepts_questions() || matches!(self, Self::Paused)
    }

    pub fn accepts_questions(&self) -> bool {
        matches!(self, Self::Running | Self::Recovering)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionSnapshot {
    pub status: SessionStatus,
    /// The selected answer route needs attention after the session ends.
    /// No provider response, key or account identifier crosses this boundary.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub answer_access_denied: bool,
    /// Opaque route fingerprint for an authentication failure during startup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejected_speech_route: Option<[u8; 32]>,
    #[serde(default)]
    pub transcription_only: bool,
    #[serde(default)]
    pub capture_ready: bool,
    #[serde(default)]
    pub system_paused: bool,
    #[serde(default)]
    pub power_revision: u64,
    #[serde(default)]
    pub microphone_activity: AudioSourceActivity,
    #[serde(default)]
    pub system_audio_activity: AudioSourceActivity,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio_source_retries: Vec<AudioSourceRetry>,
    pub error: Option<String>,
    /// Changes for every answer request refused without an answer, also
    /// when the refusal repeats the words already in `error`. Zero for
    /// helpers that do not count refusals.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub refusal_revision: u64,
    pub answer: String,
    #[serde(default, skip_serializing_if = "AnswerControls::is_empty")]
    pub answer_controls: AnswerControls,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_scene: Option<AnswerSceneIdentity>,
    pub transcript: Vec<TranscriptLine>,
    pub transcript_segments: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_export_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostics_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_export: Option<SummaryExport>,
    pub audio_seconds: f64,
    #[serde(default)]
    pub elapsed_seconds: u64,
    pub generation_status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen_context: Option<ScreenContextRoute>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation: Option<PresentationStatus>,
    #[serde(default)]
    pub cloud_speech_active: bool,
    #[serde(default)]
    pub cloud_speech_revoked: bool,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

pub type AnswerGenerationId = [u8; 16];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnswerControls {
    pub stop: Option<AnswerGenerationId>,
    pub retry: Option<AnswerRetry>,
    #[serde(default)]
    pub displayed: Option<AnswerGenerationId>,
    #[serde(default)]
    pub frozen: bool,
    #[serde(default)]
    pub new_answer_available: bool,
    #[serde(default)]
    pub can_detail: bool,
    /// Nobody asked for the newest answer: it started by itself.
    #[serde(default)]
    pub automatic: bool,
}

impl AnswerControls {
    fn is_empty(&self) -> bool {
        self.stop.is_none() && self.retry.is_none() && self.displayed.is_none()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnswerEdit {
    Freeze,
    Unfreeze,
    Clear,
    Detailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnswerRetry {
    Text(AnswerGenerationId),
    Screen(AnswerGenerationId),
}

impl SessionSnapshot {
    /// Whether the meeting stopped sending audio for good. It stays paused,
    /// because nothing listens any more, and its words can still be asked
    /// about.
    fn only_answers(&self) -> bool {
        self.status == SessionStatus::Paused && self.cloud_speech_revoked && !self.system_paused
    }

    pub fn accepts_questions(&self) -> bool {
        self.status.accepts_questions() || self.only_answers()
    }

    /// Paused until somebody resumes it.
    pub fn is_paused(&self) -> bool {
        self.status == SessionStatus::Paused && !self.only_answers()
    }

    pub fn source_action(&self, source: MeetingAudioSource) -> Option<MeetingAudioAction> {
        if self.system_paused || self.cloud_speech_revoked || self.active_session_id().is_none() {
            return None;
        }
        let activity = match source {
            MeetingAudioSource::Microphone => self.microphone_activity,
            MeetingAudioSource::SystemAudio => self.system_audio_activity,
        };
        match activity {
            AudioSourceActivity::Off
            | AudioSourceActivity::Starting
            | AudioSourceActivity::Unavailable => None,
            AudioSourceActivity::Paused => Some(MeetingAudioAction::ResumeSource(source)),
            _ if self.status == SessionStatus::Paused => None,
            _ => Some(MeetingAudioAction::PauseSource(source)),
        }
    }

    pub fn active_session_id(&self) -> Option<&str> {
        self.diagnostics_session_id
            .as_deref()
            .filter(|_| self.status.is_active())
    }

    pub fn export_session_id(&self, document: &ExportDocument) -> Option<&str> {
        let transcript = self.transcript_export_id.as_deref();
        let summary = |answer_id: &String| {
            self.summary_export
                .as_ref()
                .filter(|summary| &summary.answer_id == answer_id)
                .map(|summary| summary.session_id.as_str())
        };
        match document {
            ExportDocument::Transcript => transcript,
            ExportDocument::TranscriptWithSummary { answer_id } => {
                transcript.filter(|id| summary(answer_id) == Some(*id))
            }
            ExportDocument::Summary { answer_id } => summary(answer_id),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeetingAudioAction {
    Pause,
    Resume,
    PauseSource(MeetingAudioSource),
    ResumeSource(MeetingAudioSource),
    RevokeCloudSpeech,
}

impl MeetingAudioAction {
    pub fn session_id(self, snapshot: &SessionSnapshot) -> Option<&str> {
        let allowed = match self {
            Self::Pause => {
                snapshot.status == SessionStatus::Preparing || snapshot.status.accepts_questions()
            }
            Self::Resume => {
                snapshot.status == SessionStatus::Paused && !snapshot.cloud_speech_revoked
            }
            Self::PauseSource(source) | Self::ResumeSource(source) => {
                snapshot.source_action(source) == Some(self)
            }
            Self::RevokeCloudSpeech => {
                snapshot.cloud_speech_active
                    && (snapshot.status == SessionStatus::Preparing || snapshot.status.is_active())
            }
        };
        snapshot
            .diagnostics_session_id
            .as_deref()
            .filter(|_| allowed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummaryExport {
    pub session_id: String,
    pub answer_id: String,
    pub period_label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptLine {
    pub source: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing: Option<TranscriptTiming>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene: Option<TranscriptSceneIdentity>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptTiming {
    pub source: MeetingAudioSource,
    pub start_seconds: u64,
    pub detail: TranscriptDetail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptDetail {
    Interim,
    Final,
    Gap { end_seconds: u64, lost_tenths: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnswerSceneIdentity {
    pub generation_id: String,
    pub completed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptSceneIdentity {
    pub segment_id: String,
    pub revision: u64,
    pub final_text: bool,
}
