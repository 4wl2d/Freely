//! State and validation shared by Settings rendering and delayed controls.
use super::answer_models_settings::{self, AnswerLanguageControl};
use super::welcome::SetupPage;
use super::whisper_language::WhisperLanguageControl;
use super::PanelView;
use crate::model::{ModelControl, ModelControlOrigin};
use crate::native::{
    meeting_accessibility::MeetingAccessibility, meeting_context_editor::InstructionsSlot,
};
use crate::preparation::Preparation;
use crate::settings_window::{SettingsScope, SettingsSection, SharingPreparation};
use freely_desktop::local_speech::{whisper_models, WHISPER_ENGINE_LINKED};
use freely_mac_host::protocol::{
    AnswerRouteSelection, MeetingLanguage, PanelOpacityError, TextSizeError, WhisperLanguage,
};
use freely_storage::{
    ChatGptPlanAnswerSettings, DesktopLocalSpeechModel, DEFAULT_TEXT_SIZE_PERCENT,
    TEXT_SIZE_PERCENT_CHOICES,
};
use gpui::WindowId;
use objc2::rc::Weak;

#[derive(Default)]
pub(crate) struct PanelOpacitySettings {
    pub(crate) saved: Option<f64>,
    pub(crate) saving: bool,
    pub(crate) error: Option<PanelOpacityError>,
}

pub(crate) struct TextSizeSettings {
    pub(crate) saved: u8,
    pub(crate) saving: bool,
    pub(crate) error: Option<TextSizeError>,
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

pub(crate) struct SettingsSurface {
    pub(crate) id: WindowId,
    pub(crate) answer_options: Option<answer_models_settings::SavedOptions>,
    pub(crate) accessibility: Option<Weak<MeetingAccessibility>>,
    pub(crate) instructions_slot: Option<InstructionsSlot>,
    pub(crate) scope: SettingsScope,
    pub(crate) section: SettingsSection,
    pub(crate) sharing: SharingPreparation,
}

impl PanelView {
    pub(crate) fn interface_visible(&self) -> bool {
        !self.session_running
            && self.settings.as_ref().is_some_and(|surface| {
                matches!(surface.scope, SettingsScope::Preparation)
                    && surface.section == SettingsSection::Interface
            })
    }

    pub(crate) fn can_navigate_settings(&self) -> bool {
        !self.diagnostics_in_progress()
            && !self.meeting_context.is_open()
            && self.can_close_settings()
    }

    pub(crate) fn edit_interface(
        &mut self,
        id: WindowId,
        change: crate::settings_window::InterfaceChange,
    ) -> Option<freely_mac_host::protocol::PanelEvent> {
        use crate::settings_window::InterfaceChange;
        use freely_mac_host::protocol::PanelEvent;
        if !self.interface_visible() || self.settings.as_ref()?.id != id {
            return None;
        }
        match change {
            InterfaceChange::TextSize { expected, selected } => {
                if self.text_size.saved != expected {
                    return None;
                }
                self.choose_text_size(selected)?;
                Some(PanelEvent::SetTextSize { expected, selected })
            }
            InterfaceChange::HintShortcut { expected, selected } => self
                .hint_shortcut
                .begin_save(expected, selected)
                .then_some(PanelEvent::SetHintShortcut { expected, selected }),
            InterfaceChange::Opacity { expected, selected } => self
                .panel_opacity
                .begin_save(expected, selected)
                .then_some(PanelEvent::SetPanelOpacity { expected, selected }),
        }
    }

    fn choose_text_size(&mut self, selected: u8) -> Option<u8> {
        let settings = &mut self.text_size;
        if settings.saving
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

    pub(crate) fn can_open_settings(&self) -> bool {
        !self.session_running
            && self.hint_shortcut.state.is_some()
            && !self.diagnostics_in_progress()
            && self.can_open_setup_editor()
    }

    pub(crate) fn can_open_meeting_privacy(&self) -> bool {
        !self.compact_meeting && self.can_collapse_meeting() && self.can_open_setup_editor()
    }

    pub(crate) fn can_open_meeting_answer_language(&self) -> bool {
        self.can_open_meeting_privacy() && self.session.active_session_id().is_some()
    }

    pub(crate) fn setup_choices_active(&self, origin: ModelControlOrigin) -> bool {
        let Some(prep) = self.preparation.as_ref() else {
            return false;
        };
        if self.session_running || self.diagnostics_in_progress() || prep.submitting {
            return false;
        }
        match (origin, self.settings.as_ref()) {
            (ModelControlOrigin::Preparation, None) => {
                matches!(
                    prep.page,
                    SetupPage::Preparation
                        | SetupPage::Audio
                        | SetupPage::Models
                        | SetupPage::Speech
                        | SetupPage::Ready
                ) && !self.plan_settings_open()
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

    pub(crate) fn model_control(&self, origin: ModelControlOrigin) -> Option<ModelControl> {
        if self.cloud_speech.saved.is_some() || !self.setup_choices_active(origin) {
            return None;
        }
        let prep = self.preparation.as_ref()?;
        if origin == ModelControlOrigin::Preparation
            && !matches!(prep.page, SetupPage::Preparation | SetupPage::Speech)
        {
            return None;
        }
        prep.model
            .as_ref()?
            .control(origin, prep.local_speech_busy())
    }

    pub(crate) fn renew_model_controls(&mut self) {
        if let Some(model) = self
            .preparation
            .as_mut()
            .and_then(|prep| prep.model.as_mut())
        {
            model.renew_controls();
        }
    }

    pub(crate) fn can_prepare_display_share(&self) -> bool {
        self.end_confirmation.is_none()
            && !self.diagnostics_in_progress()
            && self.display_share_recovery.verified()
    }

    pub(crate) fn can_close_settings(&self) -> bool {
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

    pub(crate) fn can_edit_answer_models(&self, id: WindowId) -> bool {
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

    pub(crate) fn answer_language_control(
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

    pub(super) fn local_whisper_preparation(&self) -> Option<&Preparation> {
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

    pub(crate) fn next_whisper_language_control(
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

    pub(crate) fn can_open_setup_editor(&self) -> bool {
        self.settings.is_none()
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

    pub(crate) fn answer_route_selection(&self) -> AnswerRouteSelection {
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

    pub(crate) fn answer_access_denied(&self) -> bool {
        self.chatgpt_settings.rejected()
            || self.grok_build_settings.rejected()
            || self.custom_answers.rejected()
            || self.api_answers.as_ref().is_some_and(|api| api.rejected())
            || self
                .local_answers
                .as_ref()
                .is_some_and(|local| local.rejected())
    }

    pub(crate) fn has_answer_connection(&self) -> bool {
        !self.answer_settings_require_reload()
            && !self.answer_access_denied()
            && self.answer_route_selection().has_answer_provider()
    }
}
