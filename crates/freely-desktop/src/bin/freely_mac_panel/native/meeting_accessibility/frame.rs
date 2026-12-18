//! Collect a single render pass. Each marker samples the bounds of its GPUI
//! control during layout, then a single deferred callback publishes the frame.
use super::{
    AnswerControl, Choice, ChoiceSample, MeetingAccessibility, MeetingPanelControl, Press, Sample,
    Target, NODE_COUNT,
};
use crate::model::ModelControl;
use crate::settings_window::SettingsControl;
use crate::view::meeting_context::Action as ContextAction;
use crate::view::welcome;
use crate::view::{DiagnosticsOrigin, EndChoice};
use freely_desktop::answer_actions::AnswerAction;
use freely_mac_host::protocol::{
    MeetingAudioAction, MeetingAudioSource, Route, TranscriptExportFormat,
};
use freely_storage::MeetingContextPreset;
use gpui::{canvas, px, Bounds, IntoElement, Pixels, Styled, WindowId};
use objc2::rc::Weak;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use uuid::Uuid;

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

    pub(crate) fn speech_consent_marker(
        &self,
        label: &'static str,
        choice: crate::view::cloud_speech_ui::ConsentDecision,
    ) -> impl IntoElement + use<> {
        use crate::view::cloud_speech_ui::ConsentDecision;
        let target = match choice {
            ConsentDecision::Allow(_) => Target::SpeechAllow,
            ConsentDecision::Cancel(_) => Target::SpeechCancel,
        };
        self.sample(
            target,
            label.into(),
            None,
            Some(Press::SpeechConsent(choice)),
        )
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
        help: Option<&'static str>,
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
            MeetingPanelControl::UnlockPosition => Target::UnlockPosition,
            MeetingPanelControl::Hide => Target::MeetingHide,
            MeetingPanelControl::SetCapturePrivacy(_) => Target::CapturePrivacy,
            MeetingPanelControl::Actions => Target::OpenActions,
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
        self.sample_with_help(
            target,
            label.to_owned(),
            None,
            Some(Press::MeetingPanel(control)),
            help,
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
        change: SettingsControl,
    ) -> impl IntoElement + use<> {
        let target = [
            Target::HintChoice0,
            Target::HintChoice1,
            Target::HintChoice2,
            Target::HintChoice3,
            Target::HintChoice4,
        ][index];
        self.sample(target, label, None, Some(Press::Settings(change)))
    }

    pub(crate) fn opacity_marker(
        &self,
        index: usize,
        label: String,
        change: SettingsControl,
    ) -> impl IntoElement + use<> {
        let target = [
            Target::OpacityChoice0,
            Target::OpacityChoice1,
            Target::OpacityChoice2,
        ][index];
        self.sample(target, label, None, Some(Press::Settings(change)))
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
        done: Option<WindowId>,
    ) -> impl IntoElement + use<> {
        let (target, action) = match done {
            Some(id) => (
                Target::CloseAppearance,
                Press::Settings(SettingsControl::Done(id)),
            ),
            None => (Target::OpenAppearance, Press::OpenSettings),
        };
        self.sample(target, label.to_owned(), None, Some(action))
    }

    pub(crate) fn text_size_marker(
        &self,
        index: usize,
        label: String,
        change: SettingsControl,
    ) -> impl IntoElement + use<> {
        let targets = [
            Target::TextSize100,
            Target::TextSize125,
            Target::TextSize150,
            Target::TextSize175,
            Target::TextSize200,
        ];
        self.sample(targets[index], label, None, Some(Press::Settings(change)))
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
        self.sample_with_help(target, label, value, action, None)
    }

    fn sample_with_help(
        &self,
        target: Target,
        label: String,
        value: Option<String>,
        action: Option<Press>,
        help: Option<&'static str>,
    ) -> impl IntoElement + use<> {
        self.observe(move |frame, bounds| {
            frame.samples.borrow_mut()[target as usize] = Some(Sample {
                bounds,
                label,
                value,
                action,
                help,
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
