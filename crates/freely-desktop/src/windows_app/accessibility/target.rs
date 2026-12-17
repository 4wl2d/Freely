//! Fixed controls in UI Automation order. Generate the lookup table with the
//! enum so node indices cannot drift from the controls painted by GPUI.
use super::MeetingFile;
use crate::windows_app::settings_window::Section;
use accesskit::{NodeId, Role};
use freely_app::QuickAction;
use freely_core::AudioSource;
use freely_desktop::answer_actions::AnswerAction;
use freely_desktop::answer_preferences::Action as AnswerOption;
use freely_desktop::profiles::Action as ProfileAction;
use freely_desktop::windows_onboarding::Action as GuideAction;

// The low bits hold fixed targets followed by the painted choices. Changing the
// source list or its approvals invalidates retained UIA references even when
// the next control has exactly the same name.
pub(super) fn node_id(generation: u64, index: usize) -> NodeId {
    NodeId((generation << 32) | (index as u64 + 1))
}

macro_rules! targets {
    ($($target:ident),* $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(in crate::windows_app) enum Target { $($target),* }

        impl Target {
            pub(super) const ALL: &'static [Self] = &[$(Self::$target),*];
        }
    };
}

targets! {
    Status,
    PrivacyStatus,
    OpenActions,
    ActionsStatus,
    CompactElapsedTime,
    CompactMicrophone,
    CompactComputerAudio,
    Hint,
    FocusQuestion,
    Say,
    Clarify,
    Summary,
    Answer,
    StopAnswer,
    RetryAnswer,
    CopyAnswer,
    FreezeAnswer,
    ThawAnswer,
    DetailedAnswer,
    ClearAnswer,
    Transcript,
    SelectTranscript,
    SaveTranscript,
    JumpToLatest,
    OpenMeetingPreferences,
    CloseMeetingPreferences,
    OpenMeetingContext,
    NextAnswerLanguageStatus,
    NextAnswerLanguageEnglish,
    NextAnswerLanguageRussian,
    WelcomeIntro,
    WelcomeLanguage,
    WelcomeStart,
    GuideBack,
    ModelStatus,
    Language,
    VerifyModel,
    DownloadModel,
    RetryModel,
    CancelModel,
    ConnectAnswers,
    TestImage,
    AnswerProbeStatus,
    BackFromAnswers,
    AnswerModeStatus,
    UseTranscriptionOnly,
    UseSavedAnswerModel,
    StartMeeting,
    GuideConfirmAudio,
    GuideConfirmSpeech,
    GuideTranscriptionOnly,
    GuideUseAnswers,
    GuideMoreOptions,
    GuidePrivacy,
    GuideRefresh,
    GuideModelChoices,
    SpeechConsentDisclosure,
    CancelSpeechConsent,
    ConfirmSpeechConsent,
    OpenSettings,
    CloseSettings,
    SettingsAudio,
    WhisperLanguageStatus,
    WhisperLanguageAuto,
    WhisperLanguageEnglish,
    WhisperLanguageRussian,
    SettingsAnswers,
    SettingsContext,
    ProfilesOpen,
    ProfileStatus,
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
    SettingsInterface,
    OpenShortcuts,
    ShortcutStatus,
    CloseShortcuts,
    SaveShortcut,
    DisableShortcut,
    HintChoice0,
    HintChoice1,
    HintChoice2,
    HintChoice3,
    HintChoice4,
    HintChoice5,
    HintChoice6,
    HintChoice7,
    HintChoice8,
    HintChoice9,
    HintChoice10,
    HintChoice11,
    HintChoice12,
    OpacityLow,
    OpacityMedium,
    OpacityFull,
    OpacityStatus,
    SettingsPrivacy,
    SettingsDiagnostics,
    DiagnosticReportDisclosure,
    SaveDiagnosticReport,
    DiagnosticReportStatus,
    PrepareDisplayPrivacy,
    BeginDisplayPrivacy,
    CancelDisplayPrivacy,
    DisplayPrivacyDisclosure,
    EndWithoutSaving,
    ContinueMeeting,
    EndSaveTranscriptText,
    EndSaveTranscriptMarkdown,
    EndSaveSummaryText,
    EndSaveSummaryMarkdown,
    WindowFeedback,
    MicrophoneControl,
    ComputerAudioControl,
    ExpandMeeting,
    CollapseMeeting,
    OfferEndMeeting,
    PauseMeeting,
    ResumeMeeting,
    RevokeCloudSpeech,
    CloudSpeechStatus,
    ChooseLocalParakeet,
    ChooseLocalWhisperFast,
    ChooseLocalWhisperQuality,
}

