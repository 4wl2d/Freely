//! State and validation shared by Settings rendering and delayed controls.
use super::answer_models_settings::{self, AnswerLanguageControl};
use super::api_answers::editor::Origin;
use super::welcome::SetupPage;
use super::whisper_language::WhisperLanguageControl;
use super::PanelView;
use crate::model::{ModelControl, ModelControlOrigin};
use crate::native::provider_fields::{Field, ModelSearch};
use crate::native::{
    meeting_accessibility::MeetingAccessibility, meeting_context_editor::InstructionsSlot,
};
use crate::native::{InstructionsHost, NativePanel};
use crate::preparation::Preparation;
use crate::settings_window::{
    AnswerSettingsEditor, PendingLeave, SettingsControl, SettingsScope, SettingsSection,
    SharingPreparation,
};
use freely_desktop::local_speech::{whisper_models, WHISPER_ENGINE_LINKED};
use freely_mac_host::protocol::{
    AnswerRouteSelection, MeetingLanguage, PanelOpacityError, TextSizeError, WhisperLanguage,
};
use freely_storage::{
    ChatGptPlanAnswerSettings, DesktopLocalSpeechModel, DEFAULT_TEXT_SIZE_PERCENT,
    TEXT_SIZE_PERCENT_CHOICES,
};
use gpui::{FocusHandle, Pixels, ScrollHandle, WindowId};
use objc2::rc::Weak;
use std::cell::Cell;
use std::rc::Rc;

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
    /// Where the native text field goes, and the field's place in the Tab
    /// order.
    pub(crate) instructions_slot: Option<(InstructionsSlot, FocusHandle)>,
    /// How far the page with that field is scrolled.
    pub(crate) context_scroll: ScrollHandle,
    pub(crate) scope: SettingsScope,
    pub(crate) section: SettingsSection,
    pub(crate) sharing: SharingPreparation,
    /// The ways to connect another AI are unfolded.
    pub(crate) more_connections: bool,
    /// The connection whose inline Disconnect confirmation is showing.
    pub(crate) disconnect: Option<AnswerSettingsEditor>,
    /// A close or section switch that waits for a save or for an answer.
    pub(crate) leave: Option<PendingLeave>,
    /// The last answer-option write failed; the page offers a reload.
    pub(crate) answer_options_failed: bool,
    /// One focus handle per section tab, in [`SettingsSection::ALL`] order.
    pub(crate) tabs: Vec<FocusHandle>,
    /// The tab row's scroll position, for windows too narrow for every tab.
    pub(crate) tabs_scroll: ScrollHandle,
    /// The width the tab row needed with every name written out, measured
    /// the last time it overflowed, for that language and text size.
    pub(crate) tab_names_width: Rc<Cell<Option<(MeetingLanguage, u8, Pixels)>>>,
    /// The last Reload on Context and instructions still could not read
    /// the saved instructions.
    pub(crate) context_reload_failed: bool,
}

impl SettingsSurface {
    pub(crate) fn new(id: WindowId, scope: SettingsScope) -> Self {
        Self {
            id,
            answer_options: None,
            accessibility: None,
            instructions_slot: None,
            context_scroll: ScrollHandle::new(),
            scope,
            section: scope.initial_section(),
            sharing: SharingPreparation::Available,
            more_connections: false,
            disconnect: None,
            leave: None,
            answer_options_failed: false,
            tabs: Vec::new(),
            tabs_scroll: ScrollHandle::new(),
            tab_names_width: Rc::default(),
            context_reload_failed: false,
        }
    }

    /// Whether the tab names did not fit the row at its current width.
    pub(crate) fn tab_names_overflow(&self, language: MeetingLanguage, percent: u8) -> bool {
        let viewport = self.tabs_scroll.bounds().size.width;
        self.tab_names_width
            .get()
            .is_some_and(|(measured, size, needed)| {
                measured == language
                    && size == percent
                    && viewport > Pixels::ZERO
                    && needed > viewport
            })
    }

    pub(crate) fn tab_focus(&self, section: SettingsSection) -> Option<&FocusHandle> {
        self.tabs.get(section.index())
    }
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

    /// Section tabs stay pressable while the context editor is open, so a
    /// switch can ask about the editor instead of doing nothing.
    pub(crate) fn can_press_settings_tabs(&self) -> bool {
        !self.diagnostics_in_progress()
            && self.can_close_settings()
            && self
                .settings
                .as_ref()
                .is_none_or(|settings| !settings.leave.is_some_and(PendingLeave::waits_for_save))
    }

