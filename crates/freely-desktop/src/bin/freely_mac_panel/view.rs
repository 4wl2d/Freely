#[path = "actions.rs"]
mod actions;
#[path = "answer_models_settings.rs"]
pub(super) mod answer_models_settings;
#[path = "chatgpt_settings.rs"]
pub(super) mod chatgpt_settings;
#[path = "cloud_speech_ui.rs"]
pub(super) mod cloud_speech_ui;
#[path = "custom_answers.rs"]
pub(super) mod custom_answers;
#[path = "grok_build_settings.rs"]
pub(super) mod grok_build_settings;
#[path = "hint_shortcut.rs"]
mod hint_shortcut;
#[path = "meeting_context.rs"]
pub(super) mod meeting_context;
#[path = "presentation.rs"]
pub(super) mod presentation;
#[path = "reading_selection.rs"]
mod reading_selection;
#[path = "screen_context.rs"]
pub(super) mod screen_context;
#[path = "whisper_language.rs"]
pub(super) mod whisper_language;

use super::api_answers::{self, ApiAnswers};
use super::local_answers::{self, LocalAnswers};
use super::model::{ModelControl, ModelControlOrigin};
use super::native::meeting_accessibility::{
    AnswerControl, Choice, Frame as AccessibilityFrame, MeetingAccessibility, MeetingAudioControl,
    MeetingAudioRetryControl, MeetingPanelControl, Target,
};
use super::preparation::{self, text, Preparation};
use super::{Message, EDITOR_HEIGHT};
use crate::appearance::{colors, scaled_length, HEADER_HEIGHT, PANEL_GAP, PANEL_INSET};
use crate::native::meeting_context_editor::InstructionsSlot;
use crate::native::COMPACT_DRAG_HEIGHT;
use crate::settings_window::{SettingsControl, SettingsScope, SettingsSection, SharingPreparation};
use crate::welcome;
use answer_models_settings::{AnswerLanguageControl, AnswerLanguageSettings};
use chatgpt_settings::ChatGptSettingsPanel;
use cloud_speech_ui::CloudSpeechPanel;
use custom_answers::CustomAnswers;
use freely_desktop::answer_actions::AnswerAction;
use freely_desktop::local_speech::{whisper_models, WHISPER_ENGINE_LINKED};
use freely_desktop::scene_trace::TextScene;
use freely_desktop::updates::{UpdateStatus, RELEASES_URL};
use freely_mac_host::protocol::{
    AnswerGenerationId, AnswerRetry, AnswerRouteSelection, AudioSourceActivity, ExportDocument,
    HintShortcutAvailability, HintShortcutState, MeetingAudioAction, MeetingContextSettings,
    MeetingLanguage, MeetingQuickAction, PanelOpacityError, PanelSnapshot, PresentationPhase,
    PresentationStatus, Route, ScreenContextRoute, SessionSnapshot, ShellAction, TextSizeError,
    TranscriptDetail, TranscriptExport, TranscriptExportError, TranscriptExportFormat,
    TranscriptLine, WhisperLanguage,
};
use freely_mac_host::protocol::{
    DiagnosticsExport, DiagnosticsOwner, DiagnosticsReply, DisplayShareRecovery,
    MeetingAudioSource, DISPLAY_SHARE_SHOW_SHORTCUT, DISPLAY_SHARE_UNLOCK_SHORTCUT,
};
use freely_storage::{
    ApiAnswerSettings, ChatGptPlanAnswerSettings, CloudSpeechSettings, CustomAnswerSettings,
    DesktopLocalSpeechModel, GrokBuildAnswerSettings, LocalAnswerSettings,
    DEFAULT_TEXT_SIZE_PERCENT, TEXT_SIZE_PERCENT_CHOICES,
};
use gpui::{
    div, point, prelude::*, px, rgb, App, ClickEvent, Context, Div, KeyDownEvent, Render,
    ScrollHandle, SharedString, Stateful, Window, WindowId,
};
use grok_build_settings::GrokBuildSettingsPanel;
use hint_shortcut::HintShortcutPanel;
use meeting_context::MeetingContextPanel;
use objc2::rc::Weak;
use presentation::PresentationPicker;
use screen_context::ScreenPicker;
use tokio::sync::mpsc::UnboundedSender;
use uuid::Uuid;
use whisper_language::WhisperLanguageControl;

fn sharing_control(
    cx: &Context<PanelView>,
    accessibility: Option<&AccessibilityFrame>,
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    selected: bool,
    action: impl Into<Choice>,
) -> Stateful<Div> {
    let id = id.into();
    let label = label.into();
    let choice = action.into();
    // GPUI also invokes this click on Enter/Space release. VoiceOver sends
    // the same scoped action and cannot replace an already reviewed frame.
    preparation::option(id.clone(), label.clone(), selected)
        .relative()
        .when_some(accessibility, |button, frame| {
            button.child(frame.choice_marker(
                format!("freely-{id}"),
                label.to_string(),
                choice.clone(),
            ))
        })
        .on_click(cx.listener(move |view, _, _, _| {
            let _ = view.send.send(choice.clone().message());
        }))
}

fn sharing_text(
    accessibility: Option<&AccessibilityFrame>,
    target: Target,
    label: &'static str,
    value: String,
) -> Div {
    div()
        .relative()
        .when_some(accessibility, |row, frame| {
            row.child(frame.marker(target, label.into(), Some(value.clone())))
        })
        .child(value)
}

enum EndConfirmation {
    Confirm {
        revision: Uuid,
        error: Option<TranscriptExportError>,
    },
    ChoosingDestination {
        revision: Uuid,
        export: TranscriptExport,
    },
    Saving,
    Ending,
}

