use super::Message;
use crate::model::ModelControl;
use crate::preparation::SetupChoice;
use crate::settings_window::SettingsControl;
use crate::view::meeting_context::Action as ContextAction;
use crate::view::{presentation, screen_context, DiagnosticsOrigin, EndChoice};
use crate::welcome;
use freely_desktop::answer_actions::AnswerAction;
use freely_mac_host::protocol::{
    AnswerGenerationId, AnswerRetry, AudioSourceRetry, MeetingAudioAction, MeetingAudioSource,
    MeetingQuickAction, Route, ShellAction, TranscriptExportFormat,
};
use freely_storage::{MeetingContextPreset, ShortcutChord};
use gpui::{canvas, px, Bounds, IntoElement, Pixels, Styled, WindowId};
use objc2::rc::{Retained, Weak};
use objc2::{define_class, msg_send, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityButtonRole, NSAccessibilityGroupRole,
    NSAccessibilityLayoutChangedNotification, NSAccessibilityPostNotification,
    NSAccessibilityStaticTextRole, NSAccessibilityValueChangedNotification, NSButton, NSView,
    NSWindowOrderingMode,
};
use objc2_foundation::{ns_string, MainThreadMarker, NSPoint, NSRect, NSSize, NSString};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use tokio::sync::mpsc::UnboundedSender;
use uuid::Uuid;

#[derive(Clone, Copy)]
pub(crate) enum Target {
    Status,
    Hint,
    Say,
    Clarify,
    Summary,
    Answer,
    AnswerStatus,
    MeetingError,
    Transcript,
    AnswerTab,
    TranscriptTab,
    JumpToLatest,
    CopySelection,
    ActionSelection,
    ActionFilter,
    FocusQuestion,
    SubmitDraft,
    EnableShortcuts,
    StopAnswer,
    RetryAnswer,
    CopyAnswer,
    FreezeAnswer,
    UnfreezeAnswer,
    DetailedAnswer,
    ClearAnswer,
    WelcomeTitle,
    WelcomeCapture,
    WelcomeData,
    WelcomeLocal,
    WelcomeConnect,
    WelcomeChoices,
    WelcomeApiKey,
    WelcomeChatGpt,
    WelcomeGrokBuild,
    WelcomeLocalAi,
    WelcomeCustomServer,
    WelcomeBack,
    WelcomeContinue,
    WelcomeEnglish,
    WelcomeRussian,
    StartPrepared,
    OpenAppearance,
    CloseAppearance,
    TextSize100,
    TextSize125,
    TextSize150,
    TextSize175,
    TextSize200,
    MeetingTimer,
    MeetingSources,
    MeetingCollapse,
    MeetingExpand,
    MeetingEnd,
    MeetingHide,
    MeetingSharingPrivacy,
    ScreenRecipient,
    ScreenSelection,
    ScreenNotice,
    PresentationState,
    PresentationNotice,
    PresentationInstructions,
    HintSetting,
    OpacitySetting,
    HintChoice0,
    HintChoice1,
    HintChoice2,
    HintChoice3,
    HintChoice4,
    OpacityChoice0,
    OpacityChoice1,
    OpacityChoice2,
    SettingsInterface,
    SettingsPrivacy,
    SettingsDiagnostics,
    SettingsHideForSharing,
    SettingsTestPrivacyRecovery,
    SettingsEnablePrivacyRecovery,
    SettingsPrivacyStatus,
    DiagnosticsSave,
    DiagnosticsStatus,
    SettingsSoundAndSpeech,
    SettingsRefreshSpeechSources,
    SettingsConfigureCloudSpeech,
    SettingsSpeechLanguageAuto,
    SettingsSpeechLanguageEnglish,
    SettingsSpeechLanguageRussian,
    SettingsContextAndInstructions,
    ContextOpen,
    ProfilesOpen,
    ProfilePrevious,
    ProfileNext,
    ProfileNew,
    ProfileNone,
    ProfilePreviousField,
    ProfileNextField,
    ProfileImport,
    ProfileDelete,
    ProfileConfirm,
    ProfileCancelDelete,
    ProfileSave,
    ProfileClose,
    AnswerOptionsStatus,
    AnswerOptionStyle,
    AnswerOptionLowerRate,
    AnswerOptionRaiseRate,
    AnswerOptionEnableAutomatic,
    AnswerOptionDisableAutomatic,
    AnswerOptionEnableMicrophone,
    AnswerOptionDisableMicrophone,
    AnswerOptionEnableSpeculation,
    AnswerOptionDisableSpeculation,
    AnswerOptionLowerNormal,
    AnswerOptionRaiseNormal,
    AnswerOptionLowerDetailed,
    AnswerOptionRaiseDetailed,
    AnswerOptionReasoning,
    ContextGeneral,
    ContextWorkMeeting,
    ContextInterview,
    ContextLanguageLearning,
    ContextFocus,
    ContextSave,
    ContextRestore,
    ContextBack,
    ContextStatus,
    SettingsAnswerModels,
    SettingsAnswerStatus,
    SettingsLocalAnswerSummary,
    SettingsLocalAnswerOpen,
    SettingsApiAnswerSummary,
    SettingsApiAnswerOpen,
    ApiSavedModel,
    ApiImageTest,
    ApiImageStatus,
    ApiProbeStatus,
    SettingsCustomAnswerSummary,
    SettingsCustomAnswerOpen,
    SettingsChatGptSummary,
    SettingsChatGptOpen,
    SettingsGrokBuildSummary,
    SettingsGrokBuildOpen,
    EndPrompt,
    EndSummary,
    EndStatus,
    EndSaveTranscriptText,
    EndSaveTranscriptMarkdown,
    EndSaveSummaryText,
    EndSaveSummaryMarkdown,
    EndWithoutSaving,
    EndCancel,
    LocalSpeechModelStatus,
    LocalSpeechModelControl,
    SettingsAnswerLanguageStatus,
    SettingsAnswerLanguageEnglish,
    SettingsAnswerLanguageRussian,
    MeetingNextAnswerLanguage,
    SettingsSpeechLanguageStatus,
    MeetingPause,
    MeetingResume,
    MicrophonePause,
    MicrophoneResume,
    SystemAudioPause,
    SystemAudioResume,
    MeetingStopCloudAudio,
    MeetingRetryMicrophone,
    MeetingRetrySystemAudio,
}

const NODE_COUNT: usize = Target::MeetingRetrySystemAudio as usize + 1;

