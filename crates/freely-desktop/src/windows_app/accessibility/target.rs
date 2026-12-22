//! Fixed controls in UI Automation order. Generate the lookup table with the
//! enum so node indices cannot drift from the controls painted by GPUI.
use super::MeetingFile;
use crate::windows_app::preparation::Part;
use crate::windows_app::settings_window::Section;
use accesskit::{NodeId, Role};
use freely_app::QuickAction;
use freely_core::AudioSource;
use freely_desktop::answer_actions::AnswerAction;
use freely_desktop::answer_preferences::Action as AnswerOption;
use freely_desktop::answer_preferences::Choice as AnswerChoice;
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
    // Settings reads its sections in list order and the page title before any
    // page control. Its Done button is published where it is drawn, last.
    CloseSettings,
    ReturnToSettings,
    SettingsInterface,
    SettingsAudio,
    SettingsAnswers,
    SettingsContext,
    SettingsPrivacy,
    SettingsDiagnostics,
    SettingsAbout,
    SettingsPageTitle,
    AboutVersion,
    UpdateStatus,
    CheckUpdates,
    OpenReleasePage,
    Status,
    PrivacyStatus,
    OpenActions,
    ActionsStatus,
    CompactElapsedTime,
    CompactMicrophone,
    CompactComputerAudio,
    Hint,
    FocusQuestion,
    SendQuestion,
    Say,
    Clarify,
    Summary,
    DismissMeetingNotice,
    AnswerStatus,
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
    RevealSavedFile,
    DismissSavedFile,
    JumpToLatest,
    OpenMeetingPreferences,
    CloseMeetingPreferences,
    OpenMeetingContext,
    NextAnswerLanguageStatus,
    NextAnswerLanguageEnglish,
    NextAnswerLanguageRussian,
    RevealLastSaved,
    DismissLastSaved,
    WelcomeIntro,
    WelcomeLanguageCurrent,
    WelcomeLanguage,
    WelcomeStart,
    ModelStatus,
    Language,
    VerifyModel,
    DownloadModel,
    RetryModel,
    CancelModel,
    ConnectAnswers,
    TestImage,
    AnswerProbeStatus,
    AnswerModeStatus,
    UseTranscriptionOnly,
    StartRequirements,
    StartMeeting,
    GuideBack,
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
    CancelStart,
    OpenSettings,
    WhisperLanguageStatus,
    WhisperLanguageAuto,
    WhisperLanguageEnglish,
    WhisperLanguageRussian,
    ProfilesOpen,
    ProfileStatus,
    AnswerOptionsStatus,
    // The answer style is picked directly, read where the page shows it,
    // before the limits.
    AnswerStyleBrief,
    AnswerStyleNormal,
    AnswerStyleTechnical,
    AnswerStylePoints,
    AnswerStyleExplain,
    AnswerStyleCode,
    AnswerOptionLowerRate,
    AnswerOptionRaiseRate,
    // The reasoning level, picked directly, follows the answer lengths as on
    // the Mac.
    AnswerReasoningLow,
    AnswerReasoningMedium,
    AnswerReasoningHigh,
    AnswerReasoningHighest,
    AnswerOptionEnableAutomatic,
    AnswerOptionDisableAutomatic,
    AnswerOptionEnableMicrophone,
    AnswerOptionDisableMicrophone,
    AnswerOptionEnableSpeculation,
    AnswerOptionDisableSpeculation,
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
    PositionLock,
    DiagnosticReportDisclosure,
    SaveDiagnosticReport,
    DiagnosticReportStatus,
    PrepareDisplayPrivacy,
    BeginDisplayPrivacy,
    CancelDisplayPrivacy,
    DisplayPrivacyDisclosure,
    EndKeepTranscript,
    EndKeepSummary,
    EndKeepNothing,
    EndFormatMarkdown,
    EndFormatText,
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
    CloudSpeechStatus,
    RevokeCloudSpeech,
    ConfirmStopCloudAudio,
    CancelStopCloudAudio,
    ChooseLocalParakeet,
    ChooseLocalWhisperFast,
    ChooseLocalWhisperQuality,
    // Prepare reads in paint order, so its rows need no place of their own.
    ChangeAudio,
    ChangeTranscription,
    ChangeAnswers,
    ChangeNotes,
    ClosePart,
    DismissFailure,
}

impl Target {
    /// The page that a row of Prepare opens.
    pub(in crate::windows_app) fn part(self) -> Option<Part> {
        Some(match self {
            Self::ChangeAudio => Part::Audio,
            Self::ChangeTranscription => Part::Transcription,
            Self::ChangeAnswers => Part::Answers,
            Self::ChangeNotes => Part::Notes,
            _ => return None,
        })
    }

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
            | Target::AnswerStatus
            | Target::AnswerModeStatus
            | Target::WindowFeedback
            | Target::NextAnswerLanguageStatus
            | Target::WhisperLanguageStatus
            | Target::CloudSpeechStatus
            | Target::ProfileStatus
            | Target::AnswerOptionsStatus
            | Target::DiagnosticReportStatus
            | Target::UpdateStatus
            | Target::StartRequirements => Role::Status,
            Target::CompactElapsedTime
            | Target::CompactMicrophone
            | Target::CompactComputerAudio
            | Target::Answer
            | Target::Transcript
            | Target::WelcomeIntro
            | Target::WelcomeLanguageCurrent
            | Target::SpeechConsentDisclosure
            | Target::DiagnosticReportDisclosure
            | Target::DisplayPrivacyDisclosure
            | Target::SettingsPageTitle
            | Target::AboutVersion => Role::Label,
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