impl Target {
    pub(in crate::windows_app) fn guide_action(self) -> Option<GuideAction> {
        Some(match self {
            Self::WelcomeStart => GuideAction::Begin,
            Self::GuideConfirmAudio => GuideAction::ConfirmAudio,
            Self::GuideConfirmSpeech => GuideAction::ConfirmSpeech,
            Self::GuideTranscriptionOnly => GuideAction::TranscriptionOnly,
            Self::GuideUseAnswers => GuideAction::UseAnswers,
            Self::GuideBack => GuideAction::Back,
            _ => return None,
        })
    }

    pub(super) fn role(self) -> Role {
        match self {
            Target::Status
            | Target::PrivacyStatus
            | Target::ActionsStatus
            | Target::ShortcutStatus
            | Target::OpacityStatus
            | Target::ModelStatus
            | Target::AnswerProbeStatus
            | Target::AnswerModeStatus
            | Target::WindowFeedback
            | Target::NextAnswerLanguageStatus
            | Target::WhisperLanguageStatus
            | Target::CloudSpeechStatus
            | Target::ProfileStatus
            | Target::AnswerOptionsStatus
            | Target::DiagnosticReportStatus => Role::Status,
            Target::CompactElapsedTime
            | Target::CompactMicrophone
            | Target::CompactComputerAudio
            | Target::Answer
            | Target::Transcript
            | Target::WelcomeIntro
            | Target::SpeechConsentDisclosure
            | Target::DiagnosticReportDisclosure
            | Target::DisplayPrivacyDisclosure => Role::Label,
            _ => Role::Button,
        }
    }

    pub(in crate::windows_app) fn next_answer_language(self) -> Option<&'static str> {
        match self {
            Self::NextAnswerLanguageEnglish => Some("English"),
            Self::NextAnswerLanguageRussian => Some("Russian"),
            _ => None,
        }
    }

    pub(super) fn source(self) -> Option<AudioSource> {
        match self {
            Self::MicrophoneControl => Some(AudioSource::LocalUser),
            Self::ComputerAudioControl => Some(AudioSource::SystemAudio),
            _ => None,
        }
    }

    pub(super) fn id(self, generation: u64) -> NodeId {
        node_id(generation, self as usize)
    }

    pub(in crate::windows_app) fn shortcut_target(index: usize) -> Option<Self> {
        Self::ALL[Self::HintChoice0 as usize..=Self::HintChoice12 as usize]
            .get(index)
            .copied()
    }

    pub(super) fn shortcut_index(self) -> Option<usize> {
        let index = (self as usize).checked_sub(Self::HintChoice0 as usize)?;
        (self as usize <= Self::HintChoice12 as usize).then_some(index)
    }

    pub(in crate::windows_app) const OPACITY_TARGETS: [Self; 3] =
        [Self::OpacityLow, Self::OpacityMedium, Self::OpacityFull];

    pub(super) fn opacity(self) -> Option<u8> {
        Self::OPACITY_TARGETS
            .into_iter()
            .zip(crate::windows_app::backdrop::OPACITIES)
            .find_map(|(target, percent)| (target == self).then_some(percent))
    }

    pub(in crate::windows_app) fn meeting_export(self) -> Option<(MeetingFile, bool)> {
        match self {
            Self::EndSaveTranscriptText => Some((MeetingFile::Transcript, false)),
            Self::EndSaveTranscriptMarkdown => Some((MeetingFile::Transcript, true)),
            Self::EndSaveSummaryText => Some((MeetingFile::Summary, false)),
            Self::EndSaveSummaryMarkdown => Some((MeetingFile::Summary, true)),
            _ => None,
        }
    }

    pub(in crate::windows_app) fn whisper_language(self) -> Option<&'static str> {
        match self {
            Self::WhisperLanguageAuto => Some("auto"),
            Self::WhisperLanguageEnglish => Some("en"),
            Self::WhisperLanguageRussian => Some("ru"),
            _ => None,
        }
    }
}