    /// Whether Settings is asking about the open context editor. A question
    /// left over after the editor closed by its own Back is not shown.
    pub(crate) fn settings_guard_visible(&self, settings: &SettingsSurface) -> bool {
        settings.leave.is_some_and(PendingLeave::asks) && self.meeting_context.is_open()
    }

    /// Whether an editor action must wait for the answer to the question
    /// about unsaved edits.
    pub(crate) fn settings_question_holds(&self, action: super::meeting_context::Action) -> bool {
        self.settings
            .as_ref()
            .is_some_and(|settings| self.settings_guard_visible(settings))
            && action.waits_for_question()
    }

    /// Drops a question about unsaved edits once the editor it asked about
    /// is gone or opens afresh, so an old question never comes back.
    pub(crate) fn forget_settings_question(&mut self, reopened: bool) {
        let closed = !self.meeting_context.is_open();
        if let Some(settings) = self
            .settings
            .as_mut()
            .filter(|settings| settings.leave.is_some_and(PendingLeave::asks))
        {
            if closed || reopened {
                settings.leave = None;
            }
        }
    }

    /// The reason section tabs are disabled, shown under the tab row.
    pub(crate) fn settings_navigation_hold(&self) -> Option<SettingsHold> {
        let settings = self.settings.as_ref()?;
        if settings.sharing == SharingPreparation::Pending {
            return Some(SettingsHold::Hiding);
        }
        match settings.leave {
            Some(PendingLeave::CloseAfterSave | PendingLeave::SaveThenClose) => {
                return Some(SettingsHold::ClosingAfterSave);
            }
            Some(PendingLeave::SaveThenSection(_)) => return Some(SettingsHold::Saving),
            _ => {}
        }
        if self.diagnostics_in_progress() {
            return Some(SettingsHold::Diagnostics);
        }
        (!self.can_close_settings()).then_some(if settings.scope.is_meeting_only() {
            SettingsHold::SavingOnePage
        } else {
            SettingsHold::Saving
        })
    }

    /// A save that Settings must wait for before it closes, so its result
    /// is not lost with the window.
    pub(crate) fn settings_saving(&self) -> bool {
        self.text_size.saving
            || self.hint_shortcut.saving
            || self.panel_opacity.saving
            || self.answer_language.is_saving()
            || self
                .preparation
                .as_ref()
                .is_some_and(|prep| prep.next_whisper_language.is_saving())
    }

    /// Whether this connection is the one answers currently use.
    pub(crate) fn answer_route_is_active(&self, editor: AnswerSettingsEditor) -> bool {
        let route = self.answer_route_selection();
        match editor {
            AnswerSettingsEditor::Local => route.local_answer.is_some(),
            AnswerSettingsEditor::Api => route.api_answer.is_some(),
            AnswerSettingsEditor::Custom => route.custom_answer.is_some(),
            AnswerSettingsEditor::ChatGpt => route.chatgpt_answer.is_some(),
            AnswerSettingsEditor::GrokBuild => route.grok_build_answer.is_some(),
        }
    }

    /// Ask before a close or section switch would drop unsaved edits in
    /// the open editor. An editor without unsaved edits closes quietly.
    pub(crate) fn guard_leave(&mut self, leave: PendingLeave, host: &dyn InstructionsHost) -> bool {
        if !self.meeting_context.is_open() {
            return false;
        }
        let language = self.settings_language();
        if !self.meeting_context.has_unsaved_changes(host, language) {
            self.meeting_context.close(host);
            return false;
        }
        if let Some(settings) = &mut self.settings {
            settings.leave = Some(leave);
        }
        true
    }

    /// Read the saved meeting context again after a failed or unknown save.
    pub(crate) fn reload_meeting_context(&mut self, host: &dyn InstructionsHost) -> bool {
        if self.meeting_context.available() && !self.meeting_context.requires_reload() {
            return false;
        }
        if let Some(saved) = answer_models_settings::read_saved_settings() {
            let language = self.settings_language();
            self.meeting_context.settle(
                freely_mac_host::protocol::MeetingContextSettings::from_preferences(
                    &saved.preferences,
                ),
                host,
                language,
            );
        }
        // The page says when a Reload still could not read the instructions.
        let recovered = self.meeting_context.available();
        if let Some(settings) = &mut self.settings {
            settings.context_reload_failed = !recovered || self.meeting_context.requires_reload();
        }
        recovered
    }

