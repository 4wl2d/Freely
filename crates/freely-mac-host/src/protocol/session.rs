use super::{
    AnswerEdit, AnswerGenerationId, AudioSourceRetry, CloudSpeechStart, DiagnosticsExport,
    DiagnosticsReply, MeetingAudioSource, MeetingQuickAction, MeetingStartContext,
    PresentationReply, PresentationRequest, ScreenContextReply, ScreenContextRequest,
    SessionSnapshot, ShellAction, ToggleShortcutState, TranscriptExport, TranscriptExportError,
};
use serde::{Deserialize, Serialize};

/// The first command admits the committed meeting and any scoped grants.
/// A cancelled start may receive End before this message.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionInitialization {
    pub revision: u64,
    pub display_share_active: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub capture_privacy: bool,
    pub transcription_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_revision: Option<[u8; 32]>,
    pub cloud_speech: Option<CloudSpeechStart>,
    #[serde(default)]
    pub context: MeetingStartContext,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<crate::plan_owner::Scope>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionCommand {
    Initialize(Box<SessionInitialization>),
    ToggleShortcutStatus(ToggleShortcutState),
    SetCapturePrivacy(bool),
    SetDisplayShare {
        revision: u64,
        active: bool,
    },
    ScreenContext {
        panel_revision: u64,
        request: ScreenContextRequest,
    },
    RevokeScreenContext {
        panel_revision: u64,
        retire_panel: bool,
    },
    Presentation {
        panel_revision: u64,
        request: PresentationRequest,
    },
    End,
    RevokeCloudSpeech,
    SaveTranscriptAndEnd(TranscriptExport),
    SaveDiagnostics {
        panel_revision: u64,
        export: DiagnosticsExport,
    },
    Ask {
        question: String,
    },
    QuickAction {
        action: MeetingQuickAction,
    },
    StopAnswer {
        generation: AnswerGenerationId,
    },
    RetryAnswer {
        generation: AnswerGenerationId,
    },
    EditAnswer {
        generation: AnswerGenerationId,
        edit: AnswerEdit,
    },
    TogglePause {
        power_revision: u64,
    },
    TogglePauseIf {
        was_paused: bool,
        power_revision: u64,
    },
    ToggleSourceIf {
        source: MeetingAudioSource,
        was_paused: bool,
        power_revision: u64,
    },
    ToggleMicrophone {
        power_revision: u64,
    },
    ToggleSystemAudio {
        power_revision: u64,
    },
    RetryAudioSource(AudioSourceRetry),
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionEvent {
    Snapshot(Box<SessionSnapshot>),
    HiddenIdleCaptureEnded,
    GrokRetirementPending,
    GrokRetirementConfirmed,
    Action(ShellAction),
    DisplayShareApplied {
        revision: u64,
        active: bool,
    },
    TranscriptExportResult(Result<(), TranscriptExportError>),
    DiagnosticsSaved {
        panel_revision: u64,
        reply: DiagnosticsReply,
    },
    ScreenContext {
        panel_revision: u64,
        reply: ScreenContextReply,
    },
    Presentation {
        panel_revision: u64,
        reply: PresentationReply,
    },
}

pub const GROK_RETIREMENT_UNCONFIRMED: &str = "Could not confirm that Grok Build stopped.";
