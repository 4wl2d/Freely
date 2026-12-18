//! One row per persistent AppKit accessibility element. Keep the existing
//! identifiers stable for VoiceOver and the native acceptance harness.
use freely_mac_host::protocol::MeetingQuickAction;

enum Role {
    Button,
    Text,
}

// Every Target is used as an array index in both the GPUI frame and its
// AppKit projection. Generate the traversal order and size from the same
// rows so adding a control cannot silently shift its events onto a sibling.
macro_rules! targets {
    ($( $target:ident: $role:ident => $id:literal, )+) => {
        #[derive(Clone, Copy)]
        pub(crate) enum Target { $( $target, )+ }

        pub(super) const NODE_COUNT: usize = [$($id),+].len();

        impl Target {
            pub(super) const ALL: [Self; NODE_COUNT] = [$(Self::$target),+];

            pub(crate) fn identifier(self) -> &'static str {
                match self { $( Self::$target => $id, )+ }
            }

            pub(super) fn is_text(self) -> bool {
                let role = match self { $( Self::$target => Role::$role, )+ };
                matches!(role, Role::Text)
            }
        }
    };
}

targets! {
    Status: Text => "freely-meeting-status",
    CapturePrivacy: Button => "freely-capture-privacy",
    CaptureNotice: Text => "freely-capture-notice",
    OpenActions: Button => "freely-open-actions",
    Hint: Button => "freely-quick-hint",
    Say: Button => "freely-quick-say",
    Clarify: Button => "freely-quick-clarify",
    Summary: Button => "freely-quick-summary",
    Answer: Text => "freely-meeting-answer",
    AnswerStatus: Text => "freely-meeting-answer-status",
    MeetingError: Text => "freely-meeting-error",
    Transcript: Text => "freely-meeting-transcript",
    AnswerTab: Button => "freely-meeting-answer-tab",
    TranscriptTab: Button => "freely-meeting-transcript-tab",
    JumpToLatest: Button => "freely-transcript-jump-to-latest",
    CopySelection: Button => "freely-copy-selection",
    ActionSelection: Text => "freely-action-selection",
    ActionFilter: Text => "freely-action-filter",
    FocusQuestion: Button => "freely-focus-question",
    SubmitDraft: Button => "freely-submit-question",
    EnableShortcuts: Button => "freely-enable-shortcuts",
    StopAnswer: Button => "freely-answer-stop",
    RetryAnswer: Button => "freely-answer-retry",
    CopyAnswer: Button => "freely-answer-copy",
    FreezeAnswer: Button => "freely-answer-freeze",
    UnfreezeAnswer: Button => "freely-answer-unfreeze",
    DetailedAnswer: Button => "freely-answer-detailed",
    ClearAnswer: Button => "freely-answer-clear",
    WelcomeTitle: Text => "freely-welcome-title",
    WelcomeCapture: Text => "freely-welcome-capture",
    WelcomeData: Text => "freely-welcome-data",
    WelcomeLocal: Button => "freely-welcome-local",
    WelcomeAudioNext: Button => "freely-welcome-audio-next",
    WelcomeModels: Button => "freely-welcome-models",
    WelcomeCloud: Button => "freely-welcome-cloud",
    WelcomeSpeechNext: Button => "freely-welcome-speech-next",
    WelcomeConnect: Button => "freely-welcome-connect",
    WelcomeChoices: Text => "freely-welcome-choices",
    WelcomeApiKey: Button => "freely-welcome-api-key",
    WelcomeChatGpt: Button => "freely-welcome-chatgpt",
    WelcomeGrokBuild: Button => "freely-welcome-grok-build",
    WelcomeLocalAi: Button => "freely-welcome-local-ai",
    WelcomeCustomServer: Button => "freely-welcome-custom-server",
    WelcomeBack: Button => "freely-welcome-back",
    WelcomeContinue: Button => "freely-welcome-continue",
    WelcomeTranscribe: Button => "freely-setup-transcription-only",
    WelcomeReviewAudio: Button => "freely-welcome-review-audio",
    WelcomeReviewSpeech: Button => "freely-welcome-review-speech",
    WelcomeCancel: Button => "freely-welcome-cancel",
    WelcomeEnglish: Button => "freely-welcome-english",
    WelcomeRussian: Button => "freely-welcome-russian",
    StartPrepared: Button => "freely-preparation-start",
    PreparationStatus: Text => "freely-preparation-status",
    SpeechConsent: Text => "freely-speech-consent",
    SpeechAllow: Button => "freely-speech-confirm-start",
    SpeechCancel: Button => "freely-speech-cancel-start",
    OpenAppearance: Button => "freely-open-appearance",
    CloseAppearance: Button => "freely-close-appearance",
    TextSize100: Button => "freely-text-size-100",
    TextSize125: Button => "freely-text-size-125",
    TextSize150: Button => "freely-text-size-150",
    TextSize175: Button => "freely-text-size-175",
    TextSize200: Button => "freely-text-size-200",
    MeetingTimer: Text => "freely-meeting-timer",
    MeetingSources: Text => "freely-meeting-sources",
    MeetingCollapse: Button => "freely-meeting-collapse",
    MeetingExpand: Button => "freely-meeting-expand",
    MeetingEnd: Button => "freely-meeting-end",
    UnlockPosition: Button => "freely-unlock-position",
    MeetingHide: Button => "freely-meeting-hide",
    MeetingSharingPrivacy: Button => "freely-meeting-sharing-privacy",
    ScreenRecipient: Text => "freely-screen-recipient",
    ScreenSelection: Text => "freely-screen-selection",
    ScreenNotice: Text => "freely-screen-notice",
    PresentationState: Text => "freely-presentation-state",
    PresentationNotice: Text => "freely-presentation-notice",
    PresentationInstructions: Text => "freely-presentation-instructions",
    HintSetting: Text => "freely-hint-shortcut-current",
    OpacitySetting: Text => "freely-panel-opacity-current",
    HintChoice0: Button => "freely-hint-shortcut-0",
    HintChoice1: Button => "freely-hint-shortcut-1",
    HintChoice2: Button => "freely-hint-shortcut-2",
    HintChoice3: Button => "freely-hint-shortcut-3",
    HintChoice4: Button => "freely-hint-shortcut-4",
    OpacityChoice0: Button => "freely-panel-opacity-0",
    OpacityChoice1: Button => "freely-panel-opacity-1",
    OpacityChoice2: Button => "freely-panel-opacity-2",
    SettingsInterface: Button => "freely-settings-interface",
    SettingsPrivacy: Button => "freely-settings-privacy",
    SettingsDiagnostics: Button => "freely-settings-diagnostics",
    SettingsHideForSharing: Button => "freely-settings-hide-for-sharing",
    SettingsTestPrivacyRecovery: Button => "freely-settings-test-sharing-recovery",
    SettingsEnablePrivacyRecovery: Button => "freely-settings-enable-sharing-recovery",
    SettingsPrivacyStatus: Text => "freely-settings-privacy-status",
    DiagnosticsSave: Button => "freely-save-diagnostics",
    DiagnosticsStatus: Text => "freely-diagnostics-status",
    SettingsSoundAndSpeech: Button => "freely-settings-sound-and-speech",
    SettingsRefreshSpeechSources: Button => "freely-settings-refresh-speech-sources",
    SettingsConfigureCloudSpeech: Button => "freely-settings-configure-cloud-speech",
    SettingsSpeechLanguageAuto: Button => "freely-speech-language-auto",
    SettingsSpeechLanguageEnglish: Button => "freely-speech-language-en",
    SettingsSpeechLanguageRussian: Button => "freely-speech-language-ru",
    SettingsContextAndInstructions: Button => "freely-settings-context-and-instructions",
    ContextOpen: Button => "freely-context-open",
    ProfilesOpen: Button => "freely-profiles-open",
    ProfilePrevious: Button => "freely-profile-previous",
    ProfileNext: Button => "freely-profile-next",
    ProfileNew: Button => "freely-profile-new",
    ProfileNone: Button => "freely-profile-none",
    ProfilePreviousField: Button => "freely-profile-previous-field",
    ProfileNextField: Button => "freely-profile-next-field",
    ProfileImport: Button => "freely-profile-import",
    ProfileDelete: Button => "freely-profile-delete",
    ProfileConfirm: Button => "freely-profile-confirm",
    ProfileCancelDelete: Button => "freely-profile-cancel-delete",
    ProfileSave: Button => "freely-profile-save",
    ProfileClose: Button => "freely-profile-close",
    AnswerOptionsStatus: Text => "freely-answer-options-status",
    AnswerOptionStyle: Button => "freely-answer-option-style",
    AnswerOptionLowerRate: Button => "freely-answer-option-lower-rate",
    AnswerOptionRaiseRate: Button => "freely-answer-option-raise-rate",
    AnswerOptionEnableAutomatic: Button => "freely-answer-option-enable-automatic",
    AnswerOptionDisableAutomatic: Button => "freely-answer-option-disable-automatic",
    AnswerOptionEnableMicrophone: Button => "freely-answer-option-enable-microphone",
    AnswerOptionDisableMicrophone: Button => "freely-answer-option-disable-microphone",
    AnswerOptionEnableSpeculation: Button => "freely-answer-option-enable-speculation",
    AnswerOptionDisableSpeculation: Button => "freely-answer-option-disable-speculation",
    AnswerOptionLowerNormal: Button => "freely-answer-option-lower-normal",
    AnswerOptionRaiseNormal: Button => "freely-answer-option-raise-normal",
    AnswerOptionLowerDetailed: Button => "freely-answer-option-lower-detailed",
    AnswerOptionRaiseDetailed: Button => "freely-answer-option-raise-detailed",
    AnswerOptionReasoning: Button => "freely-answer-option-reasoning",
    ContextGeneral: Button => "freely-context-general",
    ContextWorkMeeting: Button => "freely-context-work-meeting",
    ContextInterview: Button => "freely-context-interview",
    ContextLanguageLearning: Button => "freely-context-language-learning",
    ContextFocus: Button => "freely-context-focus-instructions",
    ContextSave: Button => "freely-context-save",
    ContextRestore: Button => "freely-context-restore",
    ContextBack: Button => "freely-context-back",
    ContextStatus: Text => "freely-context-status",
    SettingsAnswerModels: Button => "freely-settings-answer-models",
    SettingsAnswerStatus: Text => "freely-settings-answer-status",
    SettingsLocalAnswerSummary: Text => "freely-settings-local-answer-summary",
    SettingsLocalAnswerOpen: Button => "freely-settings-local-answer-open",
    SettingsApiAnswerSummary: Text => "freely-settings-api-answer-summary",
    SettingsApiAnswerOpen: Button => "freely-settings-api-answer-open",
    ApiSavedModel: Text => "freely-api-saved-model",
    ApiDisclosure: Text => "freely-api-disclosure",
    ApiImageTest: Button => "freely-api-test-image",
    ApiImageStatus: Text => "freely-api-image-status",
    ApiProbeStatus: Text => "freely-api-probe-status",
    LocalAnswerStatus: Text => "freely-local-status",
    LocalAnswerDisclosure: Text => "freely-local-disclosure",
    LocalAnswerSaved: Text => "freely-local-saved-model",
    CustomAnswerStatus: Text => "freely-custom-status",
    CustomAnswerDisclosure: Text => "freely-custom-disclosure",
    CustomAnswerReview: Text => "freely-custom-review",
    SettingsCustomAnswerSummary: Text => "freely-settings-custom-answer-summary",
    SettingsCustomAnswerOpen: Button => "freely-settings-custom-answer-open",
    SettingsChatGptSummary: Text => "freely-settings-chatgpt-summary",
    SettingsChatGptOpen: Button => "freely-settings-chatgpt-open",
    ChatGptStatus: Text => "freely-chatgpt-status",
    ChatGptDisclosure: Text => "freely-chatgpt-disclosure",
    SettingsGrokBuildSummary: Text => "freely-settings-grok-build-summary",
    SettingsGrokBuildOpen: Button => "freely-settings-grok-build-open",
    EndPrompt: Text => "freely-end-prompt",
    EndSummary: Text => "freely-end-summary",
    EndStatus: Text => "freely-end-status",
    EndSaveTranscriptText: Button => "freely-end-transcript-text",
    EndSaveTranscriptMarkdown: Button => "freely-end-transcript-markdown",
    EndSaveSummaryText: Button => "freely-end-summary-text",
    EndSaveSummaryMarkdown: Button => "freely-end-summary-markdown",
    EndWithoutSaving: Button => "freely-end-without-saving",
    EndCancel: Button => "freely-end-cancel",
    LocalSpeechModelStatus: Text => "freely-local-speech-model-status",
    LocalSpeechModelControl: Button => "freely-local-speech-model-control",
    SettingsAnswerLanguageStatus: Text => "freely-settings-answer-language-status",
    SettingsAnswerLanguageEnglish: Button => "freely-settings-answer-language-en",
    SettingsAnswerLanguageRussian: Button => "freely-settings-answer-language-ru",
    MeetingNextAnswerLanguage: Button => "freely-meeting-next-answer-language",
    SettingsSpeechLanguageStatus: Text => "freely-settings-speech-language-status",
    MeetingPause: Button => "freely-meeting-pause",
    MeetingResume: Button => "freely-meeting-resume",
    MicrophonePause: Button => "freely-meeting-pause-microphone",
    MicrophoneResume: Button => "freely-meeting-resume-microphone",
    SystemAudioPause: Button => "freely-meeting-pause-system-audio",
    SystemAudioResume: Button => "freely-meeting-resume-system-audio",
    MeetingStopCloudAudio: Button => "freely-meeting-stop-cloud-audio",
    MeetingRetryMicrophone: Button => "freely-meeting-retry-microphone",
    MeetingRetrySystemAudio: Button => "freely-meeting-retry-system-audio",
}

impl Target {
    pub(super) fn action(self) -> Option<MeetingQuickAction> {
        match self {
            Self::Hint => Some(MeetingQuickAction::Hint),
            Self::Say => Some(MeetingQuickAction::Say),
            Self::Clarify => Some(MeetingQuickAction::Clarify),
            Self::Summary => Some(MeetingQuickAction::Summary),
            _ => None,
        }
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

#[test]
fn every_marker_has_a_unique_identifier_in_the_projection() {
    let mut ids = std::collections::HashSet::new();
    for (slot, target) in Target::ALL.into_iter().enumerate() {
        assert_eq!(slot, target as usize);
        assert!(
            ids.insert(target.identifier()),
            "duplicate accessibility identifier {}",
            target.identifier()
        );
    }
}