impl EndConfirmation {
    fn confirm(error: Option<TranscriptExportError>) -> Self {
        Self::Confirm {
            revision: Uuid::new_v4(),
            error,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum EndChoice {
    SaveTranscript(TranscriptExportFormat),
    SaveSummary(TranscriptExportFormat),
    EndWithoutSaving,
    Cancel,
}

pub(super) enum EndChoiceEffect {
    ChooseDestination(TranscriptExport),
    End,
    Cancelled,
}

pub(super) enum UpdateNotice {
    Checking,
    Finished(UpdateStatus),
    Failed,
}

pub(super) struct SavedConnections {
    pub local_answer: Option<LocalAnswerSettings>,
    pub api_answer: Option<ApiAnswerSettings>,
    pub custom_answer: Option<CustomAnswerSettings>,
    pub chatgpt_answer: Option<ChatGptPlanAnswerSettings>,
    pub grok_build_answer: Option<GrokBuildAnswerSettings>,
    pub cloud_speech: Option<CloudSpeechSettings>,
}

#[derive(Default)]
pub(super) struct PanelOpacitySettings {
    pub(super) saved: Option<f64>,
    pub(super) saving: bool,
    pub(super) error: Option<PanelOpacityError>,
}

pub(super) struct TextSizeSettings {
    pub(super) saved: u8,
    pub(super) saving: bool,
    pub(super) error: Option<TextSizeError>,
}

impl Default for TextSizeSettings {
    fn default() -> Self {
        Self {
            saved: DEFAULT_TEXT_SIZE_PERCENT,
            saving: false,
            error: None,
        }
    }
}

pub struct PanelView {
    actions: Option<actions::Actions>,
    selection: Option<reading_selection::Selection>,
    pub(super) provider_fields: crate::native::provider_fields::ProviderFields,
    pub(super) position_locked: bool,
    pub(super) position_saving: bool,
    pub(super) position_error: bool,
    pub(super) accessibility: Option<Weak<MeetingAccessibility>>,
    pub(super) settings: Option<SettingsSurface>,
    pub(super) settings_error: bool,
    pub(super) display_share_recovery: DisplayShareRecovery,
    pub route: Route,
    pub session: SessionSnapshot,
    pub session_running: bool,
    pub(super) compact_meeting: bool,
    meeting_audio_revision: u64,
    audio_retry_revision: u64,
    pub probe_tick: Option<usize>,
    pub preparation: Option<Preparation>,
    pub(super) local_answers: Option<LocalAnswers>,
    pub(super) api_answers: Option<ApiAnswers>,
    pub(super) custom_answers: CustomAnswers,
    pub(super) chatgpt_settings: ChatGptSettingsPanel,
    pub(super) grok_build_settings: GrokBuildSettingsPanel,
    pub(super) cloud_speech: CloudSpeechPanel,
    pub(super) hint_shortcut: HintShortcutPanel,
    pub(super) panel_opacity: PanelOpacitySettings,
    pub(super) text_size: TextSizeSettings,
    pub(super) answer_language: AnswerLanguageSettings,
    pub(super) meeting_context: MeetingContextPanel,
    pub(super) update_notice: Option<UpdateNotice>,
    pub(super) screen_picker: ScreenPicker,
    pub(super) presentation_picker: PresentationPicker,
    end_confirmation: Option<EndConfirmation>,
    last_diagnostics_request: u64,
    diagnostics_pending: Option<PendingDiagnostics>,
    diagnostics_result: Option<Result<(), TranscriptExportError>>,
    scroll: ScrollHandle,
    pub(super) send: UnboundedSender<Message>,
}

pub(super) struct SettingsSurface {
    pub(super) id: WindowId,
    pub(super) answer_options: Option<answer_models_settings::SavedOptions>,
    pub(super) accessibility: Option<Weak<MeetingAccessibility>>,
    pub(super) instructions_slot: Option<InstructionsSlot>,
    pub(super) scope: SettingsScope,
    pub(super) section: SettingsSection,
    pub(super) sharing: SharingPreparation,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DiagnosticsOrigin {
    Primary,
    Settings(WindowId),
}

struct PendingDiagnostics {
    origin: DiagnosticsOrigin,
    export: DiagnosticsExport,
}

impl PanelView {
    pub fn new(
        snapshot: &PanelSnapshot,
        session: SessionSnapshot,
        session_running: bool,
        mut preparation: Option<Preparation>,
        connections: SavedConnections,
        hint_shortcut: Option<HintShortcutState>,
        meeting_context: Option<MeetingContextSettings>,
        send: UnboundedSender<Message>,
    ) -> Self {
        let scroll = ScrollHandle::new();
        scroll.set_offset(point(px(0.0), px(snapshot.scroll.min(0.0))));
        if let Some(prep) = &mut preparation {
            prep.transcription_only = snapshot.transcription_only && !session.capture_ready;
        }
        Self {
            actions: None,
            selection: None,
            provider_fields: Default::default(),
            position_locked: false,
            position_saving: false,
            position_error: false,
            accessibility: None,
            settings: None,
            settings_error: false,
            display_share_recovery: DisplayShareRecovery::default(),
            route: if session_running && session.transcription_only {
                Route::Transcript
            } else {
                snapshot.route
            },
            session,
            session_running,
            compact_meeting: snapshot.compact && session_running && preparation.is_some(),
            meeting_audio_revision: 0,
            audio_retry_revision: 0,
            probe_tick: None,
            local_answers: preparation
                .as_ref()
                .map(|_| LocalAnswers::new(connections.local_answer)),
            api_answers: preparation
                .as_ref()
                .map(|_| ApiAnswers::new(connections.api_answer)),
            custom_answers: CustomAnswers::new(connections.custom_answer),
            chatgpt_settings: ChatGptSettingsPanel::new(connections.chatgpt_answer),
            grok_build_settings: GrokBuildSettingsPanel::new(connections.grok_build_answer),
            cloud_speech: CloudSpeechPanel::new(connections.cloud_speech),
            hint_shortcut: HintShortcutPanel::new(hint_shortcut),
            panel_opacity: PanelOpacitySettings::default(),
            text_size: TextSizeSettings::default(),
            answer_language: AnswerLanguageSettings::default(),
            meeting_context: MeetingContextPanel::new(meeting_context),
            update_notice: None,
            screen_picker: ScreenPicker::default(),
            presentation_picker: PresentationPicker::default(),
            preparation,
            end_confirmation: None,
            last_diagnostics_request: 0,
            diagnostics_pending: None,
            diagnostics_result: None,
            scroll,
            send,
        }
    }

    pub(super) fn plan_settings_open(&self) -> bool {
        self.chatgpt_settings.open || self.grok_build_settings.open
    }

    pub(super) fn choose_text_size(&mut self, selected: u8) -> Option<u8> {
        let settings = &mut self.text_size;
        if self.session_running
            || !self.hint_shortcut.open
            || settings.saving
            || settings.error == Some(TextSizeError::ReloadRequired)
            || selected == settings.saved
            || !TEXT_SIZE_PERCENT_CHOICES.contains(&selected)
        {
            return None;
        }
        settings.saving = true;
        settings.error = None;
        Some(settings.saved)
    }

    pub(super) fn uses_large_text(&self) -> bool {
        self.text_size.saved > DEFAULT_TEXT_SIZE_PERCENT
    }

    pub(super) fn settings_language(&self) -> MeetingLanguage {
        self.preparation
            .as_ref()
            .map_or(MeetingLanguage::English, |prep| {
                prep.choices.interface_language
            })
    }

    pub(super) fn can_open_settings(&self) -> bool {
        !self.session_running
            && self.hint_shortcut.state.is_some()
            && self.diagnostics_pending.is_none()
            && self.can_open_plan_settings()
    }

    pub(super) fn can_open_meeting_privacy(&self) -> bool {
        !self.compact_meeting && self.can_collapse_meeting() && self.can_open_plan_settings()
    }

    pub(super) fn can_open_meeting_answer_language(&self) -> bool {
        self.can_open_meeting_privacy() && self.session.active_session_id().is_some()
    }

    pub(super) fn setup_choices_active(&self, origin: ModelControlOrigin) -> bool {
        let Some(prep) = self.preparation.as_ref() else {
            return false;
        };
        if self.session_running || self.diagnostics_in_progress() || prep.submitting {
            return false;
        }
        match (origin, self.settings.as_ref()) {
            (ModelControlOrigin::Preparation, None) => {
                prep.is_preparing()
                    && !self.plan_settings_open()
                    && !self.cloud_speech.open
                    && !self.cloud_speech.awaiting_consent()
                    && !self.meeting_context.is_open()
                    && !self.custom_answers.open
                    && !self.local_answers.as_ref().is_some_and(|local| local.open)
                    && !self.api_answers.as_ref().is_some_and(|api| api.open)
            }
            (ModelControlOrigin::Settings(id), Some(settings)) => {
                settings.id == id
                    && matches!(settings.scope, SettingsScope::Preparation)
                    && settings.section == SettingsSection::SoundAndSpeech
            }
            _ => false,
        }
    }

    pub(super) fn model_control(&self, origin: ModelControlOrigin) -> Option<ModelControl> {
        if self.cloud_speech.saved.is_some() || !self.setup_choices_active(origin) {
            return None;
        }
        let prep = self.preparation.as_ref()?;
        prep.model
            .as_ref()?
            .control(origin, prep.local_speech_busy())
    }

    pub(super) fn renew_model_controls(&mut self) {
        if let Some(model) = self
            .preparation
            .as_mut()
            .and_then(|prep| prep.model.as_mut())
        {
            model.renew_controls();
        }
    }

    pub(super) fn can_prepare_display_share(&self) -> bool {
        self.end_confirmation.is_none()
            && !self.diagnostics_in_progress()
            && self.display_share_recovery.verified()
    }

    pub(super) fn can_close_settings(&self) -> bool {
        !self.text_size.saving
            && !self.answer_language.is_saving()
            && !self
                .preparation
                .as_ref()
                .is_some_and(|prep| prep.next_whisper_language.is_saving())
            && self
                .settings
                .as_ref()
                .is_none_or(|settings| settings.sharing != SharingPreparation::Pending)
    }

    pub(super) fn can_edit_answer_models(&self, id: WindowId) -> bool {
        !self.session_running
            && !self.diagnostics_in_progress()
            && !self.answer_settings_require_reload()
            && self.can_close_settings()
            && self.settings.as_ref().is_some_and(|settings| {
                settings.id == id
                    && matches!(settings.scope, SettingsScope::Preparation)
                    && settings.section == SettingsSection::AnswerModels
            })
    }

    pub(super) fn answer_language_control(
        &self,
        id: WindowId,
        selected: MeetingLanguage,
    ) -> Option<AnswerLanguageControl> {
        if self.end_confirmation.is_some()
            || self.diagnostics_in_progress()
            || !self.can_close_settings()
            || !self.settings.as_ref().is_some_and(|settings| {
                settings.id == id
                    && settings.scope.allows_answer_language(self.session_running)
                    && settings.section == SettingsSection::AnswerModels
            })
            || (self.session_running && self.session.active_session_id().is_none())
        {
            return None;
        }
        self.answer_language.control(id, selected)
    }

    fn local_whisper_preparation(&self) -> Option<&Preparation> {
        let prep = self.preparation.as_ref()?;
        let DesktopLocalSpeechModel::Whisper { model_id } = &prep.local_speech else {
            return None;
        };
        (self.cloud_speech.saved.is_none()
            && WHISPER_ENGINE_LINKED
            && prep.choices.speech_language.is_some()
            && whisper_models()
                .is_ok_and(|models| models.iter().any(|model| model.manifest().id == *model_id)))
        .then_some(prep)
    }

    pub(super) fn next_whisper_language_control(
        &self,
        id: WindowId,
        selected: WhisperLanguage,
    ) -> Option<WhisperLanguageControl> {
        if !self.session_running
            || self.session.active_session_id().is_none()
            || self.end_confirmation.is_some()
            || self.diagnostics_in_progress()
            || !self.can_close_settings()
            || !self.settings.as_ref().is_some_and(|settings| {
                settings.id == id
                    && matches!(settings.scope, SettingsScope::MeetingAnswerLanguage)
                    && settings.section == SettingsSection::AnswerModels
            })
        {
            return None;
        }
        let prep = self.local_whisper_preparation()?;
        prep.next_whisper_language
            .control(id, prep.choices.speech_language.as_deref()?, selected)
    }

    pub(super) fn can_open_plan_settings(&self) -> bool {
        !self.hint_shortcut.open
            && !self.plan_settings_open()
            && !self.custom_answers.open
            && !self.custom_answers.busy()
            && !self.meeting_context.is_open()
            && self
                .preparation
                .as_ref()
                .is_some_and(|prep| !prep.submitting)
            && !self.cloud_speech.open
            && !self.cloud_speech.awaiting_consent()
            && !self.local_answers.as_ref().is_some_and(|local| local.open)
            && !self.api_answers.as_ref().is_some_and(|api| api.open)
    }

    pub(super) fn answer_route_selection(&self) -> AnswerRouteSelection {
        AnswerRouteSelection {
            local_answer: self
                .local_answers
                .as_ref()
                .and_then(|pane| pane.saved.clone()),
            api_answer: self
                .api_answers
                .as_ref()
                .and_then(|pane| pane.saved.clone()),
            custom_answer: self.custom_answers.saved.clone(),
            chatgpt_answer: self.chatgpt_settings.selected().and_then(|saved| {
                Some(ChatGptPlanAnswerSettings {
                    account_id: saved.account_id.parse().ok()?,
                    model_slug: saved.model_slug.clone(),
                })
            }),
            grok_build_answer: self.grok_build_settings.selected().cloned(),
        }
    }

    pub(super) fn has_answer_connection(&self) -> bool {
        let selection = self.answer_route_selection();
        !self.answer_settings_require_reload()
            && (selection.local_answer.is_some()
                || selection.api_answer.is_some()
                || selection.custom_answer.is_some()
                || selection.chatgpt_answer.is_some()
                || selection.grok_build_answer.is_some())
    }

    pub fn scroll_offset(&self) -> f32 {
        self.scroll.offset().y.into()
    }

    pub fn select_route(&mut self, route: Route) {
        if std::mem::discriminant(&self.route) != std::mem::discriminant(&route) {
            self.route = route;
            self.selection = None;
            self.audio_retry_revision = self.audio_retry_revision.wrapping_add(1);
            // A queued scroll-to-bottom targets the old route's next layout.
            self.scroll = ScrollHandle::new();
            self.jump_to_latest();
        }
    }

    pub(super) fn jump_to_latest(&mut self) -> bool {
        if matches!(self.route, Route::Transcript)
            && !self.compact_meeting
            && !self.screen_picker.is_open()
            && self.end_confirmation.is_none()
        {
            self.selection = None;
            self.scroll.scroll_to_bottom();
            return true;
        }
        false
    }

    pub(super) fn reset_scroll(&self) {
        self.scroll.set_offset(point(px(0.0), px(0.0)));
    }

    pub(super) fn screen_context_route(&self) -> Option<&ScreenContextRoute> {
        if self.session_running
            && !self.session.transcription_only
            && self.end_confirmation.is_none()
        {
            self.session.screen_context.as_ref()
        } else {
            None
        }
    }

    pub(super) fn can_quick_actions(&self) -> bool {
        self.session_running
            && !self.session.transcription_only
            && self.preparation.is_some()
            && matches!(self.session.status.as_str(), "Running" | "Recovering")
            && self.end_confirmation.is_none()
            && !self.screen_picker.blocks_questions()
    }

    pub(super) fn question_session(&self) -> Option<Uuid> {
        self.session
            .active_session_id()
            .and_then(|id| id.parse().ok())
    }

    pub(super) fn can_submit_draft(&self, session: Option<Uuid>) -> bool {
        self.session_running
            && !self.session.transcription_only
            && !self.compact_meeting
            && self.end_confirmation.is_none()
            && !self.screen_picker.blocks_questions()
            && (self.preparation.is_none() || session.is_some())
            && matches!(self.session.status.as_str(), "Running" | "Recovering")
            && session == self.question_session()
    }

    pub(super) fn can_collapse_meeting(&self) -> bool {
        self.session_running
            && self.preparation.is_some()
            && self.end_confirmation.is_none()
            && self.diagnostics_pending.is_none()
            && !self.screen_picker.is_open()
            && !self.presentation_picker.is_open()
    }

    pub(super) fn meeting_audio_control(
        &self,
        action: MeetingAudioAction,
    ) -> Option<MeetingAudioControl> {
        if !self.session_running
            || self.settings.is_some()
            || (action != MeetingAudioAction::RevokeCloudSpeech
                && (self.compact_meeting || !self.can_collapse_meeting()))
        {
            return None;
        }
        Some(MeetingAudioControl {
            session: action.session_id(&self.session)?.parse().ok()?,
            action,
            revision: self.meeting_audio_revision,
            power_revision: if action == MeetingAudioAction::RevokeCloudSpeech {
                0
            } else {
                self.session.power_revision
            },
            compact: self.compact_meeting,
        })
    }

    pub(super) fn meeting_audio_retry_control(
        &self,
        source: MeetingAudioSource,
    ) -> Option<MeetingAudioRetryControl> {
        if !self.session_running
            || self.preparation.is_none()
            || self.settings.is_some()
            || self.compact_meeting
            || self.end_confirmation.is_some()
            || self.diagnostics_pending.is_some()
            || self.screen_picker.is_open()
        {
            return None;
        }
        let session_id = self.session.active_session_id()?;
        self.session
            .audio_source_retries
            .iter()
            .find(|retry| retry.source == source && retry.session_id == session_id)?;
        Some(MeetingAudioRetryControl {
            session: session_id.parse().ok()?,
            source,
            revision: self.audio_retry_revision,
        })
    }

    fn can_control_answer(&self) -> bool {
        self.session_running
            && !self.session.transcription_only
            && matches!(self.route, Route::Answer)
            && self.end_confirmation.is_none()
            && !self.presentation_picker.is_open()
            && !self.screen_picker.blocks_questions()
    }

    pub(super) fn can_stop_answer(&self, generation: AnswerGenerationId) -> bool {
        self.can_control_answer() && self.session.answer_controls.stop == Some(generation)
    }

    pub(super) fn answer_control(&self, action: AnswerAction) -> Option<AnswerControl> {
        if !self.can_control_answer()
            || self.compact_meeting
            || self.session.system_paused
            || self.diagnostics_pending.is_some()
            || self.screen_picker.is_open()
            || (action == AnswerAction::Clear && self.session.answer_controls.stop.is_some())
            || (action != AnswerAction::Copy && self.session.status == "Paused")
            || !matches!(
                self.session.status.as_str(),
                "Running" | "Paused" | "Recovering"
            )
        {
            return None;
        }
        let controls = self.session.answer_controls;
        let generation = controls.displayed?;
        action
            .available(&self.session.answer, controls.frozen, controls.can_detail)
            .then_some(AnswerControl::Displayed(action, generation))
    }

    pub(super) fn can_retry_answer(&self, retry: AnswerRetry) -> bool {
        self.can_control_answer()
            && !self.session.answer_controls.frozen
            && matches!(self.session.status.as_str(), "Running" | "Recovering")
            && self.session.answer_controls.retry == Some(retry)
            && (!matches!(retry, AnswerRetry::Screen(_)) || self.screen_context_route().is_some())
    }

    pub(super) fn presentation_status(&self) -> Option<&PresentationStatus> {
        if self.session_running && self.end_confirmation.is_none() {
            self.session.presentation.as_ref()
        } else {
            None
        }
    }

    pub(super) fn presentation_answer_id(&self) -> Option<&str> {
        if !matches!(self.route, Route::Answer)
            || self.screen_picker.is_open()
            || self.session.answer.trim().is_empty()
        {
            return None;
        }
        self.presentation_status()
            .filter(|status| status.phase == PresentationPhase::Live)
            .and_then(|status| status.current_answer_id.as_deref())
    }

    fn action(
        &self,
        id: &'static str,
        label: impl Into<SharedString>,
        action: ShellAction,
    ) -> Stateful<Div> {
        let send = self.send.clone();
        button(id, label, false).on_click(move |_: &ClickEvent, _: &mut Window, _: &mut App| {
            let _ = send.send(Message::Action(action.clone()));
        })
    }

    fn answer_action(
        &self,
        id: &'static str,
        label: &'static str,
        action: AnswerControl,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        button(id, label, false)
            .on_click(cx.listener(move |view, _, _, _| {
                let _ = view.send.send(action.message());
            }))
            .relative()
            .when_some(accessibility, |button, accessibility| {
                button.child(accessibility.answer_marker(label, action))
            })
    }

    fn answer_controls(
        &self,
        language: MeetingLanguage,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let stop = self
            .session
            .answer_controls
            .stop
            .filter(|generation| self.can_stop_answer(*generation));
        let retry = self
            .session
            .answer_controls
            .retry
            .filter(|retry| self.can_retry_answer(*retry));
        let mut displayed = AnswerAction::ALL
            .into_iter()
            .filter_map(|action| {
                let control = self.answer_control(action)?;
                let (english, russian) = action.name();
                Some(self.answer_action(
                    action.id(),
                    text(language, english, russian),
                    control,
                    accessibility,
                    cx,
                ))
            })
            .peekable();
        if stop.is_none() && retry.is_none() && displayed.peek().is_none() {
            return None;
        }
        let tr = |english, russian| text(language, english, russian);
        Some(
            div()
                .flex()
                .flex_wrap()
                .flex_none()
                .gap_2()
                .when_some(stop, |controls, generation| {
                    controls.child(self.answer_action(
                        "answer-stop",
                        tr("Stop answer", "Остановить ответ"),
                        AnswerControl::Stop(generation),
                        accessibility,
                        cx,
                    ))
                })
                .when_some(retry, |controls, retry| {
                    let label = match retry {
                        AnswerRetry::Text(_) => tr("Retry", "Повторить"),
                        AnswerRetry::Screen(_) => {
                            tr("Retry with a new frame", "Повторить с новым кадром")
                        }
                    };
                    controls.child(self.answer_action(
                        "answer-retry",
                        label,
                        AnswerControl::Retry(retry),
                        accessibility,
                        cx,
                    ))
                })
                .children(displayed),
        )
    }

    pub fn update_session(&mut self, running: bool, snapshot: SessionSnapshot) -> bool {
        if running {
            self.cloud_speech.cancel_start();
            if !self.session_running {
                self.settings_error = false;
            }
        }
        self.presentation_picker
            .update_session(snapshot.presentation.as_ref().filter(|_| running));
        let export_expired = matches!(&self.end_confirmation,
            Some(EndConfirmation::ChoosingDestination { export, .. })
                if snapshot.export_session_id(&export.document) != Some(export.session_id.as_str())
        );
        if !running {
            self.end_confirmation = None;
        } else if export_expired {
            self.end_confirmation = Some(EndConfirmation::confirm(Some(
                TranscriptExportError::Unavailable,
            )));
        } else {
            match &mut self.end_confirmation {
                Some(EndConfirmation::Confirm { revision, .. })
                    if self.session.transcript_export_id != snapshot.transcript_export_id
                        || self.session.summary_export != snapshot.summary_export =>
                {
                    // An action sampled for an older document cannot select its replacement.
                    *revision = Uuid::new_v4();
                }
                _ => {}
            }
        }
        if let Some(prep) = &mut self.preparation {
            if running && !self.session_running {
                prep.session_started();
            } else if !running && self.session_running {
                prep.session_ended();
            }
            if !running {
                prep.submitting = false;
            }
        }
        if running
            && snapshot.transcription_only
            && (!self.session_running || !self.session.transcription_only)
        {
            self.select_route(Route::Transcript);
        } else if !running && self.session_running && self.preparation.is_some() {
            self.select_route(Route::Answer);
        }
        if self.session.diagnostics_session_id != snapshot.diagnostics_session_id
            || self.session.status != snapshot.status
            || self.session.cloud_speech_active != snapshot.cloud_speech_active
            || [
                MeetingAudioSource::Microphone,
                MeetingAudioSource::SystemAudio,
            ]
            .into_iter()
            .any(|source| self.session.source_action(source) != snapshot.source_action(source))
        {
            self.meeting_audio_revision = self.meeting_audio_revision.wrapping_add(1);
        }
        if self.session.audio_source_retries != snapshot.audio_source_retries {
            self.audio_retry_revision = self.audio_retry_revision.wrapping_add(1);
        }
        self.reconcile_selection(running, &snapshot);
        if running
            && self.selection.is_none()
            && self.session.transcript != snapshot.transcript
            && self.scroll.offset().y + self.scroll.max_offset().height <= px(1.0)
        {
            // Follow new words only when the reader was already at the bottom.
            self.jump_to_latest();
        }
        self.session = snapshot;
        self.session_running = running;
        !running || export_expired
    }

    fn diagnostics_owner(&self, origin: DiagnosticsOrigin) -> Option<DiagnosticsOwner> {
        let preparation = self.preparation.as_ref()?;
        if let DiagnosticsOrigin::Settings(id) = origin {
            return (!self.session_running
                && !preparation.submitting
                && self.settings.as_ref().is_some_and(|settings| {
                    settings.id == id && settings.section == SettingsSection::Diagnostics
                }))
            .then_some(DiagnosticsOwner::Preparation);
        }
        if self.settings.is_some() {
            return None;
        }
        if self.session_running {
            if self.end_confirmation.is_some()
                || self.screen_picker.is_open()
                || self.presentation_picker.is_open()
            {
                return None;
            }
            return self
                .session
                .diagnostics_session_id
                .as_ref()
                .map(|session_id| DiagnosticsOwner::Session {
                    session_id: session_id.clone(),
                });
        }
        (!preparation.submitting
            && !self.hint_shortcut.open
            && !self.plan_settings_open()
            && !self.custom_answers.open
            && !self.meeting_context.is_open()
            && !self.cloud_speech.open
            && !self.cloud_speech.awaiting_consent()
            && !self.local_answers.as_ref().is_some_and(|local| local.open)
            && !self.api_answers.as_ref().is_some_and(|api| api.open))
        .then_some(DiagnosticsOwner::Preparation)
    }

    pub(super) fn choose_diagnostics(
        &mut self,
        origin: DiagnosticsOrigin,
    ) -> Option<(u64, DiagnosticsOwner, MeetingLanguage)> {
        if self.diagnostics_pending.is_some() {
            return None;
        }
        let owner = self.diagnostics_owner(origin)?;
        let language = self.preparation.as_ref()?.choices.interface_language;
        let request_id = self.last_diagnostics_request.checked_add(1)?;
        self.last_diagnostics_request = request_id;
        self.diagnostics_result = None;
        self.diagnostics_pending = Some(PendingDiagnostics {
            origin,
            export: DiagnosticsExport {
                request_id,
                owner: owner.clone(),
                destination: String::new(),
            },
        });
        Some((request_id, owner, language))
    }

    pub(super) fn diagnostics_destination(
        &mut self,
        request_id: u64,
        result: Result<Option<String>, TranscriptExportError>,
    ) -> Option<DiagnosticsExport> {
        let origin = self.diagnostics_origin(request_id)?;
        let owner = self.diagnostics_owner(origin);
        let request = self
            .diagnostics_pending
            .as_mut()
            .map(|request| &mut request.export)
            .filter(|request| request.destination.is_empty())?;
        if owner.as_ref() != Some(&request.owner) {
            self.cancel_diagnostics();
            return None;
        }
        match result {
            Ok(Some(destination)) => {
                request.destination = destination;
                Some(request.clone())
            }
            Ok(None) => {
                self.cancel_diagnostics();
                None
            }
            Err(error) => {
                self.cancel_diagnostics();
                self.diagnostics_result = Some(Err(error));
                None
            }
        }
    }

    pub(super) fn preparation_diagnostics_path(&self, request_id: u64) -> Option<&str> {
        let request = self.diagnostics_pending.as_ref()?;
        let export = &request.export;
        (export.request_id == request_id
            && !export.destination.is_empty()
            && export.owner == DiagnosticsOwner::Preparation
            && self.diagnostics_owner(request.origin) == Some(DiagnosticsOwner::Preparation))
        .then_some(export.destination.as_str())
    }

    pub(super) fn diagnostics_origin(&self, request_id: u64) -> Option<DiagnosticsOrigin> {
        self.diagnostics_pending
            .as_ref()
            .and_then(|request| (request.export.request_id == request_id).then_some(request.origin))
    }

    pub(super) fn cancel_settings_diagnostics(&mut self, id: WindowId) {
        if self
            .diagnostics_pending
            .as_ref()
            .is_some_and(|request| request.origin == DiagnosticsOrigin::Settings(id))
        {
            self.cancel_diagnostics();
        }
    }

    pub(super) fn diagnostics_result(&mut self, reply: DiagnosticsReply) {
        if self.diagnostics_pending.as_ref().is_some_and(|request| {
            request.export.request_id == reply.request_id && !request.export.destination.is_empty()
        }) {
            self.diagnostics_pending = None;
            self.diagnostics_result = Some(reply.result);
        }
    }

    pub(super) fn cancel_diagnostics(&mut self) -> bool {
        self.diagnostics_pending.take().is_some()
    }

    pub(super) fn diagnostics_in_progress(&self) -> bool {
        self.diagnostics_pending.is_some()
    }

    pub(super) fn cancel_stale_diagnostics(&mut self) -> bool {
        self.diagnostics_pending.as_ref().is_some_and(|request| {
            self.diagnostics_owner(request.origin).as_ref() != Some(&request.export.owner)
        }) && self.cancel_diagnostics()
    }

    fn diagnostics_controls(
        &self,
        language: MeetingLanguage,
        origin: DiagnosticsOrigin,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let tr = |english, russian| text(language, english, russian);
        let status = self.diagnostics_result.map(|result| match result {
            Ok(()) => tr("Report saved.", "Отчёт сохранён."),
            Err(TranscriptExportError::Unavailable) => tr(
                "Diagnostics are unavailable for this window.",
                "Диагностика недоступна для этого окна.",
            ),
            Err(TranscriptExportError::Destination) => {
                tr("Choose a JSON file.", "Выберите файл JSON.")
            }
            Err(TranscriptExportError::ManagedDestination) => tr(
                "Choose a folder outside Freely's model and temporary files.",
                "Выберите папку вне каталогов моделей и временных файлов Freely.",
            ),
            Err(TranscriptExportError::WriteFailed) => tr(
                "The report could not be saved.",
                "Не удалось сохранить отчёт.",
            ),
        });
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .flex_none()
            .when_else(
                self.diagnostics_in_progress(),
                |row| {
                    row.child(diagnostics_status(
                        tr("Saving diagnostics…", "Сохраняем диагностику…"),
                        accessibility,
                    ))
                },
                |row| {
                    row.child(
                        button(
                            "save-diagnostics",
                            tr("Save diagnostics", "Сохранить диагностику"),
                            false,
                        )
                        .on_click(cx.listener(move |view, _, _, _| {
                            let _ = view.send.send(Message::ChooseDiagnostics(origin));
                        }))
                        .relative()
                        .when_some(accessibility, |button, frame| {
                            button.child(frame.diagnostics_marker(
                                tr("Save diagnostics", "Сохранить диагностику"),
                                origin,
                            ))
                        }),
                    )
                },
            )
            .when_some(
                status.filter(|_| !self.diagnostics_in_progress()),
                |row, status| row.child(diagnostics_status(status, accessibility)),
            )
    }

    pub(super) fn choose_end(
        &mut self,
        revision: Uuid,
        choice: EndChoice,
    ) -> Option<EndChoiceEffect> {
        if !self.session_running
            || self.compact_meeting
            || self.settings.is_some()
            || !matches!(&self.end_confirmation,
                Some(EndConfirmation::Confirm { revision: current, .. }) if *current == revision)
        {
            return None;
        }
        let (document, format) = match choice {
            EndChoice::SaveTranscript(format) => (ExportDocument::Transcript, format),
            EndChoice::SaveSummary(format) => (
                ExportDocument::Summary {
                    answer_id: self.session.summary_export.as_ref()?.answer_id.clone(),
                },
                format,
            ),
            EndChoice::EndWithoutSaving => {
                self.end_confirmation = Some(EndConfirmation::Ending);
                return Some(EndChoiceEffect::End);
            }
            EndChoice::Cancel => {
                self.end_confirmation = None;
                return Some(EndChoiceEffect::Cancelled);
            }
        };
        let language = self.preparation.as_ref()?.choices.interface_language;
        let session_id = self.session.export_session_id(&document)?.to_string();
        let export = TranscriptExport {
            session_id,
            document,
            format,
            language,
            destination: String::new(),
        };
        self.end_confirmation = Some(EndConfirmation::ChoosingDestination {
            revision,
            export: export.clone(),
        });
        Some(EndChoiceEffect::ChooseDestination(export))
    }

    pub(super) fn received_destination(
        &mut self,
        revision: Uuid,
        result: Result<Option<TranscriptExport>, TranscriptExportError>,
    ) -> Option<TranscriptExport> {
        let Some(EndConfirmation::ChoosingDestination {
            revision: current,
            export: pending,
        }) = &self.end_confirmation
        else {
            return None;
        };
        if revision != *current {
            return None;
        }
        match result {
            Ok(Some(export))
                if self.session_running
                    && pending.format == export.format
                    && pending.document == export.document
                    && pending.session_id == export.session_id
                    && self.session.export_session_id(&export.document)
                        == Some(export.session_id.as_str()) =>
            {
                self.end_confirmation = Some(EndConfirmation::Saving);
                Some(export)
            }
            Ok(Some(_)) => {
                self.end_confirmation = Some(EndConfirmation::confirm(Some(
                    TranscriptExportError::Unavailable,
                )));
                None
            }
            Ok(None) => {
                self.end_confirmation = Some(EndConfirmation::confirm(None));
                None
            }
            Err(error) => {
                self.end_confirmation = Some(EndConfirmation::confirm(Some(error)));
                None
            }
        }
    }

    pub(super) fn export_failed(&mut self, error: TranscriptExportError) {
        if matches!(self.end_confirmation, Some(EndConfirmation::Saving)) {
            self.end_confirmation = Some(EndConfirmation::confirm(Some(error)));
        }
    }

    pub(super) fn can_confirm_end(&self) -> bool {
        self.session_running && self.preparation.is_some() && self.end_confirmation.is_none()
    }

    pub(super) fn confirm_end(&mut self) {
        if self.can_confirm_end() {
            self.end_confirmation = Some(EndConfirmation::confirm(None));
        }
    }

    fn end_choice_button(
        &self,
        id: &'static str,
        label: &'static str,
        revision: Uuid,
        choice: EndChoice,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        button(id, label, false)
            .on_click(cx.listener(move |view, _, _, _| {
                let _ = view.send.send(Message::EndChoice(revision, choice));
            }))
            .relative()
            .when_some(accessibility, |button, frame| {
                button.child(frame.end_choice_marker(label, revision, choice))
            })
    }

    fn end_options(
        &self,
        state: &EndConfirmation,
        language: MeetingLanguage,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let tr = |english, russian| text(language, english, russian);
        let static_text = |target, label: String| {
            div()
                .relative()
                .when_some(accessibility, |row, frame| {
                    row.child(frame.marker(target, label.clone(), Some(label.clone())))
                })
                .child(label)
        };
        let panel = div().flex_none().flex().flex_col().gap_2();
        let status = |label: &str| static_text(Target::EndStatus, label.into());
        let (revision, error) = match state {
            EndConfirmation::Confirm { revision, error } => (*revision, error),
            EndConfirmation::ChoosingDestination { .. } => {
                return panel.child(status(tr(
                    "Choose where to save the file…",
                    "Выберите место сохранения…",
                )));
            }
            EndConfirmation::Saving => {
                return panel.child(status(tr("Saving file…", "Сохранение файла…")));
            }
            EndConfirmation::Ending => {
                return panel.child(status(tr("Ending meeting…", "Завершение встречи…")));
            }
        };
        let action = |id, label, choice| {
            self.end_choice_button(id, label, revision, choice, accessibility, cx)
        };
        let mut actions = div().flex().flex_wrap().gap_2();
        if self.session.transcript_export_id.is_some() {
            actions = actions
                .child(action(
                    "end-save-txt",
                    tr("Transcript TXT", "Транскрипт TXT"),
                    EndChoice::SaveTranscript(TranscriptExportFormat::Text),
                ))
                .child(action(
                    "end-save-markdown",
                    tr("Transcript Markdown", "Транскрипт Markdown"),
                    EndChoice::SaveTranscript(TranscriptExportFormat::Markdown),
                ));
        }
        if self.session.summary_export.is_some() {
            actions = actions
                .child(action(
                    "end-save-summary-txt",
                    tr("Summary TXT", "Итоги TXT"),
                    EndChoice::SaveSummary(TranscriptExportFormat::Text),
                ))
                .child(action(
                    "end-save-summary-markdown",
                    tr("Summary Markdown", "Итоги Markdown"),
                    EndChoice::SaveSummary(TranscriptExportFormat::Markdown),
                ));
        }
        let exportable =
            self.session.transcript_export_id.is_some() || self.session.summary_export.is_some();
        let message = error.map(|error| match error {
            TranscriptExportError::Unavailable => tr(
                "The selected document is unavailable. Check the meeting and try again.",
                "Выбранные данные недоступны. Проверьте состояние встречи и повторите попытку.",
            ),
            TranscriptExportError::Destination => tr(
                "Choose a file with the selected extension.",
                "Выберите файл с нужным расширением.",
            ),
            TranscriptExportError::ManagedDestination => tr(
                "Choose a folder outside Freely's model and temporary files.",
                "Выберите папку вне каталогов моделей и временных файлов Freely.",
            ),
            TranscriptExportError::WriteFailed => tr(
                "The file could not be saved. Choose a writable location.",
                "Не удалось сохранить файл. Выберите папку с правом записи.",
            ),
        });
        let prompt = if exportable {
            tr(
                "Save a file before ending?",
                "Сохранить файл перед завершением?",
            )
        } else {
            tr("End this meeting?", "Завершить встречу?")
        };
        panel
            .child(static_text(Target::EndPrompt, prompt.into()))
            .when_some(self.session.summary_export.as_ref(), |panel, summary| {
                panel.child(
                    static_text(
                        Target::EndSummary,
                        format!(
                            "{} · {}",
                            tr("Generated summary", "Сгенерированные итоги"),
                            summary.period_label
                        ),
                    )
                    .text_sm(),
                )
            })
            .when_some(message, |panel, message| {
                panel.child(status(message).text_color(rgb(colors().danger)))
            })
            .child(
                actions
                    .child(action(
                        "end-skip-save",
                        tr("End without saving", "Завершить без сохранения"),
                        EndChoice::EndWithoutSaving,
                    ))
                    .child(action(
                        "end-cancel",
                        tr("Cancel", "Отмена"),
                        EndChoice::Cancel,
                    )),
            )
    }
}

fn button(id: &'static str, label: impl Into<SharedString>, selected: bool) -> Stateful<Div> {
    // GPUI synthesizes a click on unmodified Enter or Space key-up for focused
    // controls. A second key-down handler can run the new action on a toggle.
    let control = div()
        .id(id)
        .tab_index(0)
        .h(scaled_length(28.0))
        .flex()
        .items_center()
        .px_3()
        .rounded(px(6.0))
        .cursor_pointer()
        .child(label.into());
    colors().style_control(control, selected)
}

fn diagnostics_status(status: &'static str, accessibility: Option<&AccessibilityFrame>) -> Div {
    div()
        .relative()
        .when_some(accessibility, |row, frame| {
            row.child(frame.marker(
                Target::DiagnosticsStatus,
                status.into(),
                Some(status.into()),
            ))
        })
        .child(status)
}

fn settings_control(
    id: &'static str,
    label: &'static str,
    selected: bool,
    action: Option<SettingsControl>,
    target: Target,
    accessibility: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    let control = button(id, label, selected)
        .h(scaled_length(28.0))
        .relative()
        .when_some(accessibility, |button, frame| {
            button.child(frame.settings_marker(target, label, action))
        });
    let Some(action) = action else {
        return control.tab_stop(false).cursor_default();
    };
    control.on_click(cx.listener(move |view, _, _, _| {
        let _ = view.send.send(action.message());
    }))
}

fn panel_surface() -> Div {
    div()
        .flex()
        .flex_col()
        .size_full()
        .rounded(px(12.0))
        .p(px(PANEL_INSET))
        .gap(px(PANEL_GAP))
        .text_color(rgb(colors().foreground))
        .tab_group()
        .on_key_down(|event: &KeyDownEvent, window, cx| {
            let key = &event.keystroke;
            if key.key == "tab"
                && !key.modifiers.platform
                && !key.modifiers.alt
                && !key.modifiers.control
            {
                cx.stop_propagation();
                if key.modifiers.shift {
                    window.focus_prev();
                } else {
                    window.focus_next();
                }
            }
        })
}

impl Render for PanelView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = colors();
        if let Some(settings) = self
            .settings
            .as_ref()
            .filter(|settings| settings.id == window.window_handle().window_id())
        {
            return self.render_settings(settings, cx);
        }
        let panel = if self.compact_meeting {
            self.render_compact_meeting(cx)
        } else {
            let size = window.viewport_size();
            let small_panel = size.width < px(720.0) || size.height < px(600.0);
            self.render_panel(small_panel, cx)
        };
        let root = if colors.needs_content_surface() {
            // Two eight-point insets retain the total sixteen-point inset
            // used by the native inputs above the GPUI content.
            div()
                .size_full()
                .p(px(PANEL_INSET / 2.0))
                .rounded(px(12.0))
                .bg(colors.panel_fill())
                .child(
                    panel
                        .p(px(PANEL_INSET / 2.0))
                        .min_h_0()
                        .bg(rgb(colors.panel)),
                )
        } else {
            panel.bg(colors.panel_fill())
        };
        root.relative().children(self.render_actions(window))
    }
}

impl PanelView {
    fn render_settings(&self, settings: &SettingsSurface, cx: &Context<Self>) -> Div {
        let language = self.settings_language();
        let tr = |english, russian| text(language, english, russian);
        let frame = settings.accessibility.clone().map(AccessibilityFrame::new);
        let id = settings.id;
        let send = self.send.clone();
        let allow_navigation = settings.sharing != SharingPreparation::Pending
            && !self.diagnostics_in_progress()
            && !self.text_size.saving
            && !self.answer_language.is_saving()
            && !self.meeting_context.is_open();
        let sections = [
            (
                "settings-interface",
                tr("Interface", "Интерфейс"),
                SettingsSection::Interface,
                Target::SettingsInterface,
            ),
            (
                "settings-sound-and-speech",
                tr("Sound and speech", "Звук и речь"),
                SettingsSection::SoundAndSpeech,
                Target::SettingsSoundAndSpeech,
            ),
            (
                "settings-answer-models",
                tr("Answer models", "Модели ответов"),
                SettingsSection::AnswerModels,
                Target::SettingsAnswerModels,
            ),
            (
                "settings-context-and-instructions",
                tr("Context and instructions", "Контекст и инструкции"),
                SettingsSection::ContextAndInstructions,
                Target::SettingsContextAndInstructions,
            ),
            (
                "settings-privacy",
                tr("Privacy", "Приватность"),
                SettingsSection::Privacy,
                Target::SettingsPrivacy,
            ),
            (
                "settings-diagnostics",
                tr("Diagnostics", "Диагностика"),
                SettingsSection::Diagnostics,
                Target::SettingsDiagnostics,
            ),
        ];
        let layout = panel_surface()
            .bg(rgb(colors().panel))
            .on_key_down(move |event: &KeyDownEvent, _, cx| {
                let key = &event.keystroke;
                if !event.is_held
                    && (key.key == "escape"
                        || (key.key == "w"
                            && key.modifiers.platform
                            && !key.modifiers.shift
                            && !key.modifiers.alt
                            && !key.modifiers.control))
                {
                    cx.stop_propagation();
                    let _ = send.send(Message::CloseSettingsWindow(id));
                }
            })
            .when(
                !matches!(settings.scope, SettingsScope::MeetingAnswerLanguage),
                |layout| {
                    layout.child(
                        div().flex().flex_wrap().gap_2().children(
                            sections
                                .into_iter()
                                .filter(|(_, _, section, _)| settings.scope.allows(*section))
                                .map(|(name, label, section, target)| {
                                    settings_control(
                                        name,
                                        label,
                                        section == settings.section,
                                        allow_navigation
                                            .then_some(SettingsControl::Select(id, section)),
                                        target,
                                        frame.as_ref(),
                                        cx,
                                    )
                                }),
                        ),
                    )
                },
            );
        match settings.section {
            SettingsSection::Interface => {
                layout.when_some(self.hint_shortcut.state, |layout, state| {
                    layout.child(hint_shortcut::render(
                        &self.hint_shortcut,
                        state,
                        &self.panel_opacity,
                        &self.text_size,
                        language,
                        frame.as_ref(),
                        cx,
                    ))
                })
            }
            SettingsSection::SoundAndSpeech => {
                layout.when_some(self.preparation.as_ref(), |layout, prep| {
                    layout.child(self.render_settings_speech(prep, id, frame.as_ref(), cx))
                })
            }
            SettingsSection::ContextAndInstructions => {
                layout.when_some(settings.instructions_slot.as_ref(), |layout, slot| {
                    let surface = meeting_context::ContextSurface {
                        id,
                        slot,
                        accessibility: frame.as_ref(),
                    };
                    let content = if self.meeting_context.is_open() {
                        meeting_context::render(&self.meeting_context, language, Some(surface), cx)
                    } else {
                        div()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .when_some(self.meeting_context.saved_preset(), |pane, preset| {
                                pane.child(format!(
                                    "{} · {}",
                                    tr("Saved preset", "Сохранённый пресет"),
                                    meeting_context::preset_label(preset, language)
                                ))
                            })
                            .when(self.meeting_context.custom_profile_selected(), |pane| {
                                pane.child(tr(
                                    "A custom profile is selected for the next meeting.",
                                    "Для следующей встречи выбран свой профиль.",
                                ))
                            })
                            .when(self.meeting_context.available(), |pane| {
                                pane.child(div().flex().child(meeting_context::context_control(
                                    "settings-edit-instructions",
                                    tr("Edit instructions", "Редактировать инструкции"),
                                    false,
                                    meeting_context::Action::Open,
                                    Some(surface),
                                    cx,
                                )))
                                .child(div().flex().child(meeting_context::context_control(
                                    "settings-edit-profiles",
                                    tr("Custom profiles", "Свои профили"),
                                    false,
                                    meeting_context::Action::OpenProfiles,
                                    Some(surface),
                                    cx,
                                )))
                            })
                    };
                    layout.child(
                        div()
                            .id("settings-context-content")
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(content),
                    )
                })
            }
            SettingsSection::AnswerModels
                if matches!(settings.scope, SettingsScope::MeetingAnswerLanguage) =>
            {
                layout.child(
                    div()
                        .id("settings-next-meeting-languages")
                        .flex()
                        .flex_col()
                        .gap_4()
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .child(answer_models_settings::render_answer_language(
                            self,
                            id,
                            true,
                            frame.as_ref(),
                            cx,
                        ))
                        .when_some(self.local_whisper_preparation(), |pane, prep| {
                            pane.child(whisper_language::render(
                                self,
                                prep,
                                id,
                                true,
                                frame.as_ref(),
                                cx,
                            ))
                        }),
                )
            }
            SettingsSection::AnswerModels => {
                layout.child(answer_models_settings::render(self, id, frame.as_ref(), cx))
            }
            SettingsSection::Privacy => {
                let recovery = self.display_share_recovery;
                let unlock = DISPLAY_SHARE_UNLOCK_SHORTCUT.label();
                let show = DISPLAY_SHARE_SHOW_SHORTCUT.label();
                let recovery_text = match language {
                    MeetingLanguage::English => format!(
                        "After sharing, press {unlock} to unlock Freely. Then press {show} to show its windows."
                    ),
                    MeetingLanguage::Russian => format!(
                        "После показа нажмите {unlock}, чтобы снять блокировку Freely. Затем нажмите {show}, чтобы открыть его окна."
                    ),
                };
                let status = match settings.sharing {
                    SharingPreparation::Available if recovery.verified() => tr(
                        "Both recovery shortcuts work. You can now hide Freely.",
                        "Оба сочетания проверены. Теперь можно скрыть Freely.",
                    ),
                    SharingPreparation::Available
                        if recovery.checking && recovery.shortcuts_available =>
                    {
                        tr(
                            "Press both shortcuts now to test them.",
                            "Нажмите оба сочетания, чтобы проверить их.",
                        )
                    }
                    SharingPreparation::Available if recovery.checking => tr(
                        "Enable Freely shortcuts in macOS to verify recovery.",
                        "Разрешите горячие клавиши Freely в macOS, чтобы проверить возврат.",
                    ),
                    SharingPreparation::Available => tr(
                        "Test the recovery shortcuts before hiding Freely.",
                        "Проверьте сочетания для возврата, прежде чем скрывать Freely.",
                    ),
                    SharingPreparation::Pending => tr("Hiding Freely…", "Скрываем Freely…"),
                    SharingPreparation::Failed => tr(
                        "Freely could not enable the display sharing lock. Try again.",
                        "Не удалось включить блокировку для показа экрана. Повторите попытку.",
                    ),
                };
                layout.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .relative()
                                .when_some(frame.as_ref(), |row, frame| {
                                    row.child(frame.marker(
                                        Target::SettingsPrivacyStatus,
                                        status.into(),
                                        Some(format!("{status} {recovery_text}")),
                                    ))
                                })
                                .child(status),
                        )
                        .child(recovery_text)
                        .when(recovery.checking && !recovery.shortcuts_available, |pane| {
                            pane.child(settings_control(
                                "settings-enable-sharing-recovery",
                                tr("Enable shortcuts", "Включить горячие клавиши"),
                                false,
                                Some(SettingsControl::EnablePrivacyRecovery(id)),
                                Target::SettingsEnablePrivacyRecovery,
                                frame.as_ref(),
                                cx,
                            ))
                        })
                        .when(!recovery.checking, |pane| {
                            pane.child(settings_control(
                                "settings-test-sharing-recovery",
                                tr(
                                    "Test recovery shortcuts",
                                    "Проверить сочетания для возврата",
                                ),
                                false,
                                Some(SettingsControl::TestPrivacyRecovery(id)),
                                Target::SettingsTestPrivacyRecovery,
                                frame.as_ref(),
                                cx,
                            ))
                        })
                        .when(
                            self.can_prepare_display_share()
                                && settings.sharing != SharingPreparation::Pending,
                            |pane| {
                                pane.child(div().flex().child(settings_control(
                                    "settings-hide-for-sharing",
                                    tr(
                                        "Hide Freely for display sharing",
                                        "Скрыть Freely для показа экрана",
                                    ),
                                    false,
                                    Some(SettingsControl::HideForSharing(id)),
                                    Target::SettingsHideForSharing,
                                    frame.as_ref(),
                                    cx,
                                )))
                            },
                        ),
                )
            }
            SettingsSection::Diagnostics => layout
                .child(tr(
                    "Save a JSON report with Freely's status and timings.",
                    "Сохраните статус и замеры Freely в формате JSON.",
                ))
                .child(self.diagnostics_controls(
                    language,
                    DiagnosticsOrigin::Settings(id),
                    frame.as_ref(),
                    cx,
                )),
        }
    }