    /// The answer style or reasoning level a direct-choice segment picks.
    pub(in crate::windows_app) fn answer_choice(self) -> Option<AnswerChoice> {
        use freely_core::AnswerStyle;
        use freely_storage::XaiReasoningEffort as Level;
        Some(match self {
            Self::AnswerStyleBrief => AnswerChoice::Style(AnswerStyle::Concise),
            Self::AnswerStyleNormal => AnswerChoice::Style(AnswerStyle::Normal),
            Self::AnswerStyleTechnical => AnswerChoice::Style(AnswerStyle::Technical),
            Self::AnswerStylePoints => AnswerChoice::Style(AnswerStyle::Bullet),
            Self::AnswerStyleExplain => AnswerChoice::Style(AnswerStyle::Explanatory),
            Self::AnswerStyleCode => AnswerChoice::Style(AnswerStyle::Code),
            Self::AnswerReasoningLow => AnswerChoice::Reasoning(Level::Low),
            Self::AnswerReasoningMedium => AnswerChoice::Reasoning(Level::Medium),
            Self::AnswerReasoningHigh => AnswerChoice::Reasoning(Level::High),
            Self::AnswerReasoningHighest => AnswerChoice::Reasoning(Level::Xhigh),
            _ => return None,
        })
    }

    /// The segment that picks an answer style or reasoning level. Answer
    /// lengths stay steppers on Windows, so they have none.
    pub(in crate::windows_app) fn for_answer_choice(choice: AnswerChoice) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|target| target.answer_choice() == Some(choice))
    }

    /// The stepper or switch button that applies an answer option. The
    /// answer style and reasoning level have none: their segments pick a
    /// value directly (`for_answer_choice`).
    pub(in crate::windows_app) fn for_answer_option(action: AnswerOption) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|target| target.answer_option() == Some(action))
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

// Not every answer option has a button, so the inverse is a lookup
// (`for_answer_option`), and a test checks every button the page draws.
impl Target {
    pub(super) fn answer_option(self) -> Option<AnswerOption> {
        Some(match self {
            Self::AnswerOptionLowerRate => AnswerOption::LowerRate,
            Self::AnswerOptionRaiseRate => AnswerOption::RaiseRate,
            Self::AnswerOptionEnableAutomatic => AnswerOption::EnableAutomatic,
            Self::AnswerOptionDisableAutomatic => AnswerOption::DisableAutomatic,
            Self::AnswerOptionEnableMicrophone => AnswerOption::EnableMicrophone,
            Self::AnswerOptionDisableMicrophone => AnswerOption::DisableMicrophone,
            Self::AnswerOptionEnableSpeculation => AnswerOption::EnableSpeculation,
            Self::AnswerOptionDisableSpeculation => AnswerOption::DisableSpeculation,
            _ => return None,
        })
    }
}

action_targets!(Section, settings_section, {
    Audio => SettingsAudio,
    Answers => SettingsAnswers,
    Context => SettingsContext,
    Interface => SettingsInterface,
    Privacy => SettingsPrivacy,
    Diagnostics => SettingsDiagnostics,
    About => SettingsAbout,
});

#[cfg(test)]
mod tests {
    use super::*;

    fn before(order: &[Target]) {
        for pair in order.windows(2) {
            assert!(
                (pair[0] as usize) < (pair[1] as usize),
                "{:?} must be read before {:?}",
                pair[0],
                pair[1]
            );
        }
    }

    #[test]
    fn settings_reads_sections_in_list_order_then_the_page() {
        let mut order = Section::NAVIGATION.map(Target::from).to_vec();
        order.extend([
            Target::SettingsPageTitle,
            Target::AboutVersion,
            Target::UpdateStatus,
            Target::CheckUpdates,
            Target::OpenReleasePage,
        ]);
        before(&order);
        let first_page_target = Target::ALL
            .iter()
            .copied()
            .find(|target| {
                target.settings_section().is_none()
                    && !matches!(
                        target,
                        Target::CloseSettings
                            | Target::ReturnToSettings
                            | Target::SettingsPageTitle
                            | Target::AboutVersion
                            | Target::UpdateStatus
                            | Target::CheckUpdates
                            | Target::OpenReleasePage
                    )
            })
            .unwrap();
        assert!((Target::OpenReleasePage as usize) < first_page_target as usize);
    }