    /// Switch the interface language the same way meeting preparation does:
    /// it applies at once and is saved at once where Freely can, and
    /// always with the next meeting.
    pub(crate) fn choose_interface_language(
        &mut self,
        id: WindowId,
        language: MeetingLanguage,
    ) -> bool {
        if !self.interface_visible() || self.settings.as_ref().is_none_or(|s| s.id != id) {
            return false;
        }
        let Some(prep) = self.preparation.as_mut().filter(|prep| !prep.submitting) else {
            return false;
        };
        prep.set_interface_language(language)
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
            // The runtime owns the panel's placement and saves the lock
            // itself; see Self::begin_position_lock.
            InterfaceChange::PositionLock { .. } => None,
        }
    }

    /// Starts saving the position lock chosen in Settings. The panel's own
    /// lock action stays unavailable while Settings is open.
    pub(crate) fn begin_position_lock(&mut self, id: WindowId, locked: bool) -> bool {
        if !self.interface_visible()
            || self.settings.as_ref().is_none_or(|s| s.id != id)
            || self.position_saving
            || self.position_locked == locked
        {
            return false;
        }
        self.position_saving = true;
        self.position_error = false;
        true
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

    /// Settings opens before the shortcut state arrives. The shortcut list
    /// shows a loading line until it does.
    pub(crate) fn can_open_settings(&self) -> bool {
        !self.session_running && !self.diagnostics_in_progress() && self.can_open_setup_editor()
    }

    pub(crate) fn can_open_meeting_privacy(&self) -> bool {
        !self.compact_meeting && self.can_collapse_meeting() && self.can_open_setup_editor()
    }

    pub(crate) fn can_open_meeting_answer_language(&self) -> bool {
        self.can_open_meeting_privacy() && self.session.active_session_id().is_some()
    }

    /// The Settings window is open while no meeting runs. It holds the
    /// choices it shares with Prepare, so Prepare waits for it to close
    /// and says so.
    pub(crate) fn settings_hold_setup(&self) -> bool {
        !self.session_running && self.preparation.is_some() && self.settings.is_some()
    }

    /// Prepare's one step back to the Settings window that holds its
    /// choices, bound to that window.
    pub(crate) fn show_settings_control(&self) -> Option<SettingsControl> {
        self.settings
            .as_ref()
            .filter(|_| self.settings_hold_setup())
            .map(|settings| SettingsControl::Show(settings.id))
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
            && !matches!(
                prep.page,
                SetupPage::Preparation | SetupPage::Speech | SetupPage::Ready
            )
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

    /// The Settings section the open setup editor returns to, when the
    /// Settings window opened it. Settings hands these editors to the
    /// panel: local answers, API key, custom server, ChatGPT, Grok Build
    /// and cloud transcription.
    pub(crate) fn editor_from_settings(&self) -> Option<SettingsSection> {
        [
            self.local_answers
                .as_ref()
                .filter(|pane| pane.open)
                .map(|pane| pane.origin),
            self.api_answers
                .as_ref()
                .filter(|pane| pane.open)
                .map(|pane| pane.origin),
            self.custom_answers
                .open
                .then_some(self.custom_answers.origin),
            self.cloud_speech.open.then_some(self.cloud_speech.origin),
            self.chatgpt_settings
                .open
                .then_some(self.chatgpt_settings.origin),
            self.grok_build_settings
                .open
                .then_some(self.grok_build_settings.origin),
        ]
        .into_iter()
        .flatten()
        .find_map(Origin::settings_section)
    }

    /// Settings has just handed the open setup editor to the panel: its
    /// Back names Settings and opens `section` again. Returns false when
    /// no editor opened, for example because the panel refused it.
    pub(crate) fn opened_from_settings(&mut self, section: SettingsSection) -> bool {
        let origin = if let Some(local) = self.local_answers.as_mut().filter(|pane| pane.open) {
            &mut local.origin
        } else if let Some(api) = self.api_answers.as_mut().filter(|pane| pane.open) {
            &mut api.origin
        } else if self.custom_answers.open {
            &mut self.custom_answers.origin
        } else if self.cloud_speech.open {
            &mut self.cloud_speech.origin
        } else if self.chatgpt_settings.open {
            &mut self.chatgpt_settings.origin
        } else if self.grok_build_settings.open {
            &mut self.grok_build_settings.origin
        } else {
            return false;
        };
        *origin = Origin::Settings(section);
        true
    }

    /// The field over a long list of models, for the list on screen.
    pub(crate) fn model_search(&self) -> Option<ModelSearch> {
        let language = self.settings_language();
        let local = self.local_answers.as_ref();
        let api = self.api_answers.as_ref();
        api.and_then(|api| api.search(language))
            .or_else(|| local.and_then(|local| local.search(language)))
            .or_else(|| self.chatgpt_settings.search(language))
            .filter(|_| !self.session_running)
    }

    /// The name of a model was typed. The cloud speech page has the same
    /// field and no list.
    pub(crate) fn find_model(&mut self, typed: &str) {
        if self.cloud_speech.open {
            return;
        }
        self.custom_answers.find(typed);
        self.chatgpt_settings.find(typed);
        if let Some(api) = &mut self.api_answers {
            api.find(typed);
        }
        if let Some(local) = &mut self.local_answers {
            local.find(typed);
        }
    }

    /// The text of a field changed. What was wrong with it is out of date,
    /// and a key may no longer belong to where it would go.
    pub(crate) fn typed_in(&mut self, field: Field, panel: &NativePanel) {
        let language = self.settings_language();
        self.cloud_speech.typed_in(field, panel, language);
        self.custom_answers.typed_in(field);
        if let Some(api) = &mut self.api_answers {
            api.typed_in(field);
        }
        if let Some(local) = &mut self.local_answers {
            local.typed_in(field);
        }
    }

    /// The open editor saved its connection, or removed it, and has nothing
    /// left to say. True for a connection that is in use now.
    pub(crate) fn settled_editor(&self) -> Option<bool> {
        let local = self.local_answers.as_ref();
        let api = self.api_answers.as_ref();
        if let Some(pane) = local.filter(|pane| pane.settled()) {
            return Some(pane.saved.is_some());
        }
        if let Some(pane) = api.filter(|pane| pane.settled()) {
            return Some(pane.saved.is_some());
        }
        [
            (
                self.custom_answers.settled(),
                self.custom_answers.saved.is_some(),
            ),
            (
                self.cloud_speech.settled(),
                self.cloud_speech.saved.is_some(),
            ),
            (
                self.chatgpt_settings.settled(),
                self.chatgpt_settings.selected().is_some(),
            ),
            (
                self.grok_build_settings.settled(),
                self.grok_build_settings.selected().is_some(),
            ),
        ]
        .into_iter()
        .find_map(|(settled, saved)| settled.then_some(saved))
    }

    /// After an editor action: the Settings section to open again, when
    /// the editor Settings opened (`before`, read before the action) has
    /// just closed. Back, its Escape and a close after a save all end here.
    pub(crate) fn settings_return(
        &self,
        before: Option<SettingsSection>,
    ) -> Option<SettingsSection> {
        before.filter(|_| self.editor_from_settings().is_none())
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

/// What keeps Settings on its current page.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SettingsHold {
    Saving,
    /// A save in a window that shows a single page.
    SavingOnePage,
    ClosingAfterSave,
    Diagnostics,
    Hiding,
}

impl SettingsHold {
    pub(crate) fn copy(self, language: MeetingLanguage) -> &'static str {
        let (english, russian) = match self {
            Self::Saving => (
                "Saving… Other sections open when it finishes.",
                "Сохраняем… Другие разделы откроются после этого.",
            ),
            Self::SavingOnePage => ("Saving…", "Сохраняем…"),
            Self::ClosingAfterSave => (
                "Saving… Settings closes when it finishes.",
                "Сохраняем… Настройки закроются после этого.",
            ),
            Self::Diagnostics => (
                "Saving the report… Other sections open when it finishes.",
                "Сохраняем отчёт… Другие разделы откроются после этого.",
            ),
            Self::Hiding => ("Hiding Freely…", "Скрываем Freely…"),
        };
        super::text(language, english, russian)
    }
}

#[cfg(test)]
mod tests {
    use super::super::api_answers::ApiAnswers;
    use super::super::local_answers::LocalAnswers;
    use super::super::PanelView;
    use freely_mac_host::protocol::MeetingLanguage;

    #[test]
    fn the_position_lock_saves_once_from_the_visible_general_page() {
        use super::{SettingsScope, SettingsSection, SettingsSurface};
        use gpui::WindowId;
        let mut view = crate::view::tests::active_panel(Default::default());
        view.session_running = false;
        let id = WindowId::from(1);
        assert!(!view.begin_position_lock(id, true), "Settings is closed");
        view.settings = Some(SettingsSurface {
            section: SettingsSection::Privacy,
            ..SettingsSurface::new(id, SettingsScope::Preparation)
        });
        assert!(!view.begin_position_lock(id, true), "another page shows");
        view.settings.as_mut().unwrap().section = SettingsSection::Interface;
        assert!(!view.begin_position_lock(WindowId::from(2), true));
        assert!(!view.begin_position_lock(id, false), "nothing changes");
        // A failed save is forgotten when the next one starts, and a second
        // press waits for the first.
        view.position_error = true;
        assert!(view.begin_position_lock(id, true));
        assert!(view.position_saving && !view.position_error);
        assert!(!view.begin_position_lock(id, true));
    }

    #[test]
    fn an_editor_opened_from_settings_names_settings_and_returns_there_when_it_closes() {
        use super::{Origin, SettingsSection};
        let mut view = crate::view::tests::active_panel(Default::default());
        view.session_running = false;
        // With no editor open, Settings records nothing and nothing returns.
        assert!(!view.opened_from_settings(SettingsSection::AnswerModels));
        assert_eq!(view.editor_from_settings(), None);
        // An editor opened from Prepare keeps Prepare's way back.
        let mut local = LocalAnswers::new(None);
        local.open = true;
        local.origin = Origin::MeetingSetup;
        view.local_answers = Some(local);
        let before = view.editor_from_settings();
        assert_eq!(before, None);
        view.local_answers.as_mut().unwrap().open = false;
        assert_eq!(view.settings_return(before), None);
        // Settings hands the same editor over: Back names Settings.
        view.local_answers.as_mut().unwrap().open = true;
        assert!(view.opened_from_settings(SettingsSection::AnswerModels));
        let origin = view.local_answers.as_ref().unwrap().origin;
        assert_eq!(origin, Origin::Settings(SettingsSection::AnswerModels));
        assert_eq!(
            origin.back_label(MeetingLanguage::English),
            "Back to Settings"
        );
        assert_eq!(
            origin.back_label(MeetingLanguage::Russian),
            "Назад к настройкам"
        );
        let before = view.editor_from_settings();
        assert_eq!(before, Some(SettingsSection::AnswerModels));
        // A step that keeps the editor open stays in the panel.
        assert_eq!(view.settings_return(before), None);
        // Back closes it, and Settings opens again on AI answers.
        view.local_answers.as_mut().unwrap().open = false;
        assert_eq!(
            view.settings_return(before),
            Some(SettingsSection::AnswerModels)
        );
        // Every editor Settings hands over returns to its own section.
        type OpenFlag = fn(&mut PanelView) -> &mut bool;
        let editors: [(OpenFlag, SettingsSection); 5] = [
            (
                |view| &mut view.cloud_speech.open,
                SettingsSection::SoundAndSpeech,
            ),
            (
                |view| &mut view.custom_answers.open,
                SettingsSection::AnswerModels,
            ),
            (
                |view| &mut view.chatgpt_settings.open,
                SettingsSection::AnswerModels,
            ),
            (
                |view| &mut view.grok_build_settings.open,
                SettingsSection::AnswerModels,
            ),
            (
                |view| {
                    &mut view
                        .api_answers
                        .get_or_insert_with(|| ApiAnswers::new(None))
                        .open
                },
                SettingsSection::AnswerModels,
            ),
        ];
        for (open, section) in editors {
            *open(&mut view) = true;
            assert!(view.opened_from_settings(section));
            let before = view.editor_from_settings();
            assert_eq!(before, Some(section));
            assert_eq!(view.settings_return(before), None);
            *open(&mut view) = false;
            assert_eq!(view.settings_return(before), Some(section));
        }
        // A closed editor keeps its last way back. Until it opens again, no
        // action returns to Settings, such as the answer to the cloud
        // audio question that a meeting start asks.
        assert_eq!(
            view.cloud_speech.origin,
            Origin::Settings(SettingsSection::SoundAndSpeech)
        );
        let before = view.editor_from_settings();
        assert_eq!(before, None);
        assert_eq!(view.settings_return(before), None);
    }
}