impl Target {
    const ALL: [Self; NODE_COUNT] = [
        Self::Status,
        Self::Hint,
        Self::Say,
        Self::Clarify,
        Self::Summary,
        Self::Answer,
        Self::AnswerStatus,
        Self::MeetingError,
        Self::Transcript,
        Self::AnswerTab,
        Self::TranscriptTab,
        Self::JumpToLatest,
        Self::CopySelection,
        Self::ActionSelection,
        Self::ActionFilter,
        Self::FocusQuestion,
        Self::SubmitDraft,
        Self::EnableShortcuts,
        Self::StopAnswer,
        Self::RetryAnswer,
        Self::CopyAnswer,
        Self::FreezeAnswer,
        Self::UnfreezeAnswer,
        Self::DetailedAnswer,
        Self::ClearAnswer,
        Self::WelcomeTitle,
        Self::WelcomeCapture,
        Self::WelcomeData,
        Self::WelcomeLocal,
        Self::WelcomeConnect,
        Self::WelcomeChoices,
        Self::WelcomeApiKey,
        Self::WelcomeChatGpt,
        Self::WelcomeGrokBuild,
        Self::WelcomeLocalAi,
        Self::WelcomeCustomServer,
        Self::WelcomeBack,
        Self::WelcomeContinue,
        Self::WelcomeEnglish,
        Self::WelcomeRussian,
        Self::StartPrepared,
        Self::OpenAppearance,
        Self::CloseAppearance,
        Self::TextSize100,
        Self::TextSize125,
        Self::TextSize150,
        Self::TextSize175,
        Self::TextSize200,
        Self::MeetingTimer,
        Self::MeetingSources,
        Self::MeetingCollapse,
        Self::MeetingExpand,
        Self::MeetingEnd,
        Self::MeetingHide,
        Self::MeetingSharingPrivacy,
        Self::ScreenRecipient,
        Self::ScreenSelection,
        Self::ScreenNotice,
        Self::PresentationState,
        Self::PresentationNotice,
        Self::PresentationInstructions,
        Self::HintSetting,
        Self::OpacitySetting,
        Self::HintChoice0,
        Self::HintChoice1,
        Self::HintChoice2,
        Self::HintChoice3,
        Self::HintChoice4,
        Self::OpacityChoice0,
        Self::OpacityChoice1,
        Self::OpacityChoice2,
        Self::SettingsInterface,
        Self::SettingsPrivacy,
        Self::SettingsDiagnostics,
        Self::SettingsHideForSharing,
        Self::SettingsTestPrivacyRecovery,
        Self::SettingsEnablePrivacyRecovery,
        Self::SettingsPrivacyStatus,
        Self::DiagnosticsSave,
        Self::DiagnosticsStatus,
        Self::SettingsSoundAndSpeech,
        Self::SettingsRefreshSpeechSources,
        Self::SettingsConfigureCloudSpeech,
        Self::SettingsSpeechLanguageAuto,
        Self::SettingsSpeechLanguageEnglish,
        Self::SettingsSpeechLanguageRussian,
        Self::SettingsContextAndInstructions,
        Self::ContextOpen,
        Self::ProfilesOpen,
        Self::ProfilePrevious,
        Self::ProfileNext,
        Self::ProfileNew,
        Self::ProfileNone,
        Self::ProfilePreviousField,
        Self::ProfileNextField,
        Self::ProfileImport,
        Self::ProfileDelete,
        Self::ProfileConfirm,
        Self::ProfileCancelDelete,
        Self::ProfileSave,
        Self::ProfileClose,
        Self::AnswerOptionsStatus,
        Self::AnswerOptionStyle,
        Self::AnswerOptionLowerRate,
        Self::AnswerOptionRaiseRate,
        Self::AnswerOptionEnableAutomatic,
        Self::AnswerOptionDisableAutomatic,
        Self::AnswerOptionEnableMicrophone,
        Self::AnswerOptionDisableMicrophone,
        Self::AnswerOptionEnableSpeculation,
        Self::AnswerOptionDisableSpeculation,
        Self::AnswerOptionLowerNormal,
        Self::AnswerOptionRaiseNormal,
        Self::AnswerOptionLowerDetailed,
        Self::AnswerOptionRaiseDetailed,
        Self::AnswerOptionReasoning,
        Self::ContextGeneral,
        Self::ContextWorkMeeting,
        Self::ContextInterview,
        Self::ContextLanguageLearning,
        Self::ContextFocus,
        Self::ContextSave,
        Self::ContextRestore,
        Self::ContextBack,
        Self::ContextStatus,
        Self::SettingsAnswerModels,
        Self::SettingsAnswerStatus,
        Self::SettingsLocalAnswerSummary,
        Self::SettingsLocalAnswerOpen,
        Self::SettingsApiAnswerSummary,
        Self::SettingsApiAnswerOpen,
        Self::ApiSavedModel,
        Self::ApiImageTest,
        Self::ApiImageStatus,
        Self::ApiProbeStatus,
        Self::SettingsCustomAnswerSummary,
        Self::SettingsCustomAnswerOpen,
        Self::SettingsChatGptSummary,
        Self::SettingsChatGptOpen,
        Self::SettingsGrokBuildSummary,
        Self::SettingsGrokBuildOpen,
        Self::EndPrompt,
        Self::EndSummary,
        Self::EndStatus,
        Self::EndSaveTranscriptText,
        Self::EndSaveTranscriptMarkdown,
        Self::EndSaveSummaryText,
        Self::EndSaveSummaryMarkdown,
        Self::EndWithoutSaving,
        Self::EndCancel,
        Self::LocalSpeechModelStatus,
        Self::LocalSpeechModelControl,
        Self::SettingsAnswerLanguageStatus,
        Self::SettingsAnswerLanguageEnglish,
        Self::SettingsAnswerLanguageRussian,
        Self::MeetingNextAnswerLanguage,
        Self::SettingsSpeechLanguageStatus,
        Self::MeetingPause,
        Self::MeetingResume,
        Self::MicrophonePause,
        Self::MicrophoneResume,
        Self::SystemAudioPause,
        Self::SystemAudioResume,
        Self::MeetingStopCloudAudio,
        Self::MeetingRetryMicrophone,
        Self::MeetingRetrySystemAudio,
    ];

    fn action(self) -> Option<MeetingQuickAction> {
        match self {
            Self::Hint => Some(MeetingQuickAction::Hint),
            Self::Say => Some(MeetingQuickAction::Say),
            Self::Clarify => Some(MeetingQuickAction::Clarify),
            Self::Summary => Some(MeetingQuickAction::Summary),
            _ => None,
        }
    }