// Rendering maps an action to a button. UI Automation needs the inverse.
// The exhaustive match makes a newly introduced action a compile-time error
// until its corresponding accessible button has been chosen.
macro_rules! action_targets {
    ($action:ident, $lookup:ident, { $($variant:ident => $button:ident),+ $(,)? }) => {
        impl From<$action> for Target {
            fn from(action: $action) -> Self {
                match action { $($action::$variant => Self::$button),+ }
            }
        }

        impl Target {
            pub(super) fn $lookup(self) -> Option<$action> {
                match self {
                    $(Self::$button => Some($action::$variant),)+
                    _ => None,
                }
            }
        }
    };
}

action_targets!(QuickAction, action, {
    Hint => Hint,
    Say => Say,
    Clarify => Clarify,
    Summary => Summary,
});

action_targets!(AnswerAction, answer_action, {
    Copy => CopyAnswer,
    Freeze => FreezeAnswer,
    Unfreeze => ThawAnswer,
    Detailed => DetailedAnswer,
    Clear => ClearAnswer,
});

action_targets!(AnswerOption, answer_option, {
    Style => AnswerOptionStyle,
    LowerRate => AnswerOptionLowerRate,
    RaiseRate => AnswerOptionRaiseRate,
    EnableAutomatic => AnswerOptionEnableAutomatic,
    DisableAutomatic => AnswerOptionDisableAutomatic,
    EnableMicrophone => AnswerOptionEnableMicrophone,
    DisableMicrophone => AnswerOptionDisableMicrophone,
    EnableSpeculation => AnswerOptionEnableSpeculation,
    DisableSpeculation => AnswerOptionDisableSpeculation,
    LowerNormal => AnswerOptionLowerNormal,
    RaiseNormal => AnswerOptionRaiseNormal,
    LowerDetailed => AnswerOptionLowerDetailed,
    RaiseDetailed => AnswerOptionRaiseDetailed,
    Reasoning => AnswerOptionReasoning,
});

action_targets!(ProfileAction, profile_action, {
    Previous => ProfilePrevious,
    Next => ProfileNext,
    New => ProfileNew,
    None => ProfileNone,
    PreviousField => ProfilePreviousField,
    NextField => ProfileNextField,
    Import => ProfileImport,
    Delete => ProfileDelete,
    Confirm => ProfileConfirm,
    CancelDelete => ProfileCancelDelete,
    Save => ProfileSave,
    Close => ProfileClose,
});

action_targets!(Section, settings_section, {
    Audio => SettingsAudio,
    Answers => SettingsAnswers,
    Context => SettingsContext,
    Interface => SettingsInterface,
    Privacy => SettingsPrivacy,
    Diagnostics => SettingsDiagnostics,
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_targets_round_trip_at_their_ui_automation_indices() {
        for (index, target) in Target::ALL.iter().copied().enumerate() {
            assert_eq!(target as usize, index);
            if let Some(action) = target.action() {
                assert_eq!(Target::from(action), target);
            }
            if let Some(action) = target.answer_option() {
                assert_eq!(Target::from(action), target);
            }
            if let Some(action) = target.answer_action() {
                assert_eq!(Target::from(action), target);
            }
            if let Some(action) = target.profile_action() {
                assert_eq!(Target::from(action), target);
            }
            if let Some(action) = target.settings_section() {
                assert_eq!(Target::from(action), target);
            }
        }
    }
}
