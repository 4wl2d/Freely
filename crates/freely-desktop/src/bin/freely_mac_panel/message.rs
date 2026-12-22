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
    Chrome(crate::view::ChromeAction),
    OpenSettingsSection(SettingsSection),
    /// ⌘, in the panel, also during a meeting.
    SettingsShortcut,
    Command(PanelCommand),
    RefreshAppearance,
    /// Plain Escape in the panel: close the innermost layer, or hide at the base.
    Escape,
    Action(ShellAction),
    DisplayedAnswer(AnswerAction, AnswerGenerationId),
    SelectRoute(Route),
    FocusPanelControl {
        backwards: bool,
    },
    FocusProviderField(crate::native::provider_fields::Field),
    /// The keyboard goes to the name of a model, over a long list of them.
    FindModel,
    /// The text of a field of a connection editor changed.
    FieldTyped(crate::native::provider_fields::Field),
    /// Return on a page or in one of its fields: take the page's next step.
    PageStep,
    /// The keyboard went to or left a native field, whose edge shows it.
    FieldFocusChanged,
    JumpToLatest,
    /// Scroll a long answer to its next lines.
    ReadOn,
    SetCompactMeeting(bool),
    /// The list that the strip opened is closed, and the strip comes back.
    BackToStrip,
    PanelDragStarted {
        origin: [f64; 2],
        compact: bool,
    },
    PanelDragEnded,
    DisplaysChanged,
    ConfirmEnd,
    MeetingAudio(MeetingAudioControl),
    RetryMeetingAudio(MeetingAudioRetryControl),
    RetryAllMeetingAudio([MeetingAudioRetryControl; 2]),
    MeetingUi(crate::view::MeetingUiAction),
    ScreenContext(ScreenPickerAction),
    Presentation(PresentationPickerAction),
    SubmitDraft(Option<Uuid>, Option<String>),
    /// The native question editor gained or lost its words or the focus.
    QuestionEditor(freely_desktop::macos_question_input::EditorState),
    /// Ask what the other side asked last, bound to the turn that says it.
    AnswerThis(crate::view::HeardQuestion),
    /// Open the page of System Settings that fixes what the meeting says.
    OpenMeetingFix(crate::view::MeetingFix),
    Welcome(welcome::Action),
    RequestStartPrepared,
    SetupChoice(crate::preparation::SetupChoice),
    OpenMeetingPrivacy,
    OpenNextMeetingAnswerLanguage,
    CloseSettingsWindow(WindowId),
    Settings(SettingsControl),
    MeetingContext(MeetingContextAction),
    /// A native field for notes or instructions has a new focus or little
    /// room left.
    ContextText,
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
    OpenOfficialPage(crate::official_page::OfficialPage),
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
                | Self::FieldFocusChanged
                | Self::DisplaysChanged
                // Opening Actions takes the focus from the editor.
                | Self::QuestionEditor(_)
                | Self::ContextText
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
