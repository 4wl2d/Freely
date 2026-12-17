//! Local queue shared by GPUI callbacks, AppKit accessibility actions, and
//! worker completions. Host IPC retains its own typed protocol in freely-mac-host.

use crate::model::{ModelControl, ModelState};
use crate::native::meeting_accessibility::{MeetingAudioControl, MeetingAudioRetryControl};
use crate::settings_window::{SettingsControl, SettingsSection};
use crate::view::api_answers::{Action as ApiAnswerAction, Finished as ApiAnswerFinished};
use crate::view::chatgpt_settings::Action as ChatGptSettingsAction;
use crate::view::cloud_speech_ui::{Action as CloudSpeechAction, Finished as CloudSpeechFinished};
use crate::view::custom_answers::{Action as CustomAnswerAction, Finished as CustomAnswerFinished};
use crate::view::grok_build_settings::Action as GrokBuildSettingsAction;
use crate::view::local_answers::{Action as LocalAnswerAction, Finished as LocalAnswerFinished};
use crate::view::meeting_context::Action as MeetingContextAction;
use crate::view::presentation::Action as PresentationPickerAction;
use crate::view::screen_context::Action as ScreenPickerAction;
use crate::view::welcome;
use crate::view::{DiagnosticsOrigin, EndChoice};
use freely_desktop::answer_actions::AnswerAction;
use freely_desktop::updates::UpdateStatus;
use freely_mac_host::protocol::{
    AnswerGenerationId, MeetingLanguage, PanelCommand, Route, ShellAction, TranscriptExport,
    TranscriptExportError,
};
use freely_stt::ModelInstallProgress;
use gpui::WindowId;
use std::sync::Arc;
use uuid::Uuid;

pub(crate) enum Message {
    Actions(freely_desktop::action_menu::Input),
    CopyDisplayedAnswer,
    FocusReading,
    SelectAllReading,
    CopySelection(Option<Uuid>),
    SetPositionLock(bool),
    SetCapturePrivacy(bool),
    OpenSettingsSection(SettingsSection),
    Command(PanelCommand),
    RefreshAppearance,
    Action(ShellAction),
    DisplayedAnswer(AnswerAction, AnswerGenerationId),
    SelectRoute(Route),
    FocusPanelControl {
        backwards: bool,
    },
    FocusProviderField(crate::native::provider_fields::Field),
    JumpToLatest,
    SetCompactMeeting(bool),
    PanelDragStarted {
        origin: [f64; 2],
        compact: bool,
    },
    PanelDragEnded,
    DisplaysChanged,
    ConfirmEnd,
    MeetingAudio(MeetingAudioControl),
    RetryMeetingAudio(MeetingAudioRetryControl),
    ScreenContext(ScreenPickerAction),
    Presentation(PresentationPickerAction),
    SubmitDraft(Option<Uuid>, Option<String>),
    Welcome(welcome::Action),
    RequestStartPrepared,
    SetupChoice(crate::preparation::SetupChoice),
    OpenMeetingPrivacy,
    OpenNextMeetingAnswerLanguage,
    CloseSettingsWindow(WindowId),
    Settings(SettingsControl),
    MeetingContext(MeetingContextAction),
    SettingsMeetingContext(WindowId, MeetingContextAction),
    ProfileImported(
        WindowId,
        Uuid,
        Result<Option<String>, freely_storage::PreferencesError>,
    ),
    ModelControl(ModelControl),
    ModelProgress(Arc<()>, ModelInstallProgress),
    ModelFinished(Arc<()>, ModelState),
    LocalAnswer(LocalAnswerAction),
    LocalAnswerFinished(u64, LocalAnswerFinished),
    ApiAnswer(ApiAnswerAction),
    ApiAnswerFinished(u64, ApiAnswerFinished),
    CustomAnswer(CustomAnswerAction),
    CustomAnswerFinished(u64, CustomAnswerFinished),
    ChatGptSettings(ChatGptSettingsAction),
    GrokBuildSettings(GrokBuildSettingsAction),
    CloudSpeech(CloudSpeechAction),
    CloudSpeechFinished(u64, CloudSpeechFinished),
    EndChoice(Uuid, EndChoice),
    TranscriptDestination(
        Uuid,
        Result<Option<TranscriptExport>, TranscriptExportError>,
    ),
    ChooseDiagnostics(DiagnosticsOrigin),
    DiagnosticsDestination {
        request_id: u64,
        result: Result<Option<String>, TranscriptExportError>,
    },
    IdleMenuLanguageChanged(MeetingLanguage),
    Quit,
    CheckUpdates,
    UpdateChecked(u64, Option<UpdateStatus>),
    ProbeFinished,
    ParentClosed,
}

impl Message {
    pub(crate) fn keeps_actions_open(&self) -> bool {
        matches!(
            self,
            Self::Actions(_)
                | Self::ModelProgress(..)
                | Self::ModelFinished(..)
                | Self::UpdateChecked(..)
                | Self::RefreshAppearance
                | Self::DisplaysChanged
                | Self::Command(
                    PanelCommand::Session { .. }
                        | PanelCommand::HintShortcutStatus(_)
                        | PanelCommand::ToggleShortcutStatus(_)
                        | PanelCommand::MeetingShortcut { .. }
                )
                | Self::PanelDragStarted { .. }
                | Self::PanelDragEnded
        )
    }
}
