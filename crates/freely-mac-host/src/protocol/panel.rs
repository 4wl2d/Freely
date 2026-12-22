//! Show opens or restores the owned panel. Hide orders it out without tearing
//! down GPUI. Only Shutdown releases the window and exits the helper.

use super::{
    AnswerEdit, AnswerGenerationId, ApiAnswerSettingsFailure, ApiAnswerSettingsUpdate,
    ChatGptSettingsCommand, ChatGptSettingsEvent, CloudSpeechSettingsUpdate,
    CustomAnswerSettingsRequest, CustomAnswerSettingsUpdate, DiagnosticsExport, DiagnosticsReply,
    GrokBuildSettingsCommand, GrokBuildSettingsEvent, HintShortcutError, HintShortcutState,
    LanguageSaveError, LocalAnswerSettingsUpdate, MeetingAudioAction, MeetingContextSave,
    MeetingContextSaveFailure, MeetingContextSettings, MeetingLanguage, MeetingPreparation,
    MeetingStart, MeetingStartId, PresentationReply, PresentationRequest, ScreenContextReply,
    ScreenContextRequest, SessionSnapshot, ShellAction, ToggleShortcutState, TranscriptExport,
    TranscriptExportError, WhisperLanguage,
};
use freely_storage::{
    ApiAnswerSettings, ChatGptPlanAnswerSettings, CloudSpeechSettings, CustomAnswerSettings,
    DesktopLocalSpeechModel, GrokBuildAnswerSettings, LocalAnswerSettings, PanelGeometry,
    ShortcutChord, ShortcutKey, ShortcutModifiers, DEFAULT_TEXT_SIZE_PERCENT,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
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

/// Boxed so small commands stay small in the queue, including during restore.
#[derive(Debug, Serialize, Deserialize)]
pub struct PanelLaunch {
    pub revision: u64,
    /// Runtime preference for a newly created panel, independent of Hide.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub capture_privacy: bool,
    /// An unreadable profile must never replace a retained choice with defaults.
    #[serde(default)]
    pub settings_loaded: bool,
    pub snapshot: PanelSnapshot,
    pub session: SessionSnapshot,
    pub session_running: bool,
    pub focus_question: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint_shortcut: Option<HintShortcutState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toggle_shortcut: Option<ToggleShortcutState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_opacity: Option<f64>,
    #[serde(default = "default_text_size_percent")]
    pub text_size_percent: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_placement: Option<PanelGeometry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expanded_placement: Option<PanelGeometry>,
    #[serde(default)]
    pub position_locked: bool,
    pub probe_passive: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preparation: Option<MeetingPreparation>,
    /// The saved meeting audio was All system audio, which `preparation`
    /// turns off because each meeting must choose it again. The panel says
    /// so and offers to turn it back on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub system_audio_reset: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_answer: Option<LocalAnswerSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_answer: Option<ApiAnswerSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_answer: Option<CustomAnswerSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_speech: Option<CloudSpeechSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chatgpt_answer: Option<ChatGptPlanAnswerSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grok_build_answer: Option<GrokBuildAnswerSettings>,
    #[serde(default)]
    pub local_speech: DesktopLocalSpeechModel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meeting_context: Option<MeetingContextSettings>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PanelCommand {
    MeetingShortcut {
        revision: u64,
        session_id: String,
        shortcut: MeetingShortcut,
    },
    Show(Box<PanelLaunch>),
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
    Shutdown {
        revision: u64,
    },
    FocusQuestion,
    ShowAnswer {
        /// The question the answer is for, when it was typed. The panel
        /// knows only its own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        asked: Option<String>,
    },
    ConfirmEnd,
    Session {
        running: bool,
        snapshot: Box<SessionSnapshot>,
    },
    MeetingStarted(MeetingStartId),
    LocalAnswerSettingsResult(Result<LocalAnswerSettingsUpdate, String>),
    ApiAnswerSettingsResult(Result<ApiAnswerSettingsUpdate, ApiAnswerSettingsFailure>),
    CustomAnswerSettingsResult(Result<CustomAnswerSettingsUpdate, ApiAnswerSettingsFailure>),
    CloudSpeechSettingsResult(Result<CloudSpeechSettingsUpdate, ApiAnswerSettingsFailure>),
    LocalSpeechModelResult(Result<DesktopLocalSpeechModel, ApiAnswerSettingsFailure>),
    HintShortcutStatus(HintShortcutState),
    ToggleShortcutStatus(ToggleShortcutState),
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
    Quit,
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
    SetCapturePrivacy(bool),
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
    // Older panels may send this unscoped edit. Reply without applying it.
    SetCloudSpeechSettings(Option<CloudSpeechSettings>),
    PublishCloudSpeech(Box<super::CloudSpeechSettingsRequest>),
    SetLocalSpeechModel(DesktopLocalSpeechModel),
    SetHintShortcut {
        expected: Option<ShortcutChord>,
        selected: Option<ShortcutChord>,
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
    PublishLocalAnswer {
        expected: Box<super::AnswerRouteSelection>,
        connection: Option<LocalAnswerSettings>,
    },
    PublishApiAnswer {
        expected: Box<super::AnswerRouteSelection>,
        selection: super::ApiAnswerSelection,
    },
    // Legacy unscoped edits are decoded only to acknowledge rejection, so
    // an older panel can safely retire a newly staged credential.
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

pub const PANEL_OPACITY_CHOICES: [f64; 3] = [freely_storage::DEFAULT_PANEL_OPACITY, 0.85, 1.0];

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
