//! One row per persistent AppKit accessibility element. Keep the existing
//! identifiers stable for VoiceOver and the native acceptance harness.
use super::announcements::Urgency;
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
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    // The meeting reads as it looks: the header, the composer, messages,
    // the Answer and Transcript tabs with the quick asks beside them, the
    // answer or the transcript, then the footer. The compact strip and the
    // setup pages use the same header rows first.
    Status: Text => "freely-meeting-status",
    MeetingTimer: Text => "freely-meeting-timer",
    CapturePrivacy: Button => "freely-capture-privacy",
    CaptureNotice: Text => "freely-capture-notice",
    OpenAppearance: Button => "freely-open-appearance",
    OpenActions: Button => "freely-open-actions",
    MeetingCollapse: Button => "freely-meeting-collapse",
    MeetingExpand: Button => "freely-meeting-expand",
    UnlockPosition: Button => "freely-unlock-position",
    MeetingHide: Button => "freely-meeting-hide",
    FocusQuestion: Button => "freely-focus-question",
    SubmitDraft: Button => "freely-submit-question",
    Hint: Button => "freely-quick-hint",
    // The composer's one button asks, hints or stops. While a new question
    // is being typed, Stop moves beside the answer.
    StopAnswer: Button => "freely-answer-stop",
    // Panel messages open the messages column under the composer, and on
    // Prepare they open the page above the setup guide.
    Notices: Text => "freely-notices",
    // The "Stop sending audio" question, the first item
    // of the messages column, above any error. It is announced when it
    // appears, before its two buttons.
    StopCloudQuestion: Text => "freely-meeting-stop-cloud-question",
    // Its Stop button reads right after it.
    MeetingStopCloudAudio: Button => "freely-meeting-stop-cloud-audio",
    MeetingError: Text => "freely-meeting-error",
    // A message about the meeting that is not an error,
    // such as a pause for sleep or a request that has to wait.
    MeetingMessage: Text => "freely-meeting-message",
    // Retry stands in the message about its source.
    MeetingRetryMicrophone: Button => "freely-meeting-retry-microphone",
    MeetingRetrySystemAudio: Button => "freely-meeting-retry-system-audio",
    AnswerTab: Button => "freely-meeting-answer-tab",
    TranscriptTab: Button => "freely-meeting-transcript-tab",
    Say: Button => "freely-quick-say",
    Clarify: Button => "freely-quick-clarify",
    Summary: Button => "freely-quick-summary",
    AskScreen: Button => "freely-meeting-ask-screen",
    AnswerQuestion: Text => "freely-answer-question",
    CopyAnswer: Button => "freely-answer-copy",
    FreezeAnswer: Button => "freely-answer-freeze",
    UnfreezeAnswer: Button => "freely-answer-unfreeze",
    // The icon beside the question. The same words under the answer keep
    // the first identifier.
    MoreDetail: Button => "freely-answer-more-detail",
    ClearAnswer: Button => "freely-answer-clear",
    AnswerStatus: Text => "freely-meeting-answer-status",
    // A failed answer's status line, apart from the
    // messages' error so both can be read in one frame. Answer status on
    // the same line already announces the words.
    AnswerFailure: Text => "freely-meeting-answer-failure",
    RetryAnswer: Button => "freely-answer-retry",
    CheckConnection: Button => "freely-answer-check-connection",
    Answer: Text => "freely-meeting-answer",
    ReadOn: Button => "freely-answer-read-on",
    // The words under a pinned answer. The pin itself does the same.
    ShowNewAnswer: Button => "freely-answer-show-new",
    RequestUpdate: Button => "freely-answer-request-update",
    DetailedAnswer: Button => "freely-answer-detailed",
    FollowUp: Button => "freely-answer-follow-up",
    // The newest words of the call under an answer. They open the
    // transcript.
    LiveLine: Button => "freely-meeting-live-line",
    Transcript: Text => "freely-meeting-transcript",
    AnswerThis: Button => "freely-transcript-answer-this",
    CopySelection: Button => "freely-copy-selection",
    JumpToLatest: Button => "freely-transcript-jump-to-latest",
    CompactLatest: Text => "freely-compact-latest",
    MeetingPause: Button => "freely-meeting-pause",
    MeetingResume: Button => "freely-meeting-resume",
    MicrophonePause: Button => "freely-meeting-pause-microphone",
    MicrophoneResume: Button => "freely-meeting-resume-microphone",
    SystemAudioPause: Button => "freely-meeting-pause-system-audio",
    SystemAudioResume: Button => "freely-meeting-resume-system-audio",
    MeetingSources: Text => "freely-meeting-sources",
    CloudSpeech: Button => "freely-meeting-cloud-speech",
    MeetingEnd: Button => "freely-meeting-end",
    // The Actions sheet reads its search before the selected row.
    ActionFilter: Text => "freely-action-filter",
    ActionSelection: Text => "freely-action-selection",
    ActionDismiss: Button => "freely-action-dismiss",
    // The setup guide reads in visual order: the language choice of the
    // first page, the page's text, its choices and links, the place in
    // setup on the waterline, then the water from Back to the primary.
    WelcomeEnglish: Button => "freely-welcome-english",
    WelcomeRussian: Button => "freely-welcome-russian",
    WelcomeTitle: Text => "freely-welcome-title",
    WelcomeCapture: Text => "freely-welcome-capture",
    WelcomeChoices: Text => "freely-welcome-choices",
    // Setup notices inside the rows they are about.
    BroadAudioNotice: Text => "freely-broad-audio-notice",
    SetupSpeechLanguageStatus: Text => "freely-setup-speech-language-status",
    WelcomeData: Text => "freely-welcome-data",
    WelcomeModels: Button => "freely-welcome-models",
    WelcomeCloud: Button => "freely-welcome-cloud",
    WelcomeChatGpt: Button => "freely-welcome-chatgpt",
    WelcomeApiKey: Button => "freely-welcome-api-key",
    WelcomeGrokBuild: Button => "freely-welcome-grok-build",
    WelcomeLocalAi: Button => "freely-welcome-local-ai",
    WelcomeCustomServer: Button => "freely-welcome-custom-server",
    WelcomeConnect: Button => "freely-welcome-connect",
    WelcomeReviewAudio: Button => "freely-welcome-review-audio",
    WelcomeReviewSpeech: Button => "freely-welcome-review-speech",
    WelcomeReviewAnswers: Button => "freely-welcome-review-answers",
    WelcomeReviewNotes: Button => "freely-welcome-review-notes",
    SetupProgress: Text => "freely-setup-progress",
    // Welcome's menu bar line with the show-or-hide
    // keys and whether they work now (in use, unavailable or off). It
    // stands in the water, before the primary.
    WelcomeToggleShortcut: Text => "freely-welcome-toggle-shortcut",
    WelcomeBack: Button => "freely-welcome-back",
    WelcomeCancel: Button => "freely-welcome-cancel",
    // Why Start or the next step waits, beside the button it is about.
    PreparationStatus: Text => "freely-preparation-status",
    WelcomeTranscribe: Button => "freely-setup-transcription-only",
    WelcomeLocal: Button => "freely-welcome-local",
    WelcomeAudioNext: Button => "freely-welcome-audio-next",
    WelcomeSpeechNext: Button => "freely-welcome-speech-next",
    WelcomeContinue: Button => "freely-welcome-continue",
    StartPrepared: Button => "freely-preparation-start",
    SpeechConsent: Text => "freely-speech-consent",
    // The consent sheet draws Cancel before Allow.
    SpeechCancel: Button => "freely-speech-cancel-start",
    SpeechAllow: Button => "freely-speech-confirm-start",
    MeetingSharingPrivacy: Button => "freely-meeting-sharing-privacy",
    ScreenRecipient: Text => "freely-screen-recipient",
    ScreenSelection: Text => "freely-screen-selection",
    ScreenNotice: Text => "freely-screen-notice",
    PresentationState: Text => "freely-presentation-state",
    PresentationNotice: Text => "freely-presentation-notice",
    PresentationInstructions: Text => "freely-presentation-instructions",
    // The Settings window reads in visual order: the section tabs in
    // section order, then each page from top to bottom, then the footer.
    SettingsInterface: Button => "freely-settings-interface",
    SettingsSoundAndSpeech: Button => "freely-settings-sound-and-speech",
    SettingsAnswerModels: Button => "freely-settings-answer-models",
    SettingsContextAndInstructions: Button => "freely-settings-context-and-instructions",
    SettingsPrivacy: Button => "freely-settings-privacy",
    SettingsDiagnostics: Button => "freely-settings-diagnostics",
    SettingsAbout: Button => "freely-settings-about",
    // General.
    InterfaceLanguageEnglish: Button => "freely-interface-language-en",
    InterfaceLanguageRussian: Button => "freely-interface-language-ru",
    TextSize100: Button => "freely-text-size-100",
    TextSize125: Button => "freely-text-size-125",
    TextSize150: Button => "freely-text-size-150",
    TextSize175: Button => "freely-text-size-175",
    TextSize200: Button => "freely-text-size-200",
    SettingsTextSizeStatus: Text => "freely-text-size-status",
    OpacitySetting: Text => "freely-panel-opacity-current",
    OpacityChoice0: Button => "freely-panel-opacity-0",
    OpacityChoice1: Button => "freely-panel-opacity-1",
    OpacityChoice2: Button => "freely-panel-opacity-2",
    SettingsPositionLock: Button => "freely-settings-position-lock",
    // The show-or-hide shortcut's keys and whether they
    // work now (in use, unavailable or off). The Settings row opens the
    // shortcuts group, before the Hint row.
    ToggleShortcutSetting: Text => "freely-toggle-shortcut-current",
    // The Actions row between them, its keys and where
    // they work.
    ActionsShortcutSetting: Text => "freely-actions-shortcut",
    HintSetting: Text => "freely-hint-shortcut-current",
    HintChoice0: Button => "freely-hint-shortcut-0",
    HintChoice1: Button => "freely-hint-shortcut-1",
    HintChoice2: Button => "freely-hint-shortcut-2",
    HintChoice3: Button => "freely-hint-shortcut-3",
    HintChoice4: Button => "freely-hint-shortcut-4",
    // The extra shortcuts are turned on right under the Hint keys that
    // need them, before the display-sharing group.
    SettingsEnableShortcuts: Button => "freely-settings-enable-shortcuts",
    SettingsShortcutsStatus: Text => "freely-settings-shortcuts-status",
    // The two display-sharing rows under the Hint keys.
    UnlockShortcutSetting: Text => "freely-unlock-shortcut-current",
    ShowShortcutSetting: Text => "freely-show-shortcut-current",
    // AI answers: the connection in use, the other ways and Disconnect,
    // then the options.
    SettingsAnswerStatus: Text => "freely-settings-answer-status",
    SettingsAnswerInUse: Text => "freely-settings-answer-in-use",
    SettingsAnswerChange: Button => "freely-settings-answer-change",
    SettingsMoreConnections: Button => "freely-settings-more-connections",
    SettingsChatGptSummary: Text => "freely-settings-chatgpt-summary",
    SettingsChatGptOpen: Button => "freely-settings-chatgpt-open",
    SettingsApiAnswerSummary: Text => "freely-settings-api-answer-summary",
    SettingsApiAnswerOpen: Button => "freely-settings-api-answer-open",
    SettingsGrokBuildSummary: Text => "freely-settings-grok-build-summary",
    SettingsGrokBuildOpen: Button => "freely-settings-grok-build-open",
    SettingsLocalAnswerSummary: Text => "freely-settings-local-answer-summary",
    SettingsLocalAnswerOpen: Button => "freely-settings-local-answer-open",
    SettingsCustomAnswerSummary: Text => "freely-settings-custom-answer-summary",
    SettingsCustomAnswerOpen: Button => "freely-settings-custom-answer-open",
    SettingsAnswerDisconnect: Button => "freely-settings-answer-disconnect",
    SettingsAnswerDisconnectQuestion: Text => "freely-settings-answer-disconnect-question",
    SettingsAnswerConfirmDisconnect: Button => "freely-settings-answer-confirm-disconnect",
    SettingsAnswerCancelDisconnect: Button => "freely-settings-answer-cancel-disconnect",
    AnswerOptionsStatus: Text => "freely-answer-options-status",
    SettingsReloadAnswerOptions: Button => "freely-settings-reload-answer-options",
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
    // The answer language ends AI answers and opens the next meeting's
    // languages.
    SettingsAnswerLanguageEnglish: Button => "freely-settings-answer-language-en",
    SettingsAnswerLanguageRussian: Button => "freely-settings-answer-language-ru",
    SettingsAnswerLanguageStatus: Text => "freely-settings-answer-language-status",
    // Sound: the sources, then speech with its language, which the next
    // meeting's languages show too.
    SettingsRefreshSpeechSources: Button => "freely-settings-refresh-speech-sources",
    SettingsSpeechLanguageAuto: Button => "freely-speech-language-auto",
    SettingsSpeechLanguageEnglish: Button => "freely-speech-language-en",
    SettingsSpeechLanguageRussian: Button => "freely-speech-language-ru",
    SettingsSpeechLanguageStatus: Text => "freely-settings-speech-language-status",
    LocalSpeechModelStatus: Text => "freely-local-speech-model-status",
    LocalSpeechModelControl: Button => "freely-local-speech-model-control",
    SettingsConfigureCloudSpeech: Button => "freely-settings-configure-cloud-speech",
    // Instructions.
    SettingsContextEmpty: Text => "freely-settings-context-empty",
    SettingsReloadContext: Button => "freely-settings-reload-context",
    ContextStatus: Text => "freely-context-status",
    // Privacy.
    SettingsCapturePrivacy: Button => "freely-settings-capture-privacy",
    SettingsCaptureNotice: Text => "freely-settings-capture-notice",
    SettingsPrivacyStatus: Text => "freely-settings-privacy-status",
    SettingsEnablePrivacyRecovery: Button => "freely-settings-enable-sharing-recovery",
    SettingsTestPrivacyRecovery: Button => "freely-settings-test-sharing-recovery",
    SettingsCancelPrivacyTest: Button => "freely-settings-cancel-sharing-test",
    SettingsHideForSharing: Button => "freely-settings-hide-for-sharing",
    // Diagnostics.
    SettingsDiagnosticsContents: Text => "freely-settings-diagnostics-contents",
    DiagnosticsSave: Button => "freely-save-diagnostics",
    DiagnosticsStatus: Text => "freely-diagnostics-status",
    // About.
    AboutVersion: Text => "freely-about-version",
    UpdateStatus: Text => "freely-update-status",
    CheckUpdates: Button => "freely-check-updates",
    OpenReleases: Button => "freely-open-releases",
    // The footer: the question about the editor, or why Settings waits.
    SettingsLeaveStatus: Text => "freely-settings-leave-status",
    SettingsSaveChanges: Button => "freely-settings-save-changes",
    SettingsDiscardChanges: Button => "freely-settings-discard-changes",
    SettingsKeepEditing: Button => "freely-settings-keep-editing",
    // Done closes Settings from the footer of every section, after the page
    // and the question above it. The identifier is kept from the General
    // page's former Done. The button is published as a choice under this
    // identifier, so it reads after the page's own choices too; this row is
    // never sampled (see Target::published_as_choice) and stays so later
    // indices keep.
    CloseAppearance: Button => "freely-close-appearance",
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
    ChatGptSavedModel: Text => "freely-chatgpt-saved-model",
    ChatGptPlan: Text => "freely-chatgpt-plan",
    ChatGptStatus: Text => "freely-chatgpt-status",
    ChatGptDisclosure: Text => "freely-chatgpt-disclosure",
    GrokBuildSaved: Text => "freely-grok-build-saved",
    GrokBuildStatus: Text => "freely-grok-build-status",
    CloudSpeechKeyCheck: Text => "freely-speech-key-check",
    CloudSpeechStatus: Text => "freely-speech-status",
    // An editor's inline question, such as Disconnect. One editor shows at
    // a time, so the node is shared.
    EditorQuestion: Text => "freely-editor-question",
    EndPrompt: Text => "freely-end-prompt",
    EndKeepTranscript: Button => "freely-end-keep-transcript",
    EndKeepSummary: Button => "freely-end-keep-summary",
    EndSummary: Text => "freely-end-summary",
    EndGenerateSummary: Button => "freely-end-generate-summary",
    EndKeepNothing: Button => "freely-end-keep-nothing",
    EndFormatMarkdown: Button => "freely-end-format-markdown",
    EndFormatText: Button => "freely-end-format-text",
    // Where the file goes and what is deleted, the last line of the page.
    EndConsequence: Text => "freely-end-consequence",
    EndStatus: Text => "freely-end-status",
    // The sheet footer reads Keep meeting running, then the outcome.
    EndCancel: Button => "freely-end-cancel",
    EndSaveTranscriptText: Button => "freely-end-transcript-text",
    EndSaveTranscriptMarkdown: Button => "freely-end-transcript-markdown",
    EndSaveSummaryText: Button => "freely-end-summary-text",
    EndSaveSummaryMarkdown: Button => "freely-end-summary-markdown",
    EndWithoutSaving: Button => "freely-end-without-saving",
    EndReceipt: Text => "freely-end-receipt",
    EndShowSaved: Button => "freely-end-show-saved",
    EndDismissSaved: Button => "freely-end-dismiss-saved",
    MeetingNextAnswerLanguage: Button => "freely-meeting-next-answer-language",
}

