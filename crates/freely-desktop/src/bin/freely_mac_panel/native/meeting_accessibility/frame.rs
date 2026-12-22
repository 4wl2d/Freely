//! Collect a single render pass. Each marker samples the bounds of its GPUI
//! control during layout, then a single deferred callback publishes the frame.
use super::{
    AnswerControl, Choice, ChoiceSample, ControlState, MeetingAccessibility, MeetingPanelControl,
    Press, Sample, Target, NODE_COUNT,
};
use crate::model::ModelControl;
use crate::settings_window::SettingsControl;
use crate::view::welcome;
use crate::view::{DiagnosticsOrigin, EndChoice, MeetingFix};
use freely_desktop::answer_actions::AnswerAction;
use freely_mac_host::protocol::{
    MeetingAudioAction, MeetingAudioSource, Route, TranscriptExportFormat,
};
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

    /// The visible close control of the Actions sheet.
    pub(crate) fn actions_close_marker(&self, label: String) -> impl IntoElement + use<> {
        self.sample(
            Target::ActionDismiss,
            label,
            None,
            Some(Press::CloseActions),
        )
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

    /// A Settings control that also reads its mark and availability, such
    /// as the selected tab or segment, or a switch. `help` is read after
    /// the name and the state.
    pub(crate) fn settings_state_marker(
        &self,
        target: Target,
        label: String,
        help: Option<&'static str>,
        action: Option<SettingsControl>,
        state: ControlState,
    ) -> impl IntoElement + use<> {
        self.sample_with_state(
            target,
            label,
            None,
            action.map(Press::Settings),
            help,
            state,
        )
    }

    /// A Settings section tab. A tab scrolled out of a narrow tab row keeps
    /// its node at its own bounds, so VoiceOver still reaches every section.
    pub(crate) fn settings_tab_marker(
        &self,
        target: Target,
        label: String,
        action: Option<SettingsControl>,
        state: ControlState,
    ) -> impl IntoElement + use<> {
        let action = action.map(Press::Settings);
        let state = state.painted(target, action.as_ref(), None);
        self.observe_within(false, move |frame, bounds, _| {
            frame.samples.borrow_mut()[target as usize] = Some(Sample {
                bounds,
                clipped: false,
                label,
                value: None,
                action,
                help: None,
                state,
            });
        })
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

    /// The icon of an answer command that also has a button in words.
    pub(crate) fn answer_icon_marker(
        &self,
        target: Target,
        label: &'static str,
        action: AnswerControl,
    ) -> impl IntoElement + use<> {
        self.sample(target, label.to_owned(), None, Some(Press::Answer(action)))
    }

    pub(crate) fn meeting_panel_marker(
        &self,
        label: &'static str,
        control: MeetingPanelControl,
        help: Option<&'static str>,
    ) -> impl IntoElement + use<> {
        self.meeting_panel_marker_with_state(label.to_owned(), control, help, ControlState::BUTTON)
    }

    /// A meeting control that also reads its state, such as the selected
    /// tab of the Answer and Transcript switcher.
    pub(crate) fn meeting_panel_marker_with_state(
        &self,
        label: String,
        control: MeetingPanelControl,
        help: Option<&'static str>,
        state: ControlState,
    ) -> impl IntoElement + use<> {
        let target = match control {
            MeetingPanelControl::Hint => Target::Hint,
            MeetingPanelControl::SelectRoute(Route::Answer) => Target::AnswerTab,
            MeetingPanelControl::SelectRoute(Route::Transcript) => Target::TranscriptTab,
            MeetingPanelControl::JumpToLatest => Target::JumpToLatest,
            MeetingPanelControl::ReadOn => Target::ReadOn,
            MeetingPanelControl::CopySelection(_) => Target::CopySelection,
            MeetingPanelControl::FocusQuestion => Target::FocusQuestion,
            MeetingPanelControl::SubmitDraft(_) => Target::SubmitDraft,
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
            // The one button for both stands where the first one would.
            MeetingPanelControl::RetryAllAudio(_) => Target::MeetingRetryMicrophone,
            MeetingPanelControl::AskScreen => Target::AskScreen,
            MeetingPanelControl::ReviewStopCloudAudio => Target::CloudSpeech,
            MeetingPanelControl::RequestUpdatedAnswer(_) => Target::RequestUpdate,
            MeetingPanelControl::FollowUp => Target::FollowUp,
            MeetingPanelControl::LiveLine => Target::LiveLine,
            MeetingPanelControl::AnswerThis(_) => Target::AnswerThis,
            MeetingPanelControl::OpenFix(fix) => match fix {
                MeetingFix::Connection(_) => Target::CheckConnection,
                // The switch of a silent source opens its settings.
                MeetingFix::CallAudio => Target::SystemAudioPause,
                MeetingFix::Microphone => Target::MicrophonePause,
            },
        };
        self.sample_with_state(
            target,
            label,
            None,
            Some(Press::MeetingPanel(control)),
            help,
            state,
        )
    }

    /// A meeting panel control under another control's identifier. Settings
    /// shows the privacy switch and Enable extra shortcuts this way, so they
    /// read in the window's order, and the switch of a stopped source opens
    /// its fix. Without a control it reads as dimmed.
    pub(crate) fn settings_panel_marker(
        &self,
        target: Target,
        label: String,
        control: Option<MeetingPanelControl>,
        help: Option<&'static str>,
        state: ControlState,
    ) -> impl IntoElement + use<> {
        self.sample_with_state(
            target,
            label,
            None,
            control.map(Press::MeetingPanel),
            help,
            state,
        )
    }

    pub(crate) fn end_choice_marker(
        &self,
        label: &'static str,
        value: Option<String>,
        revision: Uuid,
        choice: EndChoice,
    ) -> impl IntoElement + use<> {
        self.end_choice_marker_with_state(label, value, revision, choice, ControlState::BUTTON)
    }

    /// An end sheet control that also reads its mark and whether it can act.
    /// With a mark, `value` moves to the help, such as why a row is disabled.
    pub(crate) fn end_choice_marker_with_state(
        &self,
        label: &'static str,
        value: Option<String>,
        revision: Uuid,
        choice: EndChoice,
        state: ControlState,
    ) -> impl IntoElement + use<> {
        use crate::view::EndKeep;
        let target = match choice {
            EndChoice::Keep(EndKeep::Transcript) => Target::EndKeepTranscript,
            EndChoice::Keep(EndKeep::Summary) => Target::EndKeepSummary,
            EndChoice::Keep(EndKeep::Nothing) => Target::EndKeepNothing,
            EndChoice::Format(TranscriptExportFormat::Markdown) => Target::EndFormatMarkdown,
            EndChoice::Format(TranscriptExportFormat::Text) => Target::EndFormatText,
            EndChoice::GenerateSummary => Target::EndGenerateSummary,
            EndChoice::ShowSaved => Target::EndShowSaved,
            EndChoice::DismissSaved => Target::EndDismissSaved,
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
        self.sample_with_state(
            target,
            label.to_owned(),
            value,
            Some(Press::EndChoice(revision, choice)),
            None,
            state,
        )
    }

    /// One hint shortcut option. The selected option carries no action.
    pub(crate) fn hint_shortcut_marker(
        &self,
        index: usize,
        label: String,
        change: Option<SettingsControl>,
        state: ControlState,
    ) -> impl IntoElement + use<> {
        let target = [
            Target::HintChoice0,
            Target::HintChoice1,
            Target::HintChoice2,
            Target::HintChoice3,
            Target::HintChoice4,
        ][index];
        self.settings_state_marker(target, label, None, change, state)
    }

    /// One background option. The selected option carries no action.
    pub(crate) fn opacity_marker(
        &self,
        index: usize,
        label: String,
        change: Option<SettingsControl>,
        state: ControlState,
    ) -> impl IntoElement + use<> {
        let target = [
            Target::OpacityChoice0,
            Target::OpacityChoice1,
            Target::OpacityChoice2,
        ][index];
        self.settings_state_marker(target, label, None, change, state)
    }

    pub(crate) fn welcome_marker(
        &self,
        target: Target,
        label: &'static str,
        action: welcome::Action,
    ) -> impl IntoElement + use<> {
        self.sample(target, label.to_owned(), None, Some(Press::Welcome(action)))
    }

    /// A first-run control that also reads its mark, such as the selected
    /// language segment, which carries no action.
    pub(crate) fn welcome_marker_with_state(
        &self,
        target: Target,
        label: String,
        action: Option<welcome::Action>,
        state: ControlState,
    ) -> impl IntoElement + use<> {
        self.sample_with_state(target, label, None, action.map(Press::Welcome), None, state)
    }

    pub(crate) fn start_marker(&self, label: &'static str) -> impl IntoElement + use<> {
        self.sample(
            Target::StartPrepared,
            label.to_owned(),
            None,
            Some(Press::StartPrepared),
        )
    }

    /// The header's Settings button. The Settings window's Done has its own
    /// marker in the window's footer.
    pub(crate) fn appearance_marker(&self, label: &'static str) -> impl IntoElement + use<> {
        self.sample(
            Target::OpenAppearance,
            label.to_owned(),
            None,
            Some(Press::OpenSettings),
        )
    }

    /// One text size option. An option that cannot act now, such as the
    /// selected size or any size while a change is saving, carries no
    /// action and reads its state.
    pub(crate) fn text_size_marker(
        &self,
        index: usize,
        label: String,
        change: Option<SettingsControl>,
        state: ControlState,
    ) -> impl IntoElement + use<> {
        let targets = [
            Target::TextSize100,
            Target::TextSize125,
            Target::TextSize150,
            Target::TextSize175,
            Target::TextSize200,
        ];
        self.settings_state_marker(targets[index], label, None, change, state)
    }

    /// The Settings footer's Done, which closes the window. It is
    /// published as a choice under the fixed row's identifier: choices read
    /// after every fixed node in paint order, and the footer is painted
    /// last, so Done reads after the page's own choices on every section.
    /// A disabled Done keeps its node, dimmed, and refuses a press.
    pub(crate) fn settings_done_marker(
        &self,
        label: String,
        window: WindowId,
        enabled: bool,
    ) -> impl IntoElement + use<> {
        let (id, choice, state) = settings_done(window, enabled);
        self.choice_marker_with_state(id, label, choice, state)
    }

    pub(crate) fn choice_marker<T: Into<Choice>>(
        &self,
        id: String,
        label: String,
        choice: T,
    ) -> impl IntoElement + use<T> {
        self.choice_marker_with_state(id, label, choice, ControlState::BUTTON)
    }

    /// A choice that also reads its mark, such as a selected radio row, and
    /// whether it can act. A disabled choice stays readable and its node
    /// refuses a press.
    pub(crate) fn choice_marker_with_state<T: Into<Choice>>(
        &self,
        id: String,
        label: String,
        choice: T,
        state: ControlState,
    ) -> impl IntoElement + use<T> {
        self.choice_sample(id, label, choice.into(), state, None)
    }

    /// A choice that waits for something. It is dimmed, and its value says
    /// what the page says beside it.
    pub(crate) fn waiting_choice_marker(
        &self,
        id: String,
        label: String,
        choice: Choice,
        reason: &'static str,
    ) -> impl IntoElement + use<> {
        let state = ControlState::BUTTON.enabled(false);
        self.choice_sample(id, label, choice, state, Some(reason))
    }

    fn choice_sample(
        &self,
        id: String,
        label: String,
        choice: Choice,
        state: ControlState,
        value: Option<&'static str>,
    ) -> impl IntoElement + use<> {
        self.observe(move |frame, bounds| {
            frame.choices.borrow_mut().push(ChoiceSample {
                bounds,
                id,
                label,
                value,
                choice,
                state,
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
        self.sample_with_state(target, label, value, action, help, ControlState::BUTTON)
    }

    /// Records a fixed control. Whatever the caller says, a button painted
    /// without an action reports that it cannot act.
    fn sample_with_state(
        &self,
        target: Target,
        label: String,
        value: Option<String>,
        action: Option<Press>,
        help: Option<&'static str>,
        state: ControlState,
    ) -> impl IntoElement + use<> {
        debug_assert!(
            !target.published_as_choice(),
            "{} is published as a choice",
            target.identifier()
        );
        let state = state.painted(target, action.as_ref(), value.as_deref());
        self.observe_clipped(move |frame, bounds, clipped| {
            let slot = &mut frame.samples.borrow_mut()[target as usize];
            // A control painted twice keeps the part in view.
            if clipped && slot.is_some() {
                return;
            }
            *slot = Some(Sample {
                bounds,
                clipped,
                label,
                value,
                action,
                help,
                state,
            });
        })
    }

    fn observe(
        &self,
        record: impl FnOnce(&FrameState, Bounds<Pixels>) + 'static,
    ) -> impl IntoElement {
        self.observe_clipped(move |frame, bounds, clipped| {
            if !clipped {
                record(frame, bounds);
            }
        })
    }

    /// As [`Self::observe`], and also tells of a control that is painted
    /// but scrolled out of view.
    fn observe_clipped(
        &self,
        record: impl FnOnce(&FrameState, Bounds<Pixels>, bool) + 'static,
    ) -> impl IntoElement {
        self.observe_within(true, record)
    }

    /// Samples a control's bounds. `clip` keeps only the part a scrolling
    /// parent shows; the last argument is whether nothing is left of it.
    fn observe_within(
        &self,
        clip: bool,
        record: impl FnOnce(&FrameState, Bounds<Pixels>, bool) + 'static,
    ) -> impl IntoElement {
        let frame = self.0.clone();
        canvas(
            move |bounds, window, cx| {
                let drawn = |bounds: Bounds<Pixels>| {
                    bounds.size.width > px(0.0) && bounds.size.height > px(0.0)
                };
                if drawn(bounds) {
                    // Tab brings a control that is out of sight into view.
                    freely_desktop::page::note_control(bounds, window, cx);
                    let shown = if clip {
                        bounds.intersect(&window.content_mask().bounds)
                    } else {
                        bounds
                    };
                    record(&frame, shown, !drawn(shown));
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

/// The identifier, action and state the Settings footer's Done publishes.
pub(super) fn settings_done(window: WindowId, enabled: bool) -> (String, Choice, ControlState) {
    (
        Target::CloseAppearance.identifier().to_owned(),
        Choice::Settings(SettingsControl::Done(window)),
        ControlState::BUTTON.enabled(enabled),
    )
}