    #[test]
    fn answer_options_are_read_in_the_order_the_page_shows_them() {
        // As on Mac, the page shows the style, the request limit, then the
        // reasoning level, then the switches. The lengths between them are
        // painted choices.
        before(&[
            Target::AnswerOptionsStatus,
            Target::AnswerStyleBrief,
            Target::AnswerStyleNormal,
            Target::AnswerStyleTechnical,
            Target::AnswerStylePoints,
            Target::AnswerStyleExplain,
            Target::AnswerStyleCode,
            Target::AnswerOptionLowerRate,
            Target::AnswerOptionRaiseRate,
            Target::AnswerReasoningLow,
            Target::AnswerReasoningMedium,
            Target::AnswerReasoningHigh,
            Target::AnswerReasoningHighest,
            Target::AnswerOptionEnableAutomatic,
            Target::AnswerOptionDisableAutomatic,
            Target::AnswerOptionEnableMicrophone,
            Target::AnswerOptionDisableMicrophone,
            Target::AnswerOptionEnableSpeculation,
            Target::AnswerOptionDisableSpeculation,
        ]);
    }

    #[test]
    fn meeting_and_guide_controls_follow_their_content() {
        before(&[
            Target::FocusQuestion,
            Target::SendQuestion,
            Target::DismissMeetingNotice,
            Target::Answer,
        ]);
        before(&[Target::RevealSavedFile, Target::DismissSavedFile]);
        // The answer and transcript come before the pill floating over them.
        before(&[Target::Answer, Target::Transcript, Target::JumpToLatest]);
        // The current language is read before the one that switches to.
        before(&[
            Target::WelcomeIntro,
            Target::WelcomeLanguageCurrent,
            Target::WelcomeLanguage,
            Target::WelcomeStart,
        ]);
        // The question about stopping cloud audio is read before its answers.
        before(&[
            Target::CloudSpeechStatus,
            Target::RevokeCloudSpeech,
            Target::ConfirmStopCloudAudio,
            Target::CancelStopCloudAudio,
        ]);
        // Back sits with the guide's forward buttons, after the step's content.
        before(&[
            Target::ModelStatus,
            Target::GuideBack,
            Target::GuideConfirmAudio,
            Target::GuideConfirmSpeech,
            Target::GuideTranscriptionOnly,
            Target::GuideUseAnswers,
        ]);
    }

    #[test]
    fn action_targets_round_trip_at_their_ui_automation_indices() {
        for (index, target) in Target::ALL.iter().copied().enumerate() {
            assert_eq!(target as usize, index);
            if let Some(action) = target.action() {
                assert_eq!(Target::from(action), target);
            }
            if let Some(action) = target.answer_option() {
                assert_eq!(Target::for_answer_option(action), Some(target));
            }
            if let Some(action) = target.answer_action() {
                assert_eq!(Target::from(action), target);
            }
            if let Some(action) = target.settings_section() {
                assert_eq!(Target::from(action), target);
            }
            if let Some(choice) = target.answer_choice() {
                assert_eq!(Target::for_answer_choice(choice), Some(target));
            }
        }
    }

    #[test]
    fn every_answer_style_and_reasoning_level_has_one_segment() {
        use freely_desktop::answer_preferences::REASONING_LEVELS;
        let styles = freely_core::AnswerStyle::ALL.map(AnswerChoice::Style);
        let levels = REASONING_LEVELS.map(AnswerChoice::Reasoning);
        let segments: Vec<_> = styles
            .into_iter()
            .chain(levels)
            .map(|choice| Target::for_answer_choice(choice).unwrap())
            .collect();
        // One segment each, in the order the page draws them.
        before(&segments);
        assert_eq!(segments.len(), 10);
        assert_eq!(
            Target::for_answer_choice(AnswerChoice::NormalCap(512)),
            None
        );
        for segment in segments {
            assert_eq!(segment.role(), Role::Button);
            assert_eq!(segment.answer_option(), None);
        }
    }

    #[test]
    fn every_answer_option_button_has_one_target() {
        // The request steps, then the three switches in both states.
        let drawn = [
            AnswerOption::LowerRate,
            AnswerOption::RaiseRate,
            AnswerOption::EnableAutomatic,
            AnswerOption::DisableAutomatic,
            AnswerOption::EnableMicrophone,
            AnswerOption::DisableMicrophone,
            AnswerOption::EnableSpeculation,
            AnswerOption::DisableSpeculation,
        ];
        let buttons: Vec<_> = drawn
            .into_iter()
            .map(|action| Target::for_answer_option(action).unwrap())
            .collect();
        before(&buttons);
        for (action, button) in drawn.into_iter().zip(buttons) {
            assert_eq!(button.answer_option(), Some(action));
            assert_eq!(button.answer_choice(), None);
            assert_eq!(button.role(), Role::Button);
        }
        // Only these buttons apply an answer option.
        assert_eq!(
            Target::ALL
                .iter()
                .filter(|target| target.answer_option().is_some())
                .count(),
            drawn.len()
        );
    }
}