impl Target {
    /// A row kept for its identifier whose control is published as a
    /// choice instead, because every choice reads after every fixed node
    /// and the control must read after choices painted above it. Sampling
    /// the row would publish the identifier twice.
    pub(super) fn published_as_choice(self) -> bool {
        matches!(self, Self::CloseAppearance)
    }

    /// Text that VoiceOver reads as soon as it appears, not only when its
    /// words change: a question, an error or the outcome of an action, which
    /// appears while the focus stays where it was. An error interrupts.
    ///
    /// Text that belongs to its page from the start stays out: the header,
    /// status lines that are always painted, saved models, disclosures and
    /// standing notes such as the recording warning, which the privacy
    /// button reads as its help. So does the answer's own status, or every
    /// automatic answer would speak.
    pub(super) fn announces_on_appearance(self) -> Option<Urgency> {
        match self {
            Self::MeetingError | Self::AnswerFailure => Some(Urgency::Assertive),
            // Questions that wait for an answer.
            Self::StopCloudQuestion
            | Self::SpeechConsent
            | Self::CustomAnswerReview
            | Self::EditorQuestion
            | Self::SettingsAnswerDisconnectQuestion
            | Self::SettingsLeaveStatus
            | Self::EndPrompt
            // Panel messages, and what became of the meeting.
            | Self::Notices
            | Self::MeetingMessage
            | Self::EndStatus
            | Self::EndReceipt
            | Self::BroadAudioNotice
            | Self::ScreenNotice
            | Self::PresentationNotice
            // The progress and the outcome of a save or a connection test.
            | Self::SetupSpeechLanguageStatus
            | Self::SettingsTextSizeStatus
            | Self::SettingsShortcutsStatus
            | Self::ContextStatus
            | Self::DiagnosticsStatus
            | Self::ApiProbeStatus
            | Self::LocalAnswerStatus
            | Self::CustomAnswerStatus
            | Self::ChatGptStatus
            | Self::GrokBuildStatus
            | Self::CloudSpeechStatus => Some(Urgency::Polite),
            _ => None,
        }
    }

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

#[test]
fn the_meeting_reads_in_its_visual_order() {
    use Target::*;
    let order = [
        Status,
        MeetingTimer,
        CapturePrivacy,
        CaptureNotice,
        OpenActions,
        MeetingCollapse,
        UnlockPosition,
        MeetingHide,
        FocusQuestion,
        SubmitDraft,
        Hint,
        StopAnswer,
        Notices,
        StopCloudQuestion,
        MeetingStopCloudAudio,
        MeetingError,
        MeetingMessage,
        MeetingRetryMicrophone,
        MeetingRetrySystemAudio,
        AnswerTab,
        TranscriptTab,
        Say,
        Clarify,
        Summary,
        AskScreen,
        AnswerQuestion,
        CopyAnswer,
        FreezeAnswer,
        MoreDetail,
        AnswerStatus,
        AnswerFailure,
        RetryAnswer,
        CheckConnection,
        Answer,
        ReadOn,
        ShowNewAnswer,
        RequestUpdate,
        DetailedAnswer,
        FollowUp,
        LiveLine,
        Transcript,
        AnswerThis,
        CopySelection,
        JumpToLatest,
        MeetingPause,
        MicrophonePause,
        SystemAudioPause,
        MeetingSources,
        CloudSpeech,
        MeetingEnd,
        ActionFilter,
        ActionSelection,
        ActionDismiss,
        WelcomeTitle,
        SetupProgress,
    ];
    // A setup page: the header, then the messages that open the page, then
    // the guide from its headline down to the water.
    let setup = [
        Status,
        CapturePrivacy,
        OpenAppearance,
        OpenActions,
        MeetingHide,
        Notices,
        WelcomeTitle,
        WelcomeChoices,
        WelcomeReviewAudio,
        SetupProgress,
        WelcomeBack,
        WelcomeContinue,
    ];
    // The end of a meeting: what is kept and in which form, what that means
    // for the rest, and the two ways on in the water.
    let end = [
        EndPrompt,
        EndKeepTranscript,
        EndKeepSummary,
        EndKeepNothing,
        EndFormatText,
        EndConsequence,
        EndStatus,
        EndCancel,
        EndSaveTranscriptText,
        EndWithoutSaving,
    ];
    // Welcome: the language choice, the page text, then the water with the
    // menu bar line and its show-or-hide keys before the primary.
    let welcome = [
        WelcomeEnglish,
        WelcomeRussian,
        WelcomeTitle,
        WelcomeCapture,
        WelcomeData,
        SetupProgress,
        WelcomeToggleShortcut,
        WelcomeLocal,
    ];
    for pair in order
        .windows(2)
        .chain(setup.windows(2))
        .chain(end.windows(2))
        .chain(welcome.windows(2))
    {
        assert!(
            (pair[0] as usize) < (pair[1] as usize),
            "{} must come before {}",
            pair[0].identifier(),
            pair[1].identifier()
        );
    }
}

#[test]
fn the_stop_cloud_audio_question_is_announced_before_its_buttons() {
    use Target::*;
    assert!(StopCloudQuestion.is_text());
    assert_eq!(
        StopCloudQuestion.announces_on_appearance(),
        Some(Urgency::Polite)
    );
    // It opens the messages column under the panel's notices, above any
    // meeting error. The Stop button is the next node after the question.
    assert!((Notices as usize) < (StopCloudQuestion as usize));
    assert_eq!(
        MeetingStopCloudAudio as usize,
        StopCloudQuestion as usize + 1
    );
    assert!((MeetingStopCloudAudio as usize) < (MeetingError as usize));
}

#[test]
fn only_messages_that_appear_on_their_own_are_announced() {
    use Target::*;
    for (urgency, expected) in [
        (Urgency::Assertive, vec![MeetingError, AnswerFailure]),
        (
            Urgency::Polite,
            vec![
                Notices,
                StopCloudQuestion,
                MeetingMessage,
                BroadAudioNotice,
                SetupSpeechLanguageStatus,
                SpeechConsent,
                ScreenNotice,
                PresentationNotice,
                SettingsTextSizeStatus,
                SettingsShortcutsStatus,
                SettingsAnswerDisconnectQuestion,
                ContextStatus,
                DiagnosticsStatus,
                SettingsLeaveStatus,
                ApiProbeStatus,
                LocalAnswerStatus,
                CustomAnswerStatus,
                CustomAnswerReview,
                ChatGptStatus,
                GrokBuildStatus,
                CloudSpeechStatus,
                EditorQuestion,
                EndPrompt,
                EndStatus,
                EndReceipt,
            ],
        ),
    ] {
        let announced: Vec<_> = Target::ALL
            .into_iter()
            .filter(|target| target.announces_on_appearance() == Some(urgency))
            .collect();
        assert!(announced.iter().all(|target| target.is_text()));
        let ids = |targets: Vec<Target>| -> Vec<_> {
            targets.into_iter().map(Target::identifier).collect()
        };
        assert_eq!(ids(announced), ids(expected));
    }
}

#[test]
fn settings_targets_read_in_the_order_of_the_window() {
    use Target::*;
    let pages: [&[Target]; 7] = [
        // Section tabs in section order, then General top to bottom.
        &[
            SettingsInterface,
            SettingsSoundAndSpeech,
            SettingsAnswerModels,
            SettingsContextAndInstructions,
            SettingsPrivacy,
            SettingsDiagnostics,
            SettingsAbout,
            InterfaceLanguageEnglish,
            InterfaceLanguageRussian,
            TextSize100,
            TextSize200,
            SettingsTextSizeStatus,
            OpacitySetting,
            OpacityChoice0,
            OpacityChoice2,
            SettingsPositionLock,
            ToggleShortcutSetting,
            ActionsShortcutSetting,
            HintSetting,
            HintChoice0,
            HintChoice4,
            SettingsEnableShortcuts,
            UnlockShortcutSetting,
            ShowShortcutSetting,
        ],
        // AI answers: the connection in use, the other ways, Disconnect,
        // options, language.
        &[
            SettingsAnswerStatus,
            SettingsAnswerInUse,
            SettingsAnswerChange,
            SettingsMoreConnections,
            SettingsChatGptSummary,
            SettingsGrokBuildOpen,
            SettingsLocalAnswerOpen,
            SettingsAnswerDisconnect,
            SettingsAnswerConfirmDisconnect,
            SettingsAnswerCancelDisconnect,
            AnswerOptionsStatus,
            AnswerOptionStyle,
            AnswerOptionReasoning,
            SettingsAnswerLanguageEnglish,
            SettingsAnswerLanguageRussian,
            SettingsAnswerLanguageStatus,
        ],
        // The next meeting's languages: answers, then speech.
        &[
            SettingsAnswerLanguageStatus,
            SettingsSpeechLanguageAuto,
            SettingsSpeechLanguageStatus,
        ],
        // Sound and speech.
        &[
            SettingsRefreshSpeechSources,
            SettingsSpeechLanguageStatus,
            LocalSpeechModelStatus,
            LocalSpeechModelControl,
            SettingsConfigureCloudSpeech,
        ],
        // Privacy.
        &[
            SettingsCapturePrivacy,
            SettingsCaptureNotice,
            SettingsPrivacyStatus,
            SettingsTestPrivacyRecovery,
            SettingsCancelPrivacyTest,
            SettingsHideForSharing,
        ],
        // Diagnostics and About.
        &[
            SettingsDiagnosticsContents,
            DiagnosticsSave,
            DiagnosticsStatus,
            AboutVersion,
            UpdateStatus,
            CheckUpdates,
            OpenReleases,
        ],
        // The footer: the question, then Save before Discard. Done follows
        // as a choice, below.
        &[
            SettingsLeaveStatus,
            SettingsSaveChanges,
            SettingsDiscardChanges,
            SettingsKeepEditing,
        ],
    ];
    for page in pages {
        for pair in page.windows(2) {
            assert!(
                (pair[0] as usize) < (pair[1] as usize),
                "{} must be read before {}",
                pair[0].identifier(),
                pair[1].identifier()
            );
        }
    }
    // Every Settings page follows the tabs.
    assert!((SettingsAbout as usize) < (SettingsContextEmpty as usize));
    assert!((SettingsContextEmpty as usize) < (SettingsReloadContext as usize));
    // The show-or-hide line on Welcome is not part of Settings.
    assert!((WelcomeToggleShortcut as usize) < (SettingsInterface as usize));
}

#[test]
fn settings_done_reads_after_the_choices_of_every_settings_page() {
    use Target::*;
    // Every page paints choices of its own above the footer: the sources
    // and speech model on Sound and transcription, the answer options on
    // AI answers, the connection editors' rows. Choices read after every
    // fixed node, in paint order, so a fixed Done would read before them.
    // Done is published as the last choice the window paints, under the
    // identifier QA presses, and its fixed row is never sampled.
    assert!(CloseAppearance.published_as_choice());
    assert_eq!(CloseAppearance.identifier(), "freely-close-appearance");
    let published: Vec<_> = Target::ALL
        .into_iter()
        .filter(|target| target.published_as_choice())
        .map(Target::identifier)
        .collect();
    assert_eq!(published, ["freely-close-appearance"]);
    // The row keeps its place, so no later index moved.
    assert_eq!(CloseAppearance as usize, SettingsKeepEditing as usize + 1);
    assert_eq!(ApiSavedModel as usize, CloseAppearance as usize + 1);
}