    fn render_settings_speech(
        &self,
        prep: &Preparation,
        id: WindowId,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let language = prep.choices.interface_language;
        let tr = |english, russian| text(language, english, russian);
        let local = self.cloud_speech.saved.is_none();
        let whisper = matches!(prep.local_speech, DesktopLocalSpeechModel::Whisper { .. });
        div()
            .id("settings-speech-controls")
            .flex()
            .flex_col()
            .gap_3()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(tr(
                "Sources and speech language apply when you start the next meeting.",
                "Источники и язык распознавания применятся при запуске следующей встречи.",
            ))
            .when(local && !whisper, |pane| {
                pane.child(tr(
                    "Parakeet detects the spoken language automatically.",
                    "Parakeet автоматически определяет язык речи.",
                ))
            })
            .when(local && whisper, |pane| {
                pane.child(whisper_language::render(
                    self,
                    prep,
                    id,
                    false,
                    accessibility,
                    cx,
                ))
            })
            .child(preparation::sound_and_speech_options(
                prep,
                self,
                id,
                accessibility,
                cx,
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(settings_control(
                        "settings-refresh-sources",
                        tr("Refresh sources", "Обновить источники"),
                        false,
                        Some(SettingsControl::RefreshSpeechSources(id)),
                        Target::SettingsRefreshSpeechSources,
                        accessibility,
                        cx,
                    ))
                    .child(settings_control(
                        "settings-configure-cloud-speech",
                        tr("Configure cloud speech", "Настроить облачную речь"),
                        false,
                        Some(SettingsControl::ConfigureCloudSpeech(id)),
                        Target::SettingsConfigureCloudSpeech,
                        accessibility,
                        cx,
                    )),
            )
    }

    fn meeting_panel_control(
        &self,
        id: &'static str,
        label: &'static str,
        control: MeetingPanelControl,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let selected = match control {
            MeetingPanelControl::SelectRoute(Route::Answer) => {
                matches!(self.route, Route::Answer) && !self.presentation_picker.is_open()
            }
            MeetingPanelControl::SelectRoute(Route::Transcript) => {
                matches!(self.route, Route::Transcript)
            }
            _ => false,
        };
        button(id, label, selected)
            .on_click(cx.listener(move |view, _, _, _| {
                let _ = view.send.send(control.message());
            }))
            .relative()
            .when_some(accessibility, |button, accessibility| {
                button.child(accessibility.meeting_panel_marker(label, control))
            })
    }

    fn render_compact_meeting(&mut self, cx: &mut Context<Self>) -> Div {
        let language = self
            .preparation
            .as_ref()
            .map_or(MeetingLanguage::English, |prep| {
                prep.choices.interface_language
            });
        let tr = |english, russian| text(language, english, russian);
        let accessibility = self.accessibility.clone().map(AccessibilityFrame::new);
        let status = meeting_status(&self.session, language);
        let timer = meeting_timer(self.session.elapsed_seconds);
        let microphone = format!(
            "{} · {}",
            tr("Microphone", "Микрофон"),
            audio_activity(self.session.microphone_activity, language)
        );
        let system = format!(
            "{} · {}",
            tr("Meeting audio", "Звук встречи"),
            audio_activity(self.session.system_audio_activity, language)
        );
        let sources = format!("{microphone}. {system}");
        let strip = div()
            .id("compact-meeting-content")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(div().text_lg().child("Freely"))
                    .child(
                        div()
                            .relative()
                            .when_some(accessibility.as_ref(), |row, frame| {
                                row.child(frame.marker(
                                    Target::Status,
                                    tr("Meeting status", "Статус встречи").into(),
                                    Some(status.clone()),
                                ))
                            })
                            .child(status),
                    )
                    .child(
                        div()
                            .relative()
                            .when_some(accessibility.as_ref(), |row, frame| {
                                row.child(frame.marker(
                                    Target::MeetingTimer,
                                    tr("Elapsed time", "Время встречи").into(),
                                    Some(timer.clone()),
                                ))
                            })
                            .child(timer),
                    )
                    .when(self.can_quick_actions(), |row| {
                        row.child(self.meeting_panel_control(
                            "compact-hint",
                            tr("Hint", "Подсказать"),
                            MeetingPanelControl::Hint,
                            accessibility.as_ref(),
                            cx,
                        ))
                    })
                    .child(self.meeting_panel_control(
                        "compact-expand",
                        tr("Expand", "Развернуть"),
                        MeetingPanelControl::Expand,
                        accessibility.as_ref(),
                        cx,
                    ))
                    .child(self.meeting_panel_control(
                        "compact-end",
                        tr("End meeting", "Завершить"),
                        MeetingPanelControl::End,
                        accessibility.as_ref(),
                        cx,
                    ))
                    .child(self.meeting_panel_control(
                        "compact-hide",
                        tr("Hide", "Скрыть"),
                        MeetingPanelControl::Hide,
                        accessibility.as_ref(),
                        cx,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_3()
                            .text_sm()
                            .text_color(rgb(colors().muted))
                            .relative()
                            .when_some(accessibility.as_ref(), |row, frame| {
                                row.child(frame.marker(
                                    Target::MeetingSources,
                                    tr("Audio sources", "Источники звука").into(),
                                    Some(sources),
                                ))
                            })
                            .child(microphone)
                            .child(system)
                            .when(self.screen_picker.has_automatic(), |row| {
                                row.child(tr("Screen context active", "Контекст экрана включён"))
                            }),
                    )
                    .when_some(
                        self.meeting_audio_control(MeetingAudioAction::RevokeCloudSpeech),
                        |row, control| {
                            row.child(self.meeting_panel_control(
                                "compact-stop-cloud-audio",
                                tr("Stop sending audio", "Остановить передачу аудио"),
                                MeetingPanelControl::Audio(control),
                                accessibility.as_ref(),
                                cx,
                            ))
                        },
                    ),
            );
        panel_surface()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .h(px(COMPACT_DRAG_HEIGHT))
                    .items_center()
                    .justify_center()
                    .when(!self.position_locked, |strip| {
                        strip.child(
                            div()
                                .w(px(30.0))
                                .h(px(3.0))
                                .rounded_full()
                                .bg(rgb(colors().muted)),
                        )
                    }),
            )
            .child(strip)
    }