    pub(crate) fn identifier(self) -> &'static str {
        match self {
            Self::Status => "freely-meeting-status",
            Self::ScreenRecipient => "freely-screen-recipient",
            Self::ScreenSelection => "freely-screen-selection",
            Self::ScreenNotice => "freely-screen-notice",
            Self::PresentationState => "freely-presentation-state",
            Self::PresentationNotice => "freely-presentation-notice",
            Self::PresentationInstructions => "freely-presentation-instructions",
            Self::Hint => "freely-quick-hint",
            Self::Say => "freely-quick-say",
            Self::Clarify => "freely-quick-clarify",
            Self::Summary => "freely-quick-summary",
            Self::Answer => "freely-meeting-answer",
            Self::AnswerStatus => "freely-meeting-answer-status",
            Self::MeetingError => "freely-meeting-error",
            Self::Transcript => "freely-meeting-transcript",
            Self::AnswerTab => "freely-meeting-answer-tab",
            Self::TranscriptTab => "freely-meeting-transcript-tab",
            Self::JumpToLatest => "freely-transcript-jump-to-latest",
            Self::CopySelection => "freely-copy-selection",
            Self::ActionSelection => "freely-action-selection",
            Self::ActionFilter => "freely-action-filter",
            Self::FocusQuestion => "freely-focus-question",
            Self::SubmitDraft => "freely-submit-question",
            Self::EnableShortcuts => "freely-enable-shortcuts",
            Self::StopAnswer => "freely-answer-stop",
            Self::RetryAnswer => "freely-answer-retry",
            Self::CopyAnswer => "freely-answer-copy",
            Self::FreezeAnswer => "freely-answer-freeze",
            Self::UnfreezeAnswer => "freely-answer-unfreeze",
            Self::DetailedAnswer => "freely-answer-detailed",
            Self::ClearAnswer => "freely-answer-clear",
            Self::WelcomeTitle => "freely-welcome-title",
            Self::WelcomeCapture => "freely-welcome-capture",
            Self::WelcomeData => "freely-welcome-data",
            Self::WelcomeLocal => "freely-welcome-local",
            Self::WelcomeConnect => "freely-welcome-connect",
            Self::WelcomeChoices => "freely-welcome-choices",
            Self::WelcomeApiKey => "freely-welcome-api-key",
            Self::WelcomeChatGpt => "freely-welcome-chatgpt",
            Self::WelcomeGrokBuild => "freely-welcome-grok-build",
            Self::WelcomeLocalAi => "freely-welcome-local-ai",
            Self::WelcomeCustomServer => "freely-welcome-custom-server",
            Self::WelcomeBack => "freely-welcome-back",
            Self::WelcomeContinue => "freely-welcome-continue",
            Self::WelcomeEnglish => "freely-welcome-english",
            Self::WelcomeRussian => "freely-welcome-russian",
            Self::StartPrepared => "freely-preparation-start",
            Self::OpenAppearance => "freely-open-appearance",
            Self::CloseAppearance => "freely-close-appearance",
            Self::TextSize100 => "freely-text-size-100",
            Self::TextSize125 => "freely-text-size-125",
            Self::TextSize150 => "freely-text-size-150",
            Self::TextSize175 => "freely-text-size-175",
            Self::TextSize200 => "freely-text-size-200",
            Self::MeetingTimer => "freely-meeting-timer",
            Self::MeetingSources => "freely-meeting-sources",
            Self::MeetingCollapse => "freely-meeting-collapse",
            Self::MeetingExpand => "freely-meeting-expand",
            Self::MeetingEnd => "freely-meeting-end",
            Self::MeetingHide => "freely-meeting-hide",
            Self::MeetingSharingPrivacy => "freely-meeting-sharing-privacy",
            Self::HintSetting => "freely-hint-shortcut-current",
            Self::OpacitySetting => "freely-panel-opacity-current",
            Self::HintChoice0 => "freely-hint-shortcut-0",
            Self::HintChoice1 => "freely-hint-shortcut-1",
            Self::HintChoice2 => "freely-hint-shortcut-2",
            Self::HintChoice3 => "freely-hint-shortcut-3",
            Self::HintChoice4 => "freely-hint-shortcut-4",
            Self::OpacityChoice0 => "freely-panel-opacity-0",
            Self::OpacityChoice1 => "freely-panel-opacity-1",
            Self::OpacityChoice2 => "freely-panel-opacity-2",
            Self::SettingsInterface => "freely-settings-interface",
            Self::SettingsPrivacy => "freely-settings-privacy",
            Self::SettingsDiagnostics => "freely-settings-diagnostics",
            Self::SettingsHideForSharing => "freely-settings-hide-for-sharing",
            Self::SettingsTestPrivacyRecovery => "freely-settings-test-sharing-recovery",
            Self::SettingsEnablePrivacyRecovery => "freely-settings-enable-sharing-recovery",
            Self::SettingsPrivacyStatus => "freely-settings-privacy-status",
            Self::DiagnosticsSave => "freely-save-diagnostics",
            Self::DiagnosticsStatus => "freely-diagnostics-status",
            Self::SettingsSoundAndSpeech => "freely-settings-sound-and-speech",
            Self::SettingsRefreshSpeechSources => "freely-settings-refresh-speech-sources",
            Self::SettingsConfigureCloudSpeech => "freely-settings-configure-cloud-speech",
            Self::SettingsSpeechLanguageAuto => "freely-speech-language-auto",
            Self::SettingsSpeechLanguageEnglish => "freely-speech-language-en",
            Self::SettingsSpeechLanguageRussian => "freely-speech-language-ru",
            Self::SettingsContextAndInstructions => "freely-settings-context-and-instructions",
            Self::ContextOpen => "freely-context-open",
            Self::ProfilesOpen => "freely-profiles-open",
            Self::ProfilePrevious => "freely-profile-previous",
            Self::ProfileNext => "freely-profile-next",
            Self::ProfileNew => "freely-profile-new",
            Self::ProfileNone => "freely-profile-none",
            Self::ProfilePreviousField => "freely-profile-previous-field",
            Self::ProfileNextField => "freely-profile-next-field",
            Self::ProfileImport => "freely-profile-import",
            Self::ProfileDelete => "freely-profile-delete",
            Self::ProfileConfirm => "freely-profile-confirm",
            Self::ProfileCancelDelete => "freely-profile-cancel-delete",
            Self::ProfileSave => "freely-profile-save",
            Self::ProfileClose => "freely-profile-close",
            Self::AnswerOptionsStatus => "freely-answer-options-status",
            Self::AnswerOptionStyle => "freely-answer-option-style",
            Self::AnswerOptionLowerRate => "freely-answer-option-lower-rate",
            Self::AnswerOptionRaiseRate => "freely-answer-option-raise-rate",
            Self::AnswerOptionEnableAutomatic => "freely-answer-option-enable-automatic",
            Self::AnswerOptionDisableAutomatic => "freely-answer-option-disable-automatic",
            Self::AnswerOptionEnableMicrophone => "freely-answer-option-enable-microphone",
            Self::AnswerOptionDisableMicrophone => "freely-answer-option-disable-microphone",
            Self::AnswerOptionEnableSpeculation => "freely-answer-option-enable-speculation",
            Self::AnswerOptionDisableSpeculation => "freely-answer-option-disable-speculation",
            Self::AnswerOptionLowerNormal => "freely-answer-option-lower-normal",
            Self::AnswerOptionRaiseNormal => "freely-answer-option-raise-normal",
            Self::AnswerOptionLowerDetailed => "freely-answer-option-lower-detailed",
            Self::AnswerOptionRaiseDetailed => "freely-answer-option-raise-detailed",
            Self::AnswerOptionReasoning => "freely-answer-option-reasoning",
            Self::ContextGeneral => "freely-context-general",
            Self::ContextWorkMeeting => "freely-context-work-meeting",
            Self::ContextInterview => "freely-context-interview",
            Self::ContextLanguageLearning => "freely-context-language-learning",
            Self::ContextFocus => "freely-context-focus-instructions",
            Self::ContextSave => "freely-context-save",
            Self::ContextRestore => "freely-context-restore",
            Self::ContextBack => "freely-context-back",
            Self::ContextStatus => "freely-context-status",
            Self::SettingsAnswerModels => "freely-settings-answer-models",
            Self::SettingsAnswerStatus => "freely-settings-answer-status",
            Self::SettingsLocalAnswerSummary => "freely-settings-local-answer-summary",
            Self::SettingsLocalAnswerOpen => "freely-settings-local-answer-open",
            Self::SettingsApiAnswerSummary => "freely-settings-api-answer-summary",
            Self::SettingsApiAnswerOpen => "freely-settings-api-answer-open",
            Self::ApiSavedModel => "freely-api-saved-model",
            Self::ApiImageTest => "freely-api-test-image",
            Self::ApiImageStatus => "freely-api-image-status",
            Self::ApiProbeStatus => "freely-api-probe-status",
            Self::SettingsCustomAnswerSummary => "freely-settings-custom-answer-summary",
            Self::SettingsCustomAnswerOpen => "freely-settings-custom-answer-open",
            Self::SettingsChatGptSummary => "freely-settings-chatgpt-summary",
            Self::SettingsChatGptOpen => "freely-settings-chatgpt-open",
            Self::SettingsGrokBuildSummary => "freely-settings-grok-build-summary",
            Self::SettingsGrokBuildOpen => "freely-settings-grok-build-open",
            Self::EndPrompt => "freely-end-prompt",
            Self::EndSummary => "freely-end-summary",
            Self::EndStatus => "freely-end-status",
            Self::EndSaveTranscriptText => "freely-end-transcript-text",
            Self::EndSaveTranscriptMarkdown => "freely-end-transcript-markdown",
            Self::EndSaveSummaryText => "freely-end-summary-text",
            Self::EndSaveSummaryMarkdown => "freely-end-summary-markdown",
            Self::EndWithoutSaving => "freely-end-without-saving",
            Self::EndCancel => "freely-end-cancel",
            Self::LocalSpeechModelStatus => "freely-local-speech-model-status",
            Self::LocalSpeechModelControl => "freely-local-speech-model-control",
            Self::SettingsAnswerLanguageStatus => "freely-settings-answer-language-status",
            Self::SettingsAnswerLanguageEnglish => "freely-settings-answer-language-en",
            Self::SettingsAnswerLanguageRussian => "freely-settings-answer-language-ru",
            Self::MeetingNextAnswerLanguage => "freely-meeting-next-answer-language",
            Self::SettingsSpeechLanguageStatus => "freely-settings-speech-language-status",
            Self::MeetingPause => "freely-meeting-pause",
            Self::MeetingResume => "freely-meeting-resume",
            Self::MicrophonePause => "freely-meeting-pause-microphone",
            Self::MicrophoneResume => "freely-meeting-resume-microphone",
            Self::SystemAudioPause => "freely-meeting-pause-system-audio",
            Self::SystemAudioResume => "freely-meeting-resume-system-audio",
            Self::MeetingStopCloudAudio => "freely-meeting-stop-cloud-audio",
            Self::MeetingRetryMicrophone => "freely-meeting-retry-microphone",
            Self::MeetingRetrySystemAudio => "freely-meeting-retry-system-audio",
        }
    }

    fn is_text(self) -> bool {
        matches!(
            self,
            Self::Status
                | Self::ScreenRecipient
                | Self::ScreenSelection
                | Self::ScreenNotice
                | Self::PresentationState
                | Self::PresentationNotice
                | Self::PresentationInstructions
                | Self::MeetingTimer
                | Self::MeetingSources
                | Self::HintSetting
                | Self::OpacitySetting
                | Self::SettingsPrivacyStatus
                | Self::SettingsAnswerStatus
                | Self::SettingsLocalAnswerSummary
                | Self::SettingsApiAnswerSummary
                | Self::ApiSavedModel
                | Self::ApiImageStatus
                | Self::ApiProbeStatus
                | Self::SettingsCustomAnswerSummary
                | Self::SettingsChatGptSummary
                | Self::SettingsGrokBuildSummary
                | Self::DiagnosticsStatus
                | Self::ContextStatus
                | Self::AnswerOptionsStatus
                | Self::EndPrompt
                | Self::EndSummary
                | Self::EndStatus
                | Self::LocalSpeechModelStatus
                | Self::SettingsAnswerLanguageStatus
                | Self::SettingsSpeechLanguageStatus
                | Self::Answer
                | Self::AnswerStatus
                | Self::MeetingError
                | Self::Transcript
                | Self::ActionSelection
                | Self::ActionFilter
                | Self::WelcomeTitle
                | Self::WelcomeCapture
                | Self::WelcomeData
                | Self::WelcomeChoices
        )
    }
}

