mod chatgpt_settings;
mod custom_answer_settings;
mod diagnostics;
mod grok_build_settings;
mod hint_shortcut;
mod meeting_context_settings;
mod presentation;
mod screen_context;

pub use chatgpt_settings::*;
pub use custom_answer_settings::*;
pub use diagnostics::*;
use freely_storage::{
    ApiAnswerSettings, AudioPreferences, ChatGptPlanAnswerSettings, CloudSpeechSettings,
    CustomAnswerSettings, DesktopLocalSpeechModel, GrokBuildAnswerSettings, LocalAnswerSettings,
    PanelGeometry, ShortcutChord, ShortcutKey, ShortcutModifiers, DEFAULT_TEXT_SIZE_PERCENT,
};
pub use grok_build_settings::*;
pub use hint_shortcut::*;
pub use meeting_context_settings::*;
pub use presentation::*;
pub use screen_context::*;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::io::{self, BufRead, Write};

const MAX_MESSAGE_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Route {
    #[default]
    Answer,
    Transcript,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PanelSnapshot {
    pub route: Route,
    #[serde(default)]
    pub transcription_only: bool,
    pub draft: String,
    pub selection: [usize; 2],
    pub scroll: f32,
    #[serde(default)]
    pub draft_scroll: f64,
    #[serde(default)]
    pub compact: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expanded_size: Option<[f64; 2]>,
}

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

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionSnapshot {
    pub status: String,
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
            _ if self.status == "Paused" => None,
            _ => Some(MeetingAudioAction::PauseSource(source)),
        }
    }

    pub fn active_session_id(&self) -> Option<&str> {
        self.diagnostics_session_id
            .as_deref()
            .filter(|_| matches!(self.status.as_str(), "Running" | "Paused" | "Recovering"))
    }

    pub fn export_session_id(&self, document: &ExportDocument) -> Option<&str> {
        match document {
            ExportDocument::Transcript => self.transcript_export_id.as_deref(),
            ExportDocument::Summary { answer_id } => self
                .summary_export
                .as_ref()
                .filter(|summary| &summary.answer_id == answer_id)
                .map(|summary| summary.session_id.as_str()),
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
            Self::Pause => matches!(
                snapshot.status.as_str(),
                "Preparing" | "Running" | "Recovering"
            ),
            Self::Resume => snapshot.status == "Paused" && !snapshot.cloud_speech_revoked,
            Self::PauseSource(source) | Self::ResumeSource(source) => {
                snapshot.source_action(source) == Some(self)
            }
            Self::RevokeCloudSpeech => {
                snapshot.cloud_speech_active
                    && matches!(
                        snapshot.status.as_str(),
                        "Preparing" | "Running" | "Paused" | "Recovering"
                    )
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeetingStart {
    pub request_id: MeetingStartId,
    pub preparation: MeetingPreparation,
    pub transcription_only: bool,
    #[serde(default)]
    pub context: MeetingStartContext,
}

pub type MeetingStartId = [u8; 16];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalAnswerSettingsUpdate {
    pub saved: Option<LocalAnswerSettings>,
    pub durability_warning: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired_api_answer: Option<ApiAnswerSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired_custom_answer: Option<CustomAnswerSettings>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiAnswerSettingsUpdate {
    pub saved: Option<ApiAnswerSettings>,
    pub durability_warning: bool,
    /// A formerly selected credential whose metadata was durably replaced.
    pub retired_api_answer: Option<ApiAnswerSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired_custom_answer: Option<CustomAnswerSettings>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudSpeechSettingsUpdate {
    pub saved: Option<CloudSpeechSettings>,
    pub durability_warning: bool,
    pub retired: Option<CloudSpeechSettings>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CloudSpeechStart {
    pub connection: CloudSpeechSettings,
    pub audio: AudioPreferences,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiAnswerSettingsFailure {
    Rejected(String),
    PublicationUnknown(String),
    SelectionChanged,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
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

const DISPLAY_SHARE_MODIFIERS: ShortcutModifiers = ShortcutModifiers::CONTROL
    .union(ShortcutModifiers::OPTION)
    .union(ShortcutModifiers::COMMAND);

pub const DISPLAY_SHARE_UNLOCK_SHORTCUT: ShortcutChord =
    ShortcutChord::from_key(ShortcutKey::U, DISPLAY_SHARE_MODIFIERS);
pub const DISPLAY_SHARE_SHOW_SHORTCUT: ShortcutChord =
    ShortcutChord::from_key(ShortcutKey::O, DISPLAY_SHARE_MODIFIERS);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayShareRecovery {
    pub shortcuts_available: bool,
    pub checking: bool,
    pub unlock_tested: bool,
    pub show_tested: bool,
}

impl DisplayShareRecovery {
    pub fn verified(self) -> bool {
        self.shortcuts_available && self.checking && self.unlock_tested && self.show_tested
    }
}

/// A navigation request never approves a frame or publishes an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeetingShortcut {
    ToggleCompact,
    ScreenContext,
    Presentation,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PanelCommand {
    MeetingShortcut {
        revision: u64,
        session_id: String,
        shortcut: MeetingShortcut,
    },
    Show {
        revision: u64,
        snapshot: PanelSnapshot,
        session: SessionSnapshot,
        session_running: bool,
        focus_question: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hint_shortcut: Option<HintShortcutState>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        panel_opacity: Option<f64>,
        #[serde(default = "default_text_size_percent")]
        text_size_percent: u8,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        compact_placement: Option<PanelGeometry>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expanded_placement: Option<PanelGeometry>,
        #[serde(default)]
        position_locked: bool,
        probe_passive: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preparation: Option<MeetingPreparation>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answer_language: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        local_answer: Option<LocalAnswerSettings>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        api_answer: Option<ApiAnswerSettings>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        custom_answer: Option<CustomAnswerSettings>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cloud_speech: Option<CloudSpeechSettings>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chatgpt_answer: Option<ChatGptPlanAnswerSettings>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        grok_build_answer: Option<GrokBuildAnswerSettings>,
        #[serde(default)]
        local_speech: DesktopLocalSpeechModel,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        meeting_context: Option<MeetingContextSettings>,
    },
    RevealPrimary {
        revision: u64,
    },
    DisplaySharePreparationFailed {
        revision: u64,
    },
    DisplayShareRecovery {
        revision: u64,
        status: DisplayShareRecovery,
    },
    Hide {
        revision: u64,
    },
    FocusQuestion,
    ShowAnswer,
    ConfirmEnd,
    Session {
        running: bool,
        snapshot: SessionSnapshot,
    },
    MeetingStarted(MeetingStartId),
    LocalAnswerSettingsResult(Result<LocalAnswerSettingsUpdate, String>),
    ApiAnswerSettingsResult(Result<ApiAnswerSettingsUpdate, ApiAnswerSettingsFailure>),
    CustomAnswerSettingsResult(Result<CustomAnswerSettingsUpdate, ApiAnswerSettingsFailure>),
    CloudSpeechSettingsResult(Result<CloudSpeechSettingsUpdate, ApiAnswerSettingsFailure>),
    LocalSpeechModelResult(Result<DesktopLocalSpeechModel, ApiAnswerSettingsFailure>),
    HintShortcutStatus(HintShortcutState),
    HintShortcutResult(Result<(), HintShortcutError>),
    PanelOpacityResult(Result<f64, PanelOpacityError>),
    PositionLockResult(Result<bool, ()>),
    TextSizeResult(Result<u8, TextSizeError>),
    AnswerLanguageResult {
        request_id: u64,
        result: Result<MeetingLanguage, LanguageSaveError>,
    },
    WhisperLanguageResult {
        request_id: u64,
        result: Result<WhisperLanguage, LanguageSaveError>,
    },
    MeetingContextResult(Result<MeetingContextSettings, MeetingContextSaveFailure>),
    ChatGptSettings {
        request_id: u64,
        event: ChatGptSettingsEvent,
    },
    GrokBuildSettings {
        request_id: u64,
        event: GrokBuildSettingsEvent,
    },
    ScreenContext(ScreenContextReply),
    Presentation(PresentationReply),
    TranscriptExportFailed(TranscriptExportError),
    PreparationDiagnostics {
        request_id: u64,
        host_error: bool,
    },
    DiagnosticsResult(DiagnosticsReply),
    ProbePassive,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PanelEvent {
    Shown {
        revision: u64,
    },
    Hidden {
        revision: u64,
        snapshot: PanelSnapshot,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        completed_compact_drag: Option<PanelGeometry>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        completed_expanded_drag: Option<PanelGeometry>,
    },
    MovedCompactPanel(PanelGeometry),
    MovedExpandedPanel(PanelGeometry),
    SetPositionLock {
        revision: u64,
        locked: bool,
    },
    PrepareDisplayShare {
        revision: u64,
    },
    TestDisplayShareRecovery {
        revision: u64,
        enabled: bool,
    },
    EnableDisplayShareRecovery {
        revision: u64,
    },
    Action(ShellAction),
    StartPrepared(MeetingStart),
    StartWithCloudSpeech {
        start: MeetingStart,
        connection: CloudSpeechSettings,
    },
    SetCloudSpeechSettings(Option<CloudSpeechSettings>),
    SetLocalSpeechModel(DesktopLocalSpeechModel),
    SetHintShortcut {
        expected: Option<freely_storage::ShortcutChord>,
        selected: Option<freely_storage::ShortcutChord>,
    },
    SetPanelOpacity {
        expected: f64,
        selected: f64,
    },
    SetTextSize {
        expected: u8,
        selected: u8,
    },
    SetAnswerLanguage {
        revision: u64,
        request_id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        expected: String,
        selected: MeetingLanguage,
    },
    SetWhisperLanguage {
        revision: u64,
        request_id: u64,
        session_id: String,
        expected_model: String,
        expected_language: String,
        selected: WhisperLanguage,
    },
    SaveMeetingContext(MeetingContextSave),
    EditAnswer {
        revision: u64,
        generation: AnswerGenerationId,
        edit: AnswerEdit,
    },
    MeetingAudio {
        revision: u64,
        session_id: String,
        action: MeetingAudioAction,
        power_revision: u64,
    },
    SetLocalAnswerSettings(Option<LocalAnswerSettings>),
    SetApiAnswerSettings(Option<ApiAnswerSettings>),
    SetCustomAnswerSettings(CustomAnswerSettingsRequest),
    ReuseApiAnswerSettings(ApiAnswerSettings),
    ConfirmApiImageInput(ApiAnswerSettings),
    ChatGptSettings {
        request_id: u64,
        command: ChatGptSettingsCommand,
    },
    CloseChatGptSettings,
    GrokBuildSettings {
        request_id: u64,
        command: GrokBuildSettingsCommand,
    },
    CloseGrokBuildSettings,
    ScreenContext(ScreenContextRequest),
    Presentation(PresentationRequest),
    SaveTranscriptAndEnd(TranscriptExport),
    SaveDiagnostics(DiagnosticsExport),
    PassiveResult(PassiveFocusReport),
}

pub const PANEL_OPACITY_CHOICES: [f64; 3] = [0.85, 0.94, 1.0];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PanelOpacityError {
    InvalidSelection,
    Busy,
    SaveFailed,
    ReloadRequired,
}

fn default_text_size_percent() -> u8 {
    DEFAULT_TEXT_SIZE_PERCENT
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextSizeError {
    InvalidSelection,
    Busy,
    SaveFailed,
    ReloadRequired,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PassiveFocusReport {
    pub updates: usize,
    pub cadence_ms: u64,
    pub frontmost_before: Option<i32>,
    pub frontmost_after: Option<i32>,
    pub frontmost_unchanged: bool,
    pub app_became_active: bool,
    pub window_became_key: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionCommand {
    Initialize {
        revision: u64,
        display_share_active: bool,
        transcription_only: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        settings_revision: Option<[u8; 32]>,
        cloud_speech: Option<CloudSpeechStart>,
        #[serde(default)]
        context: MeetingStartContext,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plan: Option<crate::plan_owner::Scope>,
    },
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
    Snapshot(SessionSnapshot),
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

pub fn read_message<T: DeserializeOwned>(reader: &mut impl BufRead) -> io::Result<Option<T>> {
    let mut line = Vec::new();
    let mut bounded = io::Read::take(&mut *reader, (MAX_MESSAGE_BYTES + 1) as u64);
    let bytes = bounded.read_until(b'\n', &mut line)?;
    if bytes == 0 {
        return Ok(None);
    }
    if bytes > MAX_MESSAGE_BYTES || line.last() != Some(&b'\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid IPC frame",
        ));
    }
    serde_json::from_slice(&line)
        .map(Some)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid IPC message"))
}

pub fn write_message(writer: &mut impl Write, value: &impl Serialize) -> io::Result<()> {
    let mut frame = serde_json::to_vec(value)?;
    if frame.len() >= MAX_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "IPC frame too large",
        ));
    }
    frame.push(b'\n');
    writer.write_all(&frame)?;
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_storage::ApiAnswerProvider;

    #[test]
    fn source_actions_follow_capture_state_and_refuse_stale_approvals() {
        use MeetingAudioSource::{Microphone, SystemAudio};
        let mut session = SessionSnapshot {
            status: "Running".into(),
            diagnostics_session_id: Some("meeting".into()),
            microphone_activity: AudioSourceActivity::Waiting,
            system_audio_activity: AudioSourceActivity::Paused,
            ..Default::default()
        };
        let pause = session.source_action(Microphone).unwrap();
        let resume = session.source_action(SystemAudio).unwrap();
        assert_eq!(pause, MeetingAudioAction::PauseSource(Microphone));
        assert_eq!(resume, MeetingAudioAction::ResumeSource(SystemAudio));
        session.microphone_activity = AudioSourceActivity::High;
        assert_eq!(pause.session_id(&session), Some("meeting"));
        session.microphone_activity = AudioSourceActivity::Paused;
        session.status = "Paused".into();
        assert!(pause.session_id(&session).is_none());
        assert_eq!(resume.session_id(&session), Some("meeting"));
        session.system_paused = true;
        assert!(resume.session_id(&session).is_none());
        assert!(session.source_action(Microphone).is_none());
        session.system_paused = false;
        session.cloud_speech_revoked = true;
        assert!(MeetingAudioAction::Resume.session_id(&session).is_none());
        assert!(resume.session_id(&session).is_none());
        assert!(session.source_action(Microphone).is_none());
        session.cloud_speech_revoked = false;
        session.status = "Recovering".into();
        for activity in [
            AudioSourceActivity::Starting,
            AudioSourceActivity::Unavailable,
            AudioSourceActivity::Off,
        ] {
            session.system_audio_activity = activity;
            assert!(session.source_action(SystemAudio).is_none());
            assert!(resume.session_id(&session).is_none());
        }
        session.status = "Stopping".into();
        assert!(session.source_action(Microphone).is_none());
    }

    #[test]
    fn malformed_message_does_not_report_received_text() {
        let marker = "synthetic private transcript";
        let frame = serde_json::json!({ "shown": { "revision": marker } });
        let mut bytes = Vec::new();
        write_message(&mut bytes, &frame).unwrap();

        let error = read_message::<PanelEvent>(&mut bytes.as_slice()).unwrap_err();
        assert!(!error.to_string().contains(marker));
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(error.to_string(), "invalid IPC message");
    }

    #[test]
    fn export_defaults_to_transcript_and_fences_replaced_summaries() {
        let export: TranscriptExport = serde_json::from_value(serde_json::json!({
            "session_id": "fixture-session",
            "format": "text",
            "language": "english",
            "destination": "/tmp/meeting.txt"
        }))
        .unwrap();
        assert_eq!(export.document, ExportDocument::Transcript);

        let snapshot = SessionSnapshot {
            transcript_export_id: Some(export.session_id.clone()),
            summary_export: Some(SummaryExport {
                session_id: export.session_id,
                answer_id: "current-summary".into(),
                period_label: "00:00–01:15".into(),
            }),
            ..Default::default()
        };
        assert_eq!(
            snapshot.export_session_id(&ExportDocument::Transcript),
            Some("fixture-session")
        );
        assert_eq!(
            snapshot.export_session_id(&ExportDocument::Summary {
                answer_id: "current-summary".into()
            }),
            Some("fixture-session")
        );
        assert_eq!(
            snapshot.export_session_id(&ExportDocument::Summary {
                answer_id: "previous-summary".into()
            }),
            None
        );
    }

    #[test]
    fn preview_show_does_not_enter_desktop_preparation() {
        let mut wire = serde_json::to_vec(&serde_json::json!({
            "show": {
                "revision": 3,
                "snapshot": PanelSnapshot::default(),
                "session": SessionSnapshot::default(),
                "session_running": false,
                "focus_question": false,
                "probe_passive": false
            }
        }))
        .unwrap();
        wire.push(b'\n');
        assert!(matches!(
            read_message::<PanelCommand>(&mut wire.as_slice()).unwrap(),
            Some(PanelCommand::Show {
                preparation: None,
                api_answer: None,
                panel_opacity: None,
                text_size_percent: DEFAULT_TEXT_SIZE_PERCENT,
                ..
            })
        ));
    }

    #[test]
    fn preparation_preserves_the_explicit_source() {
        let selection = MeetingPreparation {
            onboarding_completed: false,
            interface_language: MeetingLanguage::Russian,
            speech_language: Some("en".into()),
            microphone: MeetingMicrophone::SystemDefault,
            system_audio: MeetingSystemAudio::Application {
                bundle_id: "org.example.Meeting".into(),
            },
        };
        let start = MeetingStart {
            request_id: [1; 16],
            preparation: selection,
            transcription_only: true,
            context: MeetingStartContext {
                notes: "Личные заметки\nдля встречи".into(),
                pinned_facts: "Meeting-local marker".into(),
            },
        };
        let event = PanelEvent::StartPrepared(start.clone());
        assert!(!format!("{event:?}").contains("Личные заметки"));
        assert!(!format!("{event:?}").contains("Meeting-local marker"));
        let mut wire = Vec::new();
        write_message(&mut wire, &event).unwrap();
        assert!(matches!(
            read_message::<PanelEvent>(&mut wire.as_slice()).unwrap(),
            Some(PanelEvent::StartPrepared(choices)) if choices == start
        ));

        wire.clear();
        write_message(
            &mut wire,
            &SessionCommand::Initialize {
                revision: 7,
                display_share_active: false,
                settings_revision: Some([8; 32]),
                transcription_only: start.transcription_only,
                cloud_speech: None,
                context: start.context.clone(),
                plan: None,
            },
        )
        .unwrap();
        assert!(matches!(
            read_message::<SessionCommand>(&mut wire.as_slice()).unwrap(),
            Some(SessionCommand::Initialize { context, settings_revision, transcription_only: true, plan: None, .. })
                if context == start.context && settings_revision == Some([8; 32])
        ));
    }

    #[test]
    fn session_initialization_round_trips_the_plan_scope() {
        let scope = crate::plan_owner::Scope {
            lease: [1; 16],
            revision: [2; 32],
            selected: freely_storage::ChatGptPlanAnswerSettings {
                account_id: "56fc9e8c-1cd1-4a18-b820-5e569df1dc92".parse().unwrap(),
                model_slug: "fixture-model".into(),
            },
        };
        let mut wire = Vec::new();
        write_message(
            &mut wire,
            &SessionCommand::Initialize {
                revision: 7,
                display_share_active: false,
                settings_revision: Some(scope.revision),
                transcription_only: false,
                cloud_speech: None,
                context: MeetingStartContext::default(),
                plan: Some(scope.clone()),
            },
        )
        .unwrap();
        assert!(matches!(
            read_message::<SessionCommand>(&mut wire.as_slice()).unwrap(),
            Some(SessionCommand::Initialize { plan: Some(plan), .. }) if plan == scope
        ));
    }

    #[test]
    fn meeting_context_limit_counts_utf8_bytes_per_field() {
        let mut context = MeetingStartContext {
            notes: "я".repeat(450),
            pinned_facts: "x".repeat(900),
        };
        assert!(context.is_valid());
        context.notes.push('я');
        assert!(!context.is_valid());
    }

    #[test]
    fn api_selection_ipc_round_trips_only_connection_metadata() {
        let selection = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture-model".into());
        let mut wire = Vec::new();
        write_message(
            &mut wire,
            &PanelEvent::SetApiAnswerSettings(Some(selection.clone())),
        )
        .unwrap();
        let document: serde_json::Value = serde_json::from_slice(&wire).unwrap();
        let selection_fields = document["set_api_answer_settings"].as_object().unwrap();
        assert_eq!(selection_fields.len(), 3);
        assert!(selection_fields.contains_key("provider"));
        assert!(selection_fields.contains_key("credentialId"));
        assert!(selection_fields.contains_key("model"));
        assert!(matches!(
            read_message::<PanelEvent>(&mut wire.as_slice()).unwrap(),
            Some(PanelEvent::SetApiAnswerSettings(Some(decoded))) if decoded == selection
        ));
    }
}