    fn render_panel(&mut self, small_panel: bool, cx: &mut Context<Self>) -> Div {
        let language = self
            .preparation
            .as_ref()
            .map_or(MeetingLanguage::English, |prep| {
                prep.choices.interface_language
            });
        let tr = |english, russian| text(language, english, russian);
        // When controls wrap they can consume the entire meeting height.
        // Keep the answer and transcript reachable in the same scroll area.
        let scroll_controls = self.uses_large_text() || (small_panel && self.preparation.is_some());
        let accessibility = self
            .accessibility
            .clone()
            .filter(|_| self.actions.is_none())
            .map(AccessibilityFrame::new);
        let screen_open = self.screen_picker.is_open();
        let presentation_status = self.presentation_status();
        let presentation_open = self.presentation_picker.is_open();
        let answer_settings = self.local_answers.as_ref().filter(|local| local.open);
        let api_settings = self.api_answers.as_ref().filter(|api| api.open);
        let preparing = self
            .preparation
            .as_ref()
            .is_some_and(Preparation::is_preparing);
        let update = self.update_notice.as_ref().filter(|_| {
            !self.session_running
                && !self.plan_settings_open()
                && !self.meeting_context.is_open()
                && !self.custom_answers.open
        });
        let status = if self.position_error {
            tr(
                "Could not save the position lock. Try again.",
                "Не удалось сохранить блокировку положения. Повторите попытку.",
            )
            .to_string()
        } else if let Some(update) = update {
            match update {
                UpdateNotice::Checking => {
                    tr("Checking for updates…", "Проверяем обновления…").into()
                }
                UpdateNotice::Finished(UpdateStatus::Current) => tr(
                    "Freely is up to date",
                    "Установлена актуальная версия Freely",
                )
                .into(),
                UpdateNotice::Finished(UpdateStatus::Available(tag)) => {
                    format!("{} {tag}", tr("New version", "Новая версия"))
                }
                UpdateNotice::Finished(UpdateStatus::Unpublished) => tr(
                    "No stable release published",
                    "Стабильный выпуск ещё не опубликован",
                )
                .into(),
                UpdateNotice::Failed => tr(
                    "Could not check for updates",
                    "Не удалось проверить обновления",
                )
                .into(),
            }
        } else if self.chatgpt_settings.open {
            tr("ChatGPT plan", "План ChatGPT").into()
        } else if self.grok_build_settings.open {
            "Grok Build".into()
        } else if self.cloud_speech.open {
            tr("Speech settings", "Настройки речи").into()
        } else if self.meeting_context.is_open() {
            tr("Context and instructions", "Контекст и инструкции").into()
        } else if self.custom_answers.open {
            tr("Custom answer server", "Свой сервер ответов").into()
        } else if api_settings.is_some() {
            tr("API answer models", "Модели ответов через API").into()
        } else if answer_settings.is_some() {
            tr("Local answer models", "Локальные модели ответов").into()
        } else if let Some(update) = self.probe_tick {
            format!("Passive update {update}/100")
        } else if self.session.status.is_empty() {
            tr("Idle", "Ожидание").to_string()
        } else {
            meeting_status(&self.session, language)
        };
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_3()
            .h(scaled_length(HEADER_HEIGHT))
            .child(div().text_lg().child("Freely"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(colors().muted))
                    .relative()
                    .when_some(accessibility.as_ref(), |status_view, accessibility| {
                        status_view.child(accessibility.marker(
                            Target::Status,
                            tr("Meeting status", "Статус встречи").into(),
                            Some(status.clone()),
                        ))
                    })
                    .child(status),
            )
            .when(
                matches!(
                    update,
                    Some(UpdateNotice::Finished(UpdateStatus::Available(_)))
                ),
                |header| {
                    header.child(
                        preparation::option(
                            "open-update-releases",
                            tr("Open releases", "Открыть релизы"),
                            false,
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            if !view.session_running
                                && matches!(
                                    view.update_notice,
                                    Some(UpdateNotice::Finished(UpdateStatus::Available(_)))
                                )
                            {
                                cx.open_url(RELEASES_URL);
                            }
                        })),
                    )
                },
            )
            .when(
                matches!(
                    update,
                    Some(UpdateNotice::Finished(_) | UpdateNotice::Failed)
                ),
                |header| {
                    header.child(
                        preparation::option(
                            "dismiss-update-notice",
                            tr("Dismiss", "Закрыть"),
                            false,
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            if matches!(
                                view.update_notice,
                                Some(UpdateNotice::Finished(_) | UpdateNotice::Failed)
                            ) {
                                view.update_notice = None;
                                cx.notify();
                            }
                        })),
                    )
                },
            )
            .when(self.session_running, |header| {
                let timer = meeting_timer(self.session.elapsed_seconds);
                header.child(
                    div()
                        .relative()
                        .when_some(accessibility.as_ref(), |row, frame| {
                            row.child(frame.marker(
                                Target::MeetingTimer,
                                tr("Elapsed time", "Время встречи").into(),
                                Some(timer.clone()),
                            ))
                        })
                        .child(timer),
                )
            })
            .when(self.can_collapse_meeting(), |header| {
                header.child(self.meeting_panel_control(
                    "collapse-meeting",
                    tr("Collapse", "Свернуть"),
                    MeetingPanelControl::Collapse,
                    accessibility.as_ref(),
                    cx,
                ))
            })
            .when(preparing && self.can_open_settings(), |header| {
                header.child(hint_shortcut::appearance_button(
                    "hint-shortcut-settings",
                    tr("Settings", "Настройки"),
                    true,
                    accessibility.as_ref(),
                    cx,
                ))
            })
            .when(
                preparing
                    && !self.session_running
                    && update.is_none()
                    && answer_settings.is_none()
                    && api_settings.is_none()
                    && !self.plan_settings_open()
                    && !self.meeting_context.is_open(),
                |header| {
                    header.child(self.meeting_panel_control(
                        "enable-shortcuts",
                        tr("Enable shortcuts", "Включить клавиши"),
                        MeetingPanelControl::EnableShortcuts,
                        accessibility.as_ref(),
                        cx,
                    ))
                },
            )
            .when_some(
                self.meeting_audio_control(MeetingAudioAction::RevokeCloudSpeech),
                |header, control| {
                    header.child(self.meeting_panel_control(
                        "speech-revoke",
                        tr("Stop sending audio", "Остановить передачу аудио"),
                        MeetingPanelControl::Audio(control),
                        accessibility.as_ref(),
                        cx,
                    ))
                },
            )
            .child(self.meeting_panel_control(
                "hide",
                tr("Hide", "Скрыть"),
                MeetingPanelControl::Hide,
                accessibility.as_ref(),
                cx,
            ));

        let panel = panel_surface()
            .child(header)
            .when(self.settings_error, |panel| {
                panel.child(div().text_color(rgb(colors().danger)).child(tr(
                    "Could not open Settings. Try again.",
                    "Не удалось открыть настройки. Повторите попытку.",
                )))
            })
            .when(
                !self.session_running
                    && self.diagnostics_owner(DiagnosticsOrigin::Primary).is_some(),
                |panel| {
                    panel.child(self.diagnostics_controls(
                        language,
                        DiagnosticsOrigin::Primary,
                        accessibility.as_ref(),
                        cx,
                    ))
                },
            );
        if let Some(prep) = self.preparation.as_ref().filter(|_| !self.session_running) {
            if self.grok_build_settings.open {
                return panel.child(grok_build_settings::render(
                    &self.grok_build_settings,
                    language,
                    cx,
                ));
            }
            if self.chatgpt_settings.open {
                return panel.child(chatgpt_settings::render(
                    &self.chatgpt_settings,
                    language,
                    cx,
                ));
            }
            if self.cloud_speech.awaiting_consent() {
                return panel.child(cloud_speech_ui::render_consent(
                    &self.cloud_speech,
                    language,
                    cx,
                ));
            }
            if self.cloud_speech.open {
                return panel.child(cloud_speech_ui::render(
                    &self.cloud_speech,
                    language,
                    &self.provider_fields,
                    cx,
                ));
            }
            if self.meeting_context.is_open() {
                return panel.child(meeting_context::render(
                    &self.meeting_context,
                    language,
                    None,
                    cx,
                ));
            }
            if self.custom_answers.open {
                return panel.child(custom_answers::render(
                    &self.custom_answers,
                    language,
                    &self.provider_fields,
                    cx,
                ));
            }
            if let Some(api) = api_settings {
                return panel.child(api_answers::render(
                    api,
                    language,
                    accessibility.as_ref(),
                    cx,
                ));
            }
            if let Some(local) = answer_settings {
                return panel.child(local_answers::render(local, language, cx));
            }
            if prep.is_preparing() {
                return panel.child(preparation::render(
                    prep,
                    self,
                    scroll_controls,
                    accessibility.as_ref(),
                    cx,
                ));
            }
            return panel.child(welcome::render(
                prep,
                self.has_answer_connection(),
                accessibility.as_ref(),
                cx,
            ));
        }

        let controls = if let Some(state) = &self.end_confirmation {
            self.end_options(state, language, accessibility.as_ref(), cx)
        } else {
            div()
                .flex()
                .flex_wrap()
                .flex_none()
                .gap_2()
                .child(if self.session_running {
                    if self.preparation.is_some() {
                        self.meeting_panel_control(
                            "end",
                            tr("End meeting", "Завершить встречу"),
                            MeetingPanelControl::End,
                            accessibility.as_ref(),
                            cx,
                        )
                    } else {
                        self.action(
                            "end",
                            tr("End meeting", "Завершить встречу"),
                            ShellAction::End,
                        )
                    }
                } else {
                    self.action("start", "Start", ShellAction::Start)
                })
                .when(!self.session.transcription_only, |controls| {
                    controls.child(self.meeting_panel_control(
                        "focus-question",
                        tr("Focus question", "Поле вопроса"),
                        MeetingPanelControl::FocusQuestion,
                        accessibility.as_ref(),
                        cx,
                    ))
                })
                .when(self.can_open_meeting_privacy(), |controls| {
                    controls.child(self.meeting_panel_control(
                        "meeting-sharing-privacy",
                        tr("Hide for display sharing", "Скрыть для показа экрана"),
                        MeetingPanelControl::SharingPrivacy,
                        accessibility.as_ref(),
                        cx,
                    ))
                })
                .when(self.can_open_meeting_answer_language(), |controls| {
                    controls.child(self.meeting_panel_control(
                        "meeting-next-answer-language",
                        if self.local_whisper_preparation().is_some() {
                            tr("Languages for next meeting", "Языки следующей встречи")
                        } else {
                            tr(
                                "Answer language for next meeting",
                                "Язык ответов на следующей встрече",
                            )
                        },
                        MeetingPanelControl::NextAnswerLanguage,
                        accessibility.as_ref(),
                        cx,
                    ))
                })
                .when(
                    !screen_open && self.screen_context_route().is_some(),
                    |controls| {
                        let (label, action) = if self.screen_picker.is_disabling_automatic() {
                            (
                                tr(
                                    "Retry turning screen context off",
                                    "Повторить отключение контекста экрана",
                                ),
                                screen_context::Action::Close,
                            )
                        } else if self.screen_picker.has_automatic() {
                            (
                                tr(
                                    "Turn automatic screen context off",
                                    "Отключить автоматический контекст экрана",
                                ),
                                screen_context::Action::Close,
                            )
                        } else {
                            (
                                tr("Screen context", "Контекст экрана"),
                                screen_context::Action::Open,
                            )
                        };
                        controls.child(sharing_control(
                            cx,
                            accessibility.as_ref(),
                            "screen-context",
                            label,
                            self.screen_picker.has_automatic(),
                            action,
                        ))
                    },
                )
                .when(self.session_running, |controls| {
                    let session = self.question_session();
                    let (action, label) = if self.session.status == "Paused" {
                        (MeetingAudioAction::Resume, tr("Resume", "Продолжить"))
                    } else {
                        (MeetingAudioAction::Pause, tr("Pause", "Пауза"))
                    };
                    controls
                        .when_some(self.meeting_audio_control(action), |controls, control| {
                            controls.child(self.meeting_panel_control(
                                "pause",
                                label,
                                MeetingPanelControl::Audio(control),
                                accessibility.as_ref(),
                                cx,
                            ))
                        })
                        .when(self.preparation.is_none(), |controls| {
                            controls.child(self.action("pause", label, ShellAction::TogglePause))
                        })
                        .when(self.can_submit_draft(session), |controls| {
                            controls.child(self.meeting_panel_control(
                                "ask",
                                tr("Ask", "Спросить"),
                                MeetingPanelControl::SubmitDraft(session),
                                accessibility.as_ref(),
                                cx,
                            ))
                        })
                })
        };

        let tabs = div()
            .flex()
            .flex_wrap()
            .flex_none()
            .gap_2()
            .when(!self.session.transcription_only, |tabs| {
                tabs.child(self.meeting_panel_control(
                    "answer-tab",
                    tr("Answer", "Ответ"),
                    MeetingPanelControl::SelectRoute(Route::Answer),
                    accessibility.as_ref(),
                    cx,
                ))
            })
            .child(self.meeting_panel_control(
                "transcript-tab",
                tr("Transcript", "Транскрипт"),
                MeetingPanelControl::SelectRoute(Route::Transcript),
                accessibility.as_ref(),
                cx,
            ))
            .when(
                matches!(self.route, Route::Transcript) && !screen_open,
                |tabs| {
                    tabs.child(self.meeting_panel_control(
                        "jump-to-latest",
                        tr("Jump to latest", "К последней реплике"),
                        MeetingPanelControl::JumpToLatest,
                        accessibility.as_ref(),
                        cx,
                    ))
                },
            )
            .when_some(self.copy_selection_id(), |tabs, id| {
                tabs.child(self.meeting_panel_control(
                    "copy-selection",
                    tr("Copy selection", "Копировать выделенное"),
                    MeetingPanelControl::CopySelection(id),
                    accessibility.as_ref(),
                    cx,
                ))
            })
            .when(self.can_show_actions(), |tabs| {
                tabs.child(self.actions_button(cx))
            })
            .when_some(presentation_status, |tabs, status| {
                let label = match status.phase {
                    PresentationPhase::Idle => tr("Presentation", "Презентация"),
                    PresentationPhase::Starting => tr("Presentation starting", "Запускаем показ"),
                    PresentationPhase::Live => tr("Presentation live", "Показ активен"),
                    PresentationPhase::Neutral => {
                        tr("Presentation without source", "Показ без источника")
                    }
                };
                tabs.child(sharing_control(
                    cx,
                    accessibility.as_ref(),
                    "presentation",
                    label,
                    presentation_open,
                    presentation::Action::Open,
                ))
            });

        let hint = tr("Hint", "Подсказать");
        let hint_label = self
            .hint_shortcut
            .state
            .filter(|state| state.availability == HintShortcutAvailability::Available)
            .and_then(|state| state.chord)
            .map_or_else(
                || hint.to_owned(),
                |chord| format!("{hint} · {}", chord.label()),
            );
        let quick_actions = [
            ("quick-hint", hint_label, MeetingQuickAction::Hint),
            (
                "quick-say",
                tr("What to say", "Что сказать").to_owned(),
                MeetingQuickAction::Say,
            ),
            (
                "quick-clarify",
                tr("Clarify", "Уточнить").to_owned(),
                MeetingQuickAction::Clarify,
            ),
            (
                "quick-summary",
                tr("Summary · 5 min", "Итоги · 5 мин").to_owned(),
                MeetingQuickAction::Summary,
            ),
        ];
        let scroll = if screen_open {
            &self.screen_picker.scroll
        } else {
            &self.scroll
        };
        let body = div()
            .id(if screen_open {
                "screen-context-content"
            } else {
                "session-content"
            })
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .when(scroll_controls, |body| body.flex_none())
            .when(!scroll_controls, |body| {
                body.flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(scroll)
            });
        let body = if screen_open {
            body.child(screen_context::render(
                &self.screen_picker,
                language,
                accessibility.as_ref(),
                cx,
            ))
        } else {
            match self.route {
                Route::Answer => {
                    let answer = if self.session.answer.is_empty() {
                        tr("Answers appear here.", "Здесь появятся ответы.").to_string()
                    } else {
                        self.session.answer.clone()
                    };
                    let accessible_answer = accessibility
                        .as_ref()
                        .filter(|_| self.session_running && !self.session.answer.is_empty());
                    let answer_scene = self
                        .session
                        .answer_scene
                        .as_ref()
                        .filter(|_| !self.session.answer.is_empty())
                        .and_then(|sample| {
                            Some(TextScene::Answer {
                                generation_id: Uuid::parse_str(&sample.generation_id).ok()?,
                                completed: sample.completed,
                            })
                        });
                    let status = if self.session.answer_controls.frozen {
                        let (en, ru) = freely_desktop::answer_actions::frozen_status(
                            self.session.answer_controls.new_answer_available,
                        );
                        Some(tr(en, ru))
                    } else {
                        answer_status(&self.session)
                    };
                    body.when_some(
                        presentation_status.filter(|_| presentation_open),
                        |body, status| {
                            body.child(presentation::render(
                                &self.presentation_picker,
                                status,
                                language,
                                accessibility.as_ref(),
                                cx,
                            ))
                        },
                    )
                    .when_some(status, |body, status| {
                        body.child(
                            div()
                                .flex_none()
                                .text_color(rgb(colors().muted))
                                .relative()
                                .when_some(accessibility.as_ref(), |row, frame| {
                                    row.child(frame.marker(
                                        Target::AnswerStatus,
                                        tr("Answer status", "Статус ответа").into(),
                                        Some(status.to_owned()),
                                    ))
                                })
                                .child(status.to_owned()),
                        )
                    })
                    .child(
                        div()
                            .relative()
                            .when_some(accessible_answer, |view, accessibility| {
                                view.child(accessibility.marker(
                                    Target::Answer,
                                    tr("Answer", "Ответ").into(),
                                    Some(answer.clone()),
                                ))
                            })
                            .child(if self.session.answer.is_empty() {
                                div().child(answer)
                            } else {
                                self.selectable_text(answer, 0, answer_scene, cx)
                            }),
                    )
                    .when_some(
                        presentation::answer_control(
                            &self.presentation_picker,
                            self.presentation_status(),
                            self.presentation_answer_id(),
                            language,
                            accessibility.as_ref(),
                            cx,
                        ),
                        |body, approve| body.child(approve),
                    )
                }
                Route::Transcript => {
                    let lines = &self.session.transcript;
                    let empty = tr(
                        "Transcript appears as people speak.",
                        "Здесь появятся реплики участников.",
                    );
                    let excerpt = div()
                        .flex()
                        .flex_col()
                        .flex_none()
                        .gap_2()
                        .relative()
                        .when_some(
                            accessibility.as_ref().filter(|_| self.session_running),
                            |body, frame| {
                                let excerpt = if lines.is_empty() {
                                    empty.to_string()
                                } else {
                                    transcript_text(lines, language)
                                };
                                body.child(frame.marker(
                                    Target::Transcript,
                                    tr("Transcript", "Транскрипт").into(),
                                    Some(excerpt),
                                ))
                            },
                        );
                    if lines.is_empty() {
                        body.child(excerpt.child(empty))
                    } else {
                        let mut offset = 0;
                        body.child(excerpt.children(lines.iter().map(|line| {
                            let heading = transcript_heading(line, language);
                            let heading_start = offset;
                            let speech_start =
                                heading_start + heading.len() + usize::from(!line.text.is_empty());
                            offset = speech_start + line.text.len() + 2;
                            let scene = line
                                .scene
                                .as_ref()
                                .filter(|_| !line.text.is_empty())
                                .and_then(|sample| {
                                    Some(TextScene::Transcript {
                                        segment_id: Uuid::parse_str(&sample.segment_id).ok()?,
                                        revision: sample.revision,
                                        final_text: sample.final_text,
                                    })
                                });
                            div()
                                .flex_none()
                                .child(
                                    div().text_color(rgb(colors().muted)).child(
                                        self.selectable_text(heading, heading_start, None, cx),
                                    ),
                                )
                                .when(!line.text.is_empty(), |row| {
                                    row.child(self.selectable_text(
                                        line.text.clone(),
                                        speech_start,
                                        scene,
                                        cx,
                                    ))
                                })
                        })))
                    }
                }
            }
        };

        let session_content = div()
            .id("meeting-controls-and-content")
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|view, _, _, cx| view.finish_selection(cx)),
            )
            .on_mouse_up_out(
                gpui::MouseButton::Left,
                cx.listener(|view, _, _, cx| view.finish_selection(cx)),
            )
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(PANEL_GAP))
            .when(scroll_controls, |content| {
                content.overflow_y_scroll().track_scroll(scroll)
            })
            .when(
                self.diagnostics_owner(DiagnosticsOrigin::Primary).is_some(),
                |content| {
                    content.child(self.diagnostics_controls(
                        language,
                        DiagnosticsOrigin::Primary,
                        accessibility.as_ref(),
                        cx,
                    ))
                },
            )
            .child(controls)
            .when(
                self.session_running && self.preparation.is_some() && !screen_open,
                |panel| panel.child(audio_sources(self, language, accessibility.as_ref(), cx)),
            )
            .when(self.can_quick_actions(), |panel| {
                panel.child(div().flex().flex_wrap().flex_none().gap_2().children(
                    quick_actions.into_iter().map(|(id, label, action)| {
                        self.action(id, label.clone(), ShellAction::QuickAction { action })
                            .relative()
                            .when_some(accessibility.as_ref(), |button, accessibility| {
                                button.child(accessibility.marker(action.into(), label, None))
                            })
                    }),
                ))
            })
            .child(tabs)
            .when_some(
                self.answer_controls(language, accessibility.as_ref(), cx),
                |panel, controls| panel.child(controls),
            )
            .when_some(self.session.error.as_deref(), |panel, error| {
                panel.child(
                    div()
                        .flex_none()
                        .text_color(rgb(colors().danger))
                        .relative()
                        .when_some(accessibility.as_ref(), |row, frame| {
                            row.child(frame.marker(
                                Target::MeetingError,
                                tr("Meeting error", "Ошибка встречи").into(),
                                Some(error.to_owned()),
                            ))
                        })
                        .child(error.to_string()),
                )
            })
            .child(body);
        panel
            .when(!self.session.transcription_only, |panel| {
                panel.child(
                    div()
                        .flex_none()
                        .h(px(EDITOR_HEIGHT as f32))
                        .rounded(px(8.0))
                        .bg(rgb(colors().editor)),
                )
            })
            .child(session_content)
    }
}