impl From<MeetingQuickAction> for Target {
    fn from(action: MeetingQuickAction) -> Self {
        match action {
            MeetingQuickAction::Hint => Self::Hint,
            MeetingQuickAction::Say => Self::Say,
            MeetingQuickAction::Clarify => Self::Clarify,
            MeetingQuickAction::Summary => Self::Summary,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AnswerControl {
    Stop(AnswerGenerationId),
    Retry(AnswerRetry),
    Displayed(AnswerAction, AnswerGenerationId),
}

impl AnswerControl {
    pub(crate) fn message(self) -> Message {
        match self {
            Self::Displayed(action, generation) => Message::DisplayedAnswer(action, generation),
            Self::Stop(generation) => Message::Action(ShellAction::StopAnswer { generation }),
            Self::Retry(AnswerRetry::Text(generation)) => {
                Message::Action(ShellAction::RetryAnswer { generation })
            }
            Self::Retry(AnswerRetry::Screen(generation)) => Message::ScreenContext(
                crate::view::screen_context::Action::OpenForRetry(generation),
            ),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct MeetingAudioControl {
    pub(crate) session: Uuid,
    pub(crate) action: MeetingAudioAction,
    pub(crate) revision: u64,
    pub(crate) power_revision: u64,
    pub(crate) compact: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct MeetingAudioRetryControl {
    pub(crate) session: Uuid,
    pub(crate) source: MeetingAudioSource,
    pub(crate) revision: u64,
}

impl MeetingAudioRetryControl {
    pub(crate) fn request(self) -> AudioSourceRetry {
        AudioSourceRetry {
            session_id: self.session.to_string(),
            source: self.source,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum MeetingPanelControl {
    Hint,
    SelectRoute(Route),
    JumpToLatest,
    CopySelection(Uuid),
    FocusQuestion,
    SubmitDraft(Option<Uuid>),
    EnableShortcuts,
    Collapse,
    Expand,
    End,
    Hide,
    SharingPrivacy,
    NextAnswerLanguage,
    Audio(MeetingAudioControl),
    RetryAudio(MeetingAudioRetryControl),
}

impl MeetingPanelControl {
    pub(crate) fn message(self) -> Message {
        match self {
            Self::Hint => Message::Action(ShellAction::QuickAction {
                action: MeetingQuickAction::Hint,
            }),
            Self::SelectRoute(route) => Message::SelectRoute(route),
            Self::JumpToLatest => Message::JumpToLatest,
            Self::CopySelection(id) => Message::CopySelection(Some(id)),
            Self::FocusQuestion => Message::Action(ShellAction::FocusQuestion),
            Self::SubmitDraft(session) => Message::SubmitDraft(session, None),
            Self::EnableShortcuts => Message::Action(ShellAction::EnableShortcuts),
            Self::Collapse => Message::SetCompactMeeting(true),
            Self::Expand => Message::SetCompactMeeting(false),
            Self::End => Message::ConfirmEnd,
            Self::Hide => Message::Action(ShellAction::Hide),
            Self::SharingPrivacy => Message::OpenMeetingPrivacy,
            Self::NextAnswerLanguage => Message::OpenNextMeetingAnswerLanguage,
            Self::Audio(control) => Message::MeetingAudio(control),
            Self::RetryAudio(control) => Message::RetryMeetingAudio(control),
        }
    }
}

#[derive(Clone, Copy)]
enum Press {
    ApiImageTest(u64),
    Quick(MeetingQuickAction),
    Answer(AnswerControl),
    Welcome(welcome::Action),
    StartPrepared,
    Appearance(bool),
    TextSize(u8),
    MeetingPanel(MeetingPanelControl),
    HintShortcut {
        expected: Option<ShortcutChord>,
        selected: Option<ShortcutChord>,
    },
    PanelOpacity {
        expected: f64,
        selected: f64,
    },
    Settings(SettingsControl),
    Context(WindowId, ContextAction),
    Diagnostics(DiagnosticsOrigin),
    EndChoice(Uuid, EndChoice),
    ModelControl(ModelControl),
}

impl Press {
    fn message(self) -> Message {
        match self {
            Self::ApiImageTest(revision) => {
                Message::ApiAnswer(crate::api_answers::Action::VerifyImage(revision))
            }
            Self::Quick(action) => Message::Action(ShellAction::QuickAction { action }),
            Self::Answer(action) => action.message(),
            Self::Welcome(action) => Message::Welcome(action),
            Self::StartPrepared => Message::RequestStartPrepared,
            Self::Appearance(open) => Message::SetAppearanceSettingsOpen(open),
            Self::TextSize(percent) => Message::ChooseTextSize(percent),
            Self::MeetingPanel(control) => control.message(),
            Self::HintShortcut { expected, selected } => {
                Message::SetHintShortcut { expected, selected }
            }
            Self::PanelOpacity { expected, selected } => {
                Message::SetPanelOpacity { expected, selected }
            }
            Self::Settings(action) => action.message(),
            Self::Context(id, action) => Message::SettingsMeetingContext(id, action),
            Self::Diagnostics(origin) => Message::ChooseDiagnostics(origin),
            Self::EndChoice(revision, choice) => Message::EndChoice(revision, choice),
            Self::ModelControl(control) => Message::ModelControl(control),
        }
    }
}

// Dynamic rows carry the action that was actually painted. In particular a retained
// VoiceOver button must not approve a new preview or a different Presentation.
#[derive(Clone, PartialEq)]
pub(crate) enum Choice {
    Setup(SetupChoice),
    Screen(screen_context::Action),
    Presentation(presentation::Action),
}

impl From<SetupChoice> for Choice {
    fn from(value: SetupChoice) -> Self {
        Self::Setup(value)
    }
}

impl From<screen_context::Action> for Choice {
    fn from(value: screen_context::Action) -> Self {
        Self::Screen(value)
    }
}

impl From<presentation::Action> for Choice {
    fn from(value: presentation::Action) -> Self {
        Self::Presentation(value)
    }
}

impl Choice {
    pub(crate) fn message(self) -> Message {
        match self {
            Self::Setup(choice) => Message::SetupChoice(choice),
            Self::Screen(action) => Message::ScreenContext(action),
            Self::Presentation(action) => Message::Presentation(action),
        }
    }
}

struct Action {
    press: Rc<Cell<Option<Press>>>,
    choice: Option<Choice>,
    send: UnboundedSender<Message>,
}

struct Node {
    view: Retained<NSView>,
    press: Option<Rc<Cell<Option<Press>>>>,
}

impl Node {
    fn new(target: Target, mtm: MainThreadMarker, send: &UnboundedSender<Message>) -> Self {
        Self::create(target.identifier(), target.is_text(), None, mtm, send)
    }

    fn create(
        id: &str,
        text: bool,
        choice: Option<Choice>,
        mtm: MainThreadMarker,
        send: &UnboundedSender<Message>,
    ) -> Self {
        let (view, role, press) = if text {
            (
                NSView::initWithFrame(NSView::alloc(mtm), NSRect::ZERO),
                unsafe { NSAccessibilityStaticTextRole },
                None,
            )
        } else {
            let press = Rc::new(Cell::new(None));
            let view = ActionView::alloc(mtm).set_ivars(Action {
                press: press.clone(),
                choice,
                send: send.clone(),
            });
            let view: Retained<ActionView> =
                unsafe { msg_send![super(view), initWithFrame: NSRect::ZERO] };
            (
                view.into_super().into_super().into_super(),
                unsafe { NSAccessibilityButtonRole },
                Some(press),
            )
        };
        view.setAccessibilityElement(true);
        view.setAccessibilityRole(Some(role));
        view.setAccessibilityIdentifier(Some(&NSString::from_str(id)));
        view.setHidden(true);
        Self { view, press }
    }

    fn disable(&self) {
        if let Some(press) = &self.press {
            press.set(None);
        }
    }
}

fn replace_action_view(previous: Option<Press>, next: Option<Press>) -> bool {
    match next {
        Some(Press::ApiImageTest(revision)) => {
            !matches!(previous, Some(Press::ApiImageTest(current)) if current == revision)
        }
        Some(Press::EndChoice(revision, _)) => {
            !matches!(previous, Some(Press::EndChoice(current, _)) if current == revision)
        }
        Some(Press::ModelControl(control)) => {
            !matches!(previous, Some(Press::ModelControl(current)) if current == control)
        }
        Some(Press::Settings(SettingsControl::ChooseAnswerLanguage(control))) => !matches!(
            previous,
            Some(Press::Settings(SettingsControl::ChooseAnswerLanguage(current)))
                if current == control
        ),
        Some(Press::Settings(SettingsControl::ChooseNextWhisperLanguage(control))) => !matches!(
            previous,
            Some(Press::Settings(SettingsControl::ChooseNextWhisperLanguage(current)))
                if current == control
        ),
        Some(Press::MeetingPanel(MeetingPanelControl::Audio(control))) => !matches!(
            previous,
            Some(Press::MeetingPanel(MeetingPanelControl::Audio(current))) if current == control
        ),
        Some(Press::MeetingPanel(MeetingPanelControl::CopySelection(id))) => !matches!(
            previous,
            Some(Press::MeetingPanel(MeetingPanelControl::CopySelection(current))) if current == id
        ),
        Some(Press::MeetingPanel(MeetingPanelControl::SubmitDraft(session))) => !matches!(
            previous,
            Some(Press::MeetingPanel(MeetingPanelControl::SubmitDraft(current))) if current == session
        ),
        Some(Press::MeetingPanel(MeetingPanelControl::RetryAudio(control))) => !matches!(
            previous,
            Some(Press::MeetingPanel(MeetingPanelControl::RetryAudio(current))) if current == control
        ),
        _ => false,
    }
}

pub(crate) struct Projection {
    nodes: [RefCell<Rc<Node>>; NODE_COUNT],
    choices: RefCell<Vec<(Choice, Node)>>,
    send: UnboundedSender<Message>,
}

define_class!(
    #[unsafe(super(NSButton))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Action]
    struct ActionView;

    impl ActionView {
        #[unsafe(method(drawRect:))]
        fn draw(&self, _dirty_rect: NSRect) {
            // GPUI draws the button in this same rectangle.
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            false
        }

        #[unsafe(method(accessibilityPerformPress))]
        fn perform_press(&self) -> bool {
            let action = self.ivars();
            !self.isHiddenOrHasHiddenAncestor()
                && self.window().is_some_and(|window| window.isVisible())
                && action
                    .press
                    .get()
                    .map(Press::message)
                    .or_else(|| action.choice.clone().map(Choice::message))
                    .is_some_and(|message| action.send.send(message).is_ok())
        }
    }
);

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Projection]
    pub(crate) struct MeetingAccessibility;

    impl MeetingAccessibility {
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> Option<Retained<NSView>> {
            // GPUI and the native editors own pointer input and keyboard focus.
            None
        }
    }
);

impl MeetingAccessibility {
    pub(crate) fn install(
        content: &NSView,
        gpui_view: &NSView,
        mtm: MainThreadMarker,
        send: UnboundedSender<Message>,
    ) -> Retained<Self> {
        let nodes = Target::ALL.map(|target| RefCell::new(Rc::new(Node::new(target, mtm, &send))));
        let group = Self::alloc(mtm).set_ivars(Projection {
            nodes,
            choices: RefCell::default(),
            send,
        });
        let group: Retained<Self> =
            unsafe { msg_send![super(group), initWithFrame: content.bounds()] };
        group.setAccessibilityElement(true);
        group.setAccessibilityRole(Some(unsafe { NSAccessibilityGroupRole }));
        group.setAccessibilityLabel(Some(ns_string!("Freely")));
        group.setAutoresizingMask(gpui_view.autoresizingMask());
        for slot in &group.ivars().nodes {
            let node = Rc::clone(&slot.borrow());
            group.addSubview(&node.view);
        }
        content.addSubview_positioned_relativeTo(
            &group,
            NSWindowOrderingMode::Above,
            Some(gpui_view),
        );
        group
    }

    pub(crate) fn clear(&self) {
        self.publish(std::array::from_fn(|_| None), Vec::new());
    }

    fn publish(&self, frame: [Option<Sample>; NODE_COUNT], choices: Vec<ChoiceSample>) {
        // A deferred render may outlive Hide. Never republish into an ordered-out window.
        let visible = self.window().is_some_and(|window| window.isVisible());
        let height = self.bounds().size.height;
        let mut layout_changed = false;
        let projection = self.ivars();
        for ((target, slot), sample) in Target::ALL.into_iter().zip(&projection.nodes).zip(frame) {
            let mut node = Rc::clone(&slot.borrow());
            let Some(sample) = sample.filter(|_| visible) else {
                node.disable();
                let view = &node.view;
                if !view.isHidden() {
                    view.setHidden(true);
                    view.setAccessibilityLabel(None);
                    // The view never owns any other value type.
                    unsafe { view.setAccessibilityValue(None) };
                    layout_changed = true;
                }
                continue;
            };
            let previous = node.press.as_ref().and_then(|press| press.get());
            if replace_action_view(previous, sample.action) {
                node = Rc::new(Node::new(target, self.mtm(), &projection.send));
                // Retained AX elements can outlive the action they represented.
                let retired = slot.replace(Rc::clone(&node));
                retired.disable();
                self.addSubview_positioned_relativeTo(
                    &node.view,
                    NSWindowOrderingMode::Above,
                    Some(&retired.view),
                );
                retired.view.removeFromSuperview();
                layout_changed = true;
            }
            let view = &node.view;
            if let Some(press) = &node.press {
                press.set(sample.action.or_else(|| target.action().map(Press::Quick)));
            }
            let rect = cocoa_frame(sample.bounds, height);
            if rect != view.frame() {
                view.setFrame(rect);
                layout_changed = true;
            }
            let label = NSString::from_str(&sample.label);
            if view.accessibilityLabel().as_deref() != Some(&*label) {
                view.setAccessibilityLabel(Some(&label));
            }
            if let Some(value) = sample.value {
                let value = NSString::from_str(&value);
                let previous = view
                    .accessibilityValue()
                    .and_then(|value| value.downcast::<NSString>().ok());
                if previous.as_deref() != Some(&*value) {
                    // AXStaticText exposes its text to VoiceOver through AXValue.
                    unsafe { view.setAccessibilityValue(Some(&value)) };
                    if matches!(
                        target,
                        Target::Status
                            | Target::ContextStatus
                            | Target::AnswerOptionsStatus
                            | Target::ScreenNotice
                            | Target::PresentationState
                            | Target::PresentationNotice
                            | Target::AnswerStatus
                            | Target::ApiImageStatus
                            | Target::ApiProbeStatus
                            | Target::MeetingError
                            | Target::ActionSelection
                            | Target::EndStatus
                            | Target::LocalSpeechModelStatus
                            | Target::SettingsAnswerLanguageStatus
                            | Target::SettingsSpeechLanguageStatus
                    ) && !view.isHidden()
                    {
                        unsafe {
                            NSAccessibilityPostNotification(
                                view,
                                NSAccessibilityValueChangedNotification,
                            )
                        };
                    }
                }
            }
            if view.isHidden() {
                view.setHidden(false);
                layout_changed = true;
            }
        }
        // The inventory is variable in size. Keep each visible button bound to
        // its exact choice. A retained AX reference must never select the app
        // or device that later occupies the same row.
        let mut previous = projection.choices.take();
        let mut current = Vec::with_capacity(choices.len());
        for sample in choices.into_iter().filter(|_| visible) {
            let node = if let Some(index) = previous
                .iter()
                .position(|(choice, _)| *choice == sample.choice)
            {
                previous.swap_remove(index).1
            } else {
                let node = Node::create(
                    &sample.id,
                    false,
                    Some(sample.choice.clone()),
                    self.mtm(),
                    &projection.send,
                );
                self.addSubview(&node.view);
                layout_changed = true;
                node
            };
            let rect = cocoa_frame(sample.bounds, height);
            if rect != node.view.frame() {
                node.view.setFrame(rect);
                layout_changed = true;
            }
            let label = NSString::from_str(&sample.label);
            if node.view.accessibilityLabel().as_deref() != Some(&*label) {
                node.view.setAccessibilityLabel(Some(&label));
                layout_changed = true;
            }
            node.view.setHidden(false);
            current.push((sample.choice, node));
        }
        projection.choices.replace(current);
        for (_, retired) in previous {
            retired.view.setHidden(true);
            retired.view.setAccessibilityLabel(None);
            retired.view.removeFromSuperview();
            layout_changed = true;
        }
        if visible && layout_changed {
            // This event refreshes the tree without moving keyboard or VoiceOver focus.
            unsafe {
                NSAccessibilityPostNotification(self, NSAccessibilityLayoutChangedNotification)
            };
        }
    }
}

struct Sample {
    bounds: Bounds<Pixels>,
    label: String,
    value: Option<String>,
    action: Option<Press>,
}

struct ChoiceSample {
    bounds: Bounds<Pixels>,
    id: String,
    label: String,
    choice: Choice,
}

pub(crate) struct Frame(Rc<FrameState>);

struct FrameState {
    bridge: Weak<MeetingAccessibility>,
    samples: RefCell<[Option<Sample>; NODE_COUNT]>,
    choices: RefCell<Vec<ChoiceSample>>,
    scheduled: Cell<bool>,
}

impl Frame {
    pub(crate) fn new(bridge: Weak<MeetingAccessibility>) -> Self {
        Self(Rc::new(FrameState {
            bridge,
            samples: RefCell::new(std::array::from_fn(|_| None)),
            choices: RefCell::default(),
            scheduled: Cell::new(false),
        }))
    }

    pub(crate) fn marker(
        &self,
        target: Target,
        label: String,
        value: Option<String>,
    ) -> impl IntoElement + use<> {
        self.sample(target, label, value, None)
    }

    pub(crate) fn image_probe_marker(
        &self,
        name: String,
        revision: u64,
    ) -> impl IntoElement + use<> {
        self.sample(
            Target::ApiImageTest,
            name,
            None,
            Some(Press::ApiImageTest(revision)),
        )
    }

    pub(crate) fn settings_marker(
        &self,
        target: Target,
        label: &'static str,
        action: Option<SettingsControl>,
    ) -> impl IntoElement + use<> {
        self.sample(target, label.to_owned(), None, action.map(Press::Settings))
    }

    pub(crate) fn context_marker(
        &self,
        label: &'static str,
        id: WindowId,
        action: ContextAction,
    ) -> Option<impl IntoElement + use<>> {
        let target = match action {
            ContextAction::Open => Target::ContextOpen,
            ContextAction::OpenProfiles => Target::ProfilesOpen,
            ContextAction::Profile(_, action) => {
                use freely_desktop::profiles::Action;
                match action {
                    Action::Previous => Target::ProfilePrevious,
                    Action::Next => Target::ProfileNext,
                    Action::New => Target::ProfileNew,
                    Action::None => Target::ProfileNone,
                    Action::PreviousField => Target::ProfilePreviousField,
                    Action::NextField => Target::ProfileNextField,
                    Action::Import => Target::ProfileImport,
                    Action::Delete => Target::ProfileDelete,
                    Action::Confirm => Target::ProfileConfirm,
                    Action::CancelDelete => Target::ProfileCancelDelete,
                    Action::Save => Target::ProfileSave,
                    Action::Close => Target::ProfileClose,
                }
            }
            ContextAction::Select(MeetingContextPreset::General) => Target::ContextGeneral,
            ContextAction::Select(MeetingContextPreset::WorkMeeting) => Target::ContextWorkMeeting,
            ContextAction::Select(MeetingContextPreset::Interview) => Target::ContextInterview,
            ContextAction::Select(MeetingContextPreset::LanguageLearning) => {
                Target::ContextLanguageLearning
            }
            ContextAction::FocusInstructions => Target::ContextFocus,
            ContextAction::Save => Target::ContextSave,
            ContextAction::RestoreDefault => Target::ContextRestore,
            ContextAction::Close => Target::ContextBack,
            _ => return None,
        };
        Some(self.sample(
            target,
            label.to_owned(),
            None,
            Some(Press::Context(id, action)),
        ))
    }

    pub(crate) fn diagnostics_marker(
        &self,
        label: &'static str,
        origin: DiagnosticsOrigin,
    ) -> impl IntoElement + use<> {
        self.sample(
            Target::DiagnosticsSave,
            label.to_owned(),
            None,
            Some(Press::Diagnostics(origin)),
        )
    }

    pub(crate) fn model_control_marker(
        &self,
        label: &'static str,
        control: ModelControl,
    ) -> impl IntoElement + use<> {
        self.sample(
            Target::LocalSpeechModelControl,
            label.to_owned(),
            None,
            Some(Press::ModelControl(control)),
        )
    }

    pub(crate) fn answer_marker(
        &self,
        label: &'static str,
        action: AnswerControl,
    ) -> impl IntoElement + use<> {
        let target = match action {
            AnswerControl::Stop(_) => Target::StopAnswer,
            AnswerControl::Retry(_) => Target::RetryAnswer,
            AnswerControl::Displayed(action, _) => match action {
                AnswerAction::Copy => Target::CopyAnswer,
                AnswerAction::Freeze => Target::FreezeAnswer,
                AnswerAction::Unfreeze => Target::UnfreezeAnswer,
                AnswerAction::Detailed => Target::DetailedAnswer,
                AnswerAction::Clear => Target::ClearAnswer,
            },
        };
        self.sample(target, label.to_owned(), None, Some(Press::Answer(action)))
    }

    pub(crate) fn meeting_panel_marker(
        &self,
        label: &'static str,
        control: MeetingPanelControl,
    ) -> impl IntoElement + use<> {
        let target = match control {
            MeetingPanelControl::Hint => Target::Hint,
            MeetingPanelControl::SelectRoute(Route::Answer) => Target::AnswerTab,
            MeetingPanelControl::SelectRoute(Route::Transcript) => Target::TranscriptTab,
            MeetingPanelControl::JumpToLatest => Target::JumpToLatest,
            MeetingPanelControl::CopySelection(_) => Target::CopySelection,
            MeetingPanelControl::FocusQuestion => Target::FocusQuestion,
            MeetingPanelControl::SubmitDraft(_) => Target::SubmitDraft,
            MeetingPanelControl::EnableShortcuts => Target::EnableShortcuts,
            MeetingPanelControl::Collapse => Target::MeetingCollapse,
            MeetingPanelControl::Expand => Target::MeetingExpand,
            MeetingPanelControl::End => Target::MeetingEnd,
            MeetingPanelControl::Hide => Target::MeetingHide,
            MeetingPanelControl::SharingPrivacy => Target::MeetingSharingPrivacy,
            MeetingPanelControl::NextAnswerLanguage => Target::MeetingNextAnswerLanguage,
            MeetingPanelControl::Audio(control) => match control.action {
                MeetingAudioAction::Pause => Target::MeetingPause,
                MeetingAudioAction::Resume => Target::MeetingResume,
                MeetingAudioAction::PauseSource(MeetingAudioSource::Microphone) => {
                    Target::MicrophonePause
                }
                MeetingAudioAction::ResumeSource(MeetingAudioSource::Microphone) => {
                    Target::MicrophoneResume
                }
                MeetingAudioAction::PauseSource(MeetingAudioSource::SystemAudio) => {
                    Target::SystemAudioPause
                }
                MeetingAudioAction::ResumeSource(MeetingAudioSource::SystemAudio) => {
                    Target::SystemAudioResume
                }
                MeetingAudioAction::RevokeCloudSpeech => Target::MeetingStopCloudAudio,
            },
            MeetingPanelControl::RetryAudio(control) => match control.source {
                MeetingAudioSource::Microphone => Target::MeetingRetryMicrophone,
                MeetingAudioSource::SystemAudio => Target::MeetingRetrySystemAudio,
            },
        };
        self.sample(
            target,
            label.to_owned(),
            None,
            Some(Press::MeetingPanel(control)),
        )
    }

    pub(crate) fn end_choice_marker(
        &self,
        label: &'static str,
        revision: Uuid,
        choice: EndChoice,
    ) -> impl IntoElement + use<> {
        let target = match choice {
            EndChoice::SaveTranscript(TranscriptExportFormat::Text) => {
                Target::EndSaveTranscriptText
            }
            EndChoice::SaveTranscript(TranscriptExportFormat::Markdown) => {
                Target::EndSaveTranscriptMarkdown
            }
            EndChoice::SaveSummary(TranscriptExportFormat::Text) => Target::EndSaveSummaryText,
            EndChoice::SaveSummary(TranscriptExportFormat::Markdown) => {
                Target::EndSaveSummaryMarkdown
            }
            EndChoice::EndWithoutSaving => Target::EndWithoutSaving,
            EndChoice::Cancel => Target::EndCancel,
        };
        self.sample(
            target,
            label.to_owned(),
            None,
            Some(Press::EndChoice(revision, choice)),
        )
    }

    pub(crate) fn hint_shortcut_marker(
        &self,
        index: usize,
        label: String,
        expected: Option<ShortcutChord>,
        selected: Option<ShortcutChord>,
    ) -> impl IntoElement + use<> {
        let target = [
            Target::HintChoice0,
            Target::HintChoice1,
            Target::HintChoice2,
            Target::HintChoice3,
            Target::HintChoice4,
        ][index];
        self.sample(
            target,
            label,
            None,
            Some(Press::HintShortcut { expected, selected }),
        )
    }

    pub(crate) fn opacity_marker(
        &self,
        index: usize,
        label: String,
        expected: f64,
        selected: f64,
    ) -> impl IntoElement + use<> {
        let target = [
            Target::OpacityChoice0,
            Target::OpacityChoice1,
            Target::OpacityChoice2,
        ][index];
        self.sample(
            target,
            label,
            None,
            Some(Press::PanelOpacity { expected, selected }),
        )
    }

    pub(crate) fn welcome_marker(
        &self,
        target: Target,
        label: &'static str,
        action: welcome::Action,
    ) -> impl IntoElement + use<> {
        self.sample(target, label.to_owned(), None, Some(Press::Welcome(action)))
    }

    pub(crate) fn start_marker(&self, label: &'static str) -> impl IntoElement + use<> {
        self.sample(
            Target::StartPrepared,
            label.to_owned(),
            None,
            Some(Press::StartPrepared),
        )
    }

    pub(crate) fn appearance_marker(
        &self,
        label: &'static str,
        open: bool,
    ) -> impl IntoElement + use<> {
        self.sample(
            if open {
                Target::OpenAppearance
            } else {
                Target::CloseAppearance
            },
            label.to_owned(),
            None,
            Some(Press::Appearance(open)),
        )
    }

    pub(crate) fn text_size_marker(
        &self,
        index: usize,
        label: String,
        percent: u8,
    ) -> impl IntoElement + use<> {
        let targets = [
            Target::TextSize100,
            Target::TextSize125,
            Target::TextSize150,
            Target::TextSize175,
            Target::TextSize200,
        ];
        self.sample(targets[index], label, None, Some(Press::TextSize(percent)))
    }

    pub(crate) fn choice_marker<T: Into<Choice>>(
        &self,
        id: String,
        label: String,
        choice: T,
    ) -> impl IntoElement + use<T> {
        let choice = choice.into();
        self.observe(move |frame, bounds| {
            frame.choices.borrow_mut().push(ChoiceSample {
                bounds,
                id,
                label,
                choice,
            });
        })
    }

    fn sample(
        &self,
        target: Target,
        label: String,
        value: Option<String>,
        action: Option<Press>,
    ) -> impl IntoElement + use<> {
        self.observe(move |frame, bounds| {
            frame.samples.borrow_mut()[target as usize] = Some(Sample {
                bounds,
                label,
                value,
                action,
            });
        })
    }

    fn observe(
        &self,
        record: impl FnOnce(&FrameState, Bounds<Pixels>) + 'static,
    ) -> impl IntoElement {
        let frame = self.0.clone();
        canvas(
            move |bounds, window, cx| {
                let bounds = bounds.intersect(&window.content_mask().bounds);
                if bounds.size.width > px(0.0) && bounds.size.height > px(0.0) {
                    record(&frame, bounds);
                }
                if !frame.scheduled.replace(true) {
                    window.defer(cx, move |_, _| {
                        if let Some(bridge) = frame.bridge.load() {
                            let samples = frame.samples.replace(std::array::from_fn(|_| None));
                            bridge.publish(samples, frame.choices.take());
                        }
                    });
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }
}

fn cocoa_frame(bounds: Bounds<Pixels>, view_height: f64) -> NSRect {
    let x = f64::from(f32::from(bounds.origin.x));
    let y = f64::from(f32::from(bounds.origin.y));
    let width = f64::from(f32::from(bounds.size.width));
    let height = f64::from(f32::from(bounds.size.height));
    NSRect::new(
        NSPoint::new(x, view_height - y - height),
        NSSize::new(width, height),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, size};

    #[test]
    fn accessibility_frames_are_flipped_in_content_points() {
        let bounds = Bounds::new(point(px(24.0), px(60.0)), size(px(83.0), px(28.0)));
        let frame = cocoa_frame(bounds, 520.0);
        assert_eq!(frame.origin, NSPoint::new(24.0, 432.0));
        assert_eq!(frame.size, NSSize::new(83.0, 28.0));
    }

    #[test]
    fn image_test_retires_the_old_accessibility_button_on_route_change() {
        let press = |revision| Some(Press::ApiImageTest(revision));
        assert!(!replace_action_view(press(1), press(1)));
        assert!(replace_action_view(press(1), press(2)));
        assert!(replace_action_view(None, press(1)));
    }

    #[test]
    fn meeting_audio_retires_retained_ax_actions_when_their_owner_changes() {
        let control = MeetingAudioControl {
            session: Uuid::new_v4(),
            action: MeetingAudioAction::RevokeCloudSpeech,
            revision: 1,
            power_revision: 0,
            compact: true,
        };
        let press = |control| Some(Press::MeetingPanel(MeetingPanelControl::Audio(control)));
        assert!(!replace_action_view(press(control), press(control)));
        for current in [
            MeetingAudioControl {
                compact: false,
                ..control
            },
            MeetingAudioControl {
                revision: 2,
                ..control
            },
            MeetingAudioControl {
                power_revision: 1,
                ..control
            },
            MeetingAudioControl {
                session: Uuid::new_v4(),
                ..control
            },
        ] {
            assert!(replace_action_view(press(control), press(current)));
        }
        assert!(replace_action_view(None, press(control)));
    }

    #[test]
    fn retry_audio_retires_retained_ax_action_when_replaced() {
        let control = MeetingAudioRetryControl {
            session: Uuid::new_v4(),
            source: MeetingAudioSource::Microphone,
            revision: 1,
        };
        let press = |control| {
            Some(Press::MeetingPanel(MeetingPanelControl::RetryAudio(
                control,
            )))
        };
        assert!(!replace_action_view(press(control), press(control)));
        assert!(replace_action_view(
            press(control),
            press(MeetingAudioRetryControl {
                revision: 2,
                ..control
            }),
        ));
        assert!(replace_action_view(None, press(control)));
    }

    #[test]
    fn next_whisper_language_retires_retained_actions_after_a_save_attempt() {
        use crate::view::whisper_language::NextWhisperLanguage;
        use freely_mac_host::protocol::{LanguageSaveError, WhisperLanguage};
        use gpui::WindowId;

        let mut state = NextWhisperLanguage::default();
        let window = WindowId::from(0x100000001u64);
        let mut draft = Some("en".into());
        let selected = WhisperLanguage::Russian;
        let initial = state.control(window, "en", selected).unwrap();
        let request = state.begin(initial, "en").unwrap();
        assert!(state.finish(request, Err(LanguageSaveError::Busy), &mut draft));
        let current = state.control(window, "en", selected).unwrap();
        let action = |control| {
            Some(Press::Settings(SettingsControl::ChooseNextWhisperLanguage(
                control,
            )))
        };
        assert!(replace_action_view(action(initial), action(current)));
        assert!(!replace_action_view(action(current), action(current)));
    }
}