fn transcript_heading(line: &TranscriptLine, language: MeetingLanguage) -> String {
    let Some(timing) = line.timing else {
        return line.source.clone();
    };
    let tr = |english, russian| text(language, english, russian);
    let source = match timing.source {
        MeetingAudioSource::Microphone => tr("Microphone", "Микрофон"),
        MeetingAudioSource::SystemAudio => tr("Meeting audio", "Звук встречи"),
    };
    let start = meeting_timer(timing.start_seconds);
    match timing.detail {
        TranscriptDetail::Interim => {
            format!("{source} · {start} · {}", tr("Interim", "Промежуточно"))
        }
        TranscriptDetail::Final => format!("{source} · {start}"),
        TranscriptDetail::Gap {
            end_seconds,
            lost_tenths,
        } => format!(
            "{source} · {start}–{} · {} ({}.{:01} {})",
            meeting_timer(end_seconds),
            tr("Audio gap", "Пропуск аудио"),
            lost_tenths / 10,
            lost_tenths % 10,
            tr("s", "с"),
        ),
    }
}

fn transcript_text(lines: &[TranscriptLine], language: MeetingLanguage) -> String {
    let mut excerpt = String::new();
    for line in lines {
        if !excerpt.is_empty() {
            excerpt.push_str("\n\n");
        }
        excerpt.push_str(&transcript_heading(line, language));
        if !line.text.is_empty() {
            excerpt.push('\n');
            excerpt.push_str(&line.text);
        }
    }
    excerpt
}

fn audio_activity(activity: AudioSourceActivity, language: MeetingLanguage) -> &'static str {
    let tr = |english, russian| text(language, english, russian);
    match activity {
        AudioSourceActivity::Off => tr("Off", "Выкл."),
        AudioSourceActivity::Starting => tr("Starting…", "Подключается…"),
        AudioSourceActivity::Paused => tr("Paused", "Пауза"),
        AudioSourceActivity::Unavailable => tr("Unavailable", "Недоступен"),
        AudioSourceActivity::Waiting => tr("Waiting for audio…", "Ожидание звука…"),
        AudioSourceActivity::NoAudio => tr("No audio arriving", "Звук не поступает"),
        AudioSourceActivity::Quiet => tr("Quiet", "Тихо"),
        AudioSourceActivity::Low => tr("Low level", "Низкий уровень"),
        AudioSourceActivity::Medium => tr("Medium level", "Средний уровень"),
        AudioSourceActivity::High => tr("High level", "Высокий уровень"),
    }
}

fn audio_sources(
    view: &PanelView,
    language: MeetingLanguage,
    accessibility: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Div {
    let session = &view.session;
    let tr = |english, russian| text(language, english, russian);
    let needs_input = |activity| {
        matches!(
            activity,
            AudioSourceActivity::NoAudio | AudioSourceActivity::Quiet
        )
    };
    let source_row =
        |id: &'static str, source, name: &'static str, retry_label: &'static str, activity| {
            let toggle = session
                .source_action(source)
                .and_then(|action| view.meeting_audio_control(action));
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(format!("{name} · {}", audio_activity(activity, language)))
                .when_some(toggle, |row, control| {
                    let (id, label) = match control.action {
                        MeetingAudioAction::PauseSource(MeetingAudioSource::Microphone) => (
                            "pause-microphone",
                            tr("Pause microphone", "Приостановить микрофон"),
                        ),
                        MeetingAudioAction::ResumeSource(MeetingAudioSource::Microphone) => (
                            "resume-microphone",
                            tr("Resume microphone", "Возобновить микрофон"),
                        ),
                        MeetingAudioAction::PauseSource(MeetingAudioSource::SystemAudio) => (
                            "pause-system-audio",
                            tr("Pause meeting audio", "Приостановить звук встречи"),
                        ),
                        MeetingAudioAction::ResumeSource(MeetingAudioSource::SystemAudio) => (
                            "resume-system-audio",
                            tr("Resume meeting audio", "Возобновить звук встречи"),
                        ),
                        _ => return row,
                    };
                    row.child(view.meeting_panel_control(
                        id,
                        label,
                        MeetingPanelControl::Audio(control),
                        accessibility,
                        cx,
                    ))
                })
                .when_some(view.meeting_audio_retry_control(source), |row, retry| {
                    row.child(view.meeting_panel_control(
                        id,
                        retry_label,
                        MeetingPanelControl::RetryAudio(retry),
                        accessibility,
                        cx,
                    ))
                })
        };
    div()
        .flex()
        .flex_col()
        .flex_none()
        .text_sm()
        .text_color(rgb(colors().muted))
        .relative()
        .when_some(accessibility, |row, frame| {
            let sources = format!(
                "{} · {}. {} · {}",
                tr("Microphone", "Микрофон"),
                audio_activity(session.microphone_activity, language),
                tr("Meeting audio", "Звук встречи"),
                audio_activity(session.system_audio_activity, language),
            );
            row.child(frame.marker(
                Target::MeetingSources,
                tr("Audio sources", "Источники звука").into(),
                Some(sources),
            ))
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_3()
                .child(source_row(
                    "retry-microphone",
                    MeetingAudioSource::Microphone,
                    tr("Microphone", "Микрофон"),
                    tr("Retry microphone", "Подключить микрофон снова"),
                    session.microphone_activity,
                ))
                .child(source_row(
                    "retry-meeting-audio",
                    MeetingAudioSource::SystemAudio,
                    tr("Meeting audio", "Звук встречи"),
                    tr("Retry meeting audio", "Подключить звук встречи снова"),
                    session.system_audio_activity,
                )),
        )
        .when(needs_input(session.microphone_activity), |sources| {
            sources.child(tr(
                "Speak into the selected microphone and check its input level.",
                "Скажите что-нибудь в выбранный микрофон и проверьте уровень входа.",
            ))
        })
        .when(needs_input(session.system_audio_activity), |sources| {
            sources.child(tr(
                "Play audio in the selected source and check its volume.",
                "Запустите звук в выбранном источнике и проверьте громкость.",
            ))
        })
}

fn meeting_timer(seconds: u64) -> String {
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

fn meeting_status(session: &SessionSnapshot, language: MeetingLanguage) -> String {
    let tr = |english, russian| text(language, english, russian);
    match session.status.as_str() {
        "Idle" | "Stopped" => tr("Idle", "Ожидание"),
        "Preparing" => tr("Preparing…", "Подготовка…"),
        "Running" | "Recovering" | "Paused" if session.cloud_speech_revoked => tr(
            "Cloud audio permission withdrawn. Start a new meeting to resume.",
            "Разрешение на отправку аудио отозвано. Чтобы продолжить, начните новую встречу.",
        ),
        "Running" if !session.capture_ready => tr("Waiting for audio…", "Ожидание звука…"),
        "Running" if session.transcription_only => tr("Transcription only", "Только расшифровка"),
        "Running" => tr("Listening", "Слушаю"),
        "Paused" => tr("Paused", "Пауза"),
        "Recovering" => tr("Recovering…", "Восстановление…"),
        "Stopping" => tr("Ending…", "Завершение…"),
        "Failed" => tr("Unable to start", "Не удалось запустить"),
        status => status,
    }
    .to_string()
}

fn answer_status(session: &SessionSnapshot) -> Option<&str> {
    let status = session.generation_status.as_str();
    let shown_in_banner = session.error.as_deref().is_some_and(|error| {
        // The host may prefix an end-timeout warning to the answer error.
        error == status
            || error
                .strip_suffix(status)
                .is_some_and(|prefix| prefix.ends_with('\n'))
    });
    (!status.is_empty() && status != "Idle" && !shown_in_banner).then_some(status)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[test]
    fn answer_actions_expire_after_freeze_replacement_pause_or_route_change() {
        let first = [1; 16];
        let second = [2; 16];
        let mut view = active_panel(SessionSnapshot {
            status: "Running".into(),
            answer: "Visible".into(),
            answer_controls: freely_mac_host::protocol::AnswerControls {
                displayed: Some(first),
                can_detail: true,
                ..Default::default()
            },
            ..SessionSnapshot::default()
        });
        let first_request = view.answer_control(AnswerAction::Detailed).unwrap();
        assert!(matches!(
            first_request.message(),
            Message::DisplayedAnswer(AnswerAction::Detailed, id) if id == first
        ));
        view.session.answer_controls.frozen = true;
        assert!(view.answer_control(AnswerAction::Detailed).is_none());
        assert!(view.answer_control(AnswerAction::Unfreeze).is_some());
        view.session.answer_controls.frozen = false;
        view.session.answer_controls.displayed = Some(second);
        assert_ne!(
            view.answer_control(AnswerAction::Detailed),
            Some(first_request)
        );
        view.session.answer_controls.stop = Some(second);
        assert!(view.answer_control(AnswerAction::Clear).is_none());
        view.session.status = "Paused".into();
        assert!(view.answer_control(AnswerAction::Detailed).is_none());
        assert!(view.answer_control(AnswerAction::Copy).is_some());
        view.session.system_paused = true;
        assert!(view.answer_control(AnswerAction::Copy).is_none());
        view.session.system_paused = false;
        view.select_route(Route::Transcript);
        assert!(view.answer_control(AnswerAction::Copy).is_none());
    }

    pub(crate) fn active_panel(snapshot: SessionSnapshot) -> PanelView {
        use freely_mac_host::protocol::{
            MeetingMicrophone, MeetingPreparation, MeetingSystemAudio,
        };

        PanelView::new(
            &PanelSnapshot::default(),
            snapshot,
            true,
            Some(Preparation::new(
                MeetingPreparation {
                    onboarding_completed: true,
                    interface_language: MeetingLanguage::English,
                    speech_language: None,
                    microphone: MeetingMicrophone::SystemDefault,
                    system_audio: MeetingSystemAudio::Off,
                },
                DesktopLocalSpeechModel::default(),
                welcome::SetupPage::Welcome,
                None,
            )),
            SavedConnections {
                local_answer: None,
                api_answer: None,
                custom_answer: None,
                chatgpt_answer: None,
                grok_build_answer: None,
                cloud_speech: None,
            },
            None,
            None,
            tokio::sync::mpsc::unbounded_channel().0,
        )
    }

    #[test]
    fn transcription_only_does_not_offer_ask_quick_actions_or_image_input() {
        let id = Uuid::new_v4();
        let mut session = SessionSnapshot {
            status: "Running".into(),
            diagnostics_session_id: Some(id.to_string()),
            ..Default::default()
        };
        let mut view = active_panel(session.clone());
        assert!(view.can_submit_draft(Some(id)));
        session.transcription_only = true;
        view.update_session(true, session.clone());
        assert!(matches!(view.route, Route::Transcript));
        assert!(!view.can_submit_draft(Some(id)));
        assert!(!view.can_quick_actions());
        assert!(view.screen_context_route().is_none());
        let restored = active_panel(session);
        assert!(matches!(restored.route, Route::Transcript));
        assert!(!restored.can_control_answer());
        assert!(restored
            .meeting_audio_control(MeetingAudioAction::Pause)
            .is_some());
    }

    #[test]
    fn draft_and_per_source_controls_expire_without_churning_on_level_changes() {
        let session_id = Uuid::new_v4();
        let mut running = SessionSnapshot {
            status: "Running".into(),
            diagnostics_session_id: Some(session_id.to_string()),
            microphone_activity: AudioSourceActivity::Low,
            ..Default::default()
        };
        let mut view = active_panel(running.clone());
        let action = MeetingAudioAction::PauseSource(MeetingAudioSource::Microphone);
        let initial = view.meeting_audio_control(action).unwrap();
        assert!(view.can_submit_draft(Some(session_id)));
        assert!(!view.can_submit_draft(None));
        running.microphone_activity = AudioSourceActivity::Medium;
        view.update_session(true, running.clone());
        assert!(view.meeting_audio_control(action) == Some(initial));
        running.microphone_activity = AudioSourceActivity::Paused;
        view.update_session(true, running.clone());
        assert!(view.meeting_audio_control(action).is_none());
        running.microphone_activity = AudioSourceActivity::Waiting;
        view.update_session(true, running.clone());
        assert!(view.meeting_audio_control(action).unwrap() != initial);
        running.diagnostics_session_id = Some(Uuid::new_v4().to_string());
        view.update_session(true, running);
        assert!(!view.can_submit_draft(Some(session_id)));
    }

    #[test]
    fn transcript_exposes_interim_speech_and_real_gap_duration_in_both_languages() {
        use freely_mac_host::protocol::TranscriptTiming;
        let speech = TranscriptLine {
            source: "Local microphone".into(),
            text: "Ready".into(),
            timing: Some(TranscriptTiming {
                source: MeetingAudioSource::Microphone,
                start_seconds: 65,
                detail: TranscriptDetail::Interim,
            }),
            scene: None,
        };
        let gap = TranscriptLine {
            source: "Meeting audio".into(),
            text: String::new(),
            timing: Some(TranscriptTiming {
                source: MeetingAudioSource::SystemAudio,
                start_seconds: 67,
                detail: TranscriptDetail::Gap {
                    end_seconds: 69,
                    lost_tenths: 4,
                },
            }),
            scene: None,
        };
        let lines = [speech, gap];
        for language in [MeetingLanguage::English, MeetingLanguage::Russian] {
            let excerpt = transcript_text(&lines, language);
            assert!(excerpt.contains("01:05"));
            assert!(excerpt.contains("01:07–01:09"));
            assert!(excerpt.contains("0.4"));
            assert!(excerpt.contains("Ready"));
        }
    }

    #[test]
    fn meeting_audio_retry_expires_after_route_or_source_change() {
        use freely_mac_host::protocol::AudioSourceRetry;
        let microphone = AudioSourceRetry {
            session_id: Uuid::new_v4().to_string(),
            source: MeetingAudioSource::Microphone,
        };
        let failed = SessionSnapshot {
            status: "Running".into(),
            diagnostics_session_id: Some(microphone.session_id.clone()),
            audio_source_retries: vec![microphone.clone()],
            ..SessionSnapshot::default()
        };
        let mut view = active_panel(failed.clone());
        let retry = |view: &PanelView| view.meeting_audio_retry_control(microphone.source);
        let initial = retry(&view).unwrap();
        assert_eq!(initial.request(), microphone);
        assert!(view
            .meeting_audio_retry_control(MeetingAudioSource::SystemAudio)
            .is_none());

        view.select_route(Route::Transcript);
        view.select_route(Route::Answer);
        let current = retry(&view).unwrap();
        assert!(current != initial);
        view.update_session(
            true,
            SessionSnapshot {
                audio_source_retries: Vec::new(),
                ..failed.clone()
            },
        );
        assert!(retry(&view).is_none());
        view.update_session(true, failed);
        assert!(retry(&view).unwrap() != current);
    }

    #[test]
    fn meeting_status_requires_capture_readiness_before_listening() {
        let mut session = SessionSnapshot {
            status: "Running".into(),
            ..SessionSnapshot::default()
        };
        assert_eq!(
            meeting_status(&session, MeetingLanguage::English),
            "Waiting for audio…"
        );
        assert_eq!(
            meeting_status(&session, MeetingLanguage::Russian),
            "Ожидание звука…"
        );
        session.capture_ready = true;
        assert_eq!(
            meeting_status(&session, MeetingLanguage::English),
            "Listening"
        );
        session.status = "Paused".into();
        assert_eq!(meeting_status(&session, MeetingLanguage::Russian), "Пауза");
        session.cloud_speech_revoked = true;
        for phase in ["Running", "Recovering", "Paused"] {
            session.status = phase.into();
            assert!(
                meeting_status(&session, MeetingLanguage::English).contains("permission withdrawn")
            );
        }
    }

    #[test]
    fn answer_status_is_hidden_when_the_error_banner_shows_the_same_message() {
        let interrupted = "The connection was interrupted. Any partial answer has been preserved.";
        let mut session = SessionSnapshot {
            generation_status: interrupted.into(),
            error: Some(interrupted.into()),
            ..SessionSnapshot::default()
        };
        assert_eq!(answer_status(&session), None);

        session.error = Some(format!(
            "Meeting cleanup is still in progress.\n{interrupted}"
        ));
        assert_eq!(answer_status(&session), None);

        session.error = Some("The microphone is unavailable.".into());
        assert_eq!(answer_status(&session), Some(interrupted));

        session.error = Some(format!("Log excerpt says {interrupted}"));
        assert_eq!(answer_status(&session), Some(interrupted));

        session.error = None;
        session.generation_status = "Interrupted · partial answer".into();
        assert_eq!(
            answer_status(&session),
            Some("Interrupted · partial answer")
        );
    }
}
