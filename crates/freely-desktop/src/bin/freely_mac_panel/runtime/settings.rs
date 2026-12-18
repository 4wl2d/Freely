//! Settings shares the primary PanelView. Only the runtime owns the native
//! SettingsWindow. Closing or replacing it invalidates its queued controls.

use super::{publish, publish_if_some, PanelRuntime};
use crate::appearance::DEFAULT_REM;
use crate::model::ModelPreparation;
use crate::native::{InstructionsHost, NativePanel};
use crate::settings_window::{
    SettingsControl, SettingsScope, SettingsSection, SettingsWindow, SharingPreparation,
};
use crate::view::answer_models_settings::{AnswerLanguageControl, SavedOptions};
use crate::view::cloud_speech_ui::Action as CloudSpeechAction;
use crate::view::meeting_context::Action as MeetingContextAction;
use crate::view::whisper_language::WhisperLanguageControl;
use crate::Message;
use anyhow::ensure;
use freely_mac_host::protocol::{
    DisplayShareRecovery, HintShortcutError, HintShortcutState, LanguageSaveError,
    MeetingContextSaveFailure, MeetingContextSettings, MeetingLanguage, PanelEvent,
    PanelOpacityError, TextSizeError, WhisperLanguage,
};
use freely_storage::{DesktopLocalSpeechModel, PreferencesError};
use gpui::{px, AsyncApp, WindowId};
use objc2_app_kit::NSTextInputClient;
use uuid::Uuid;

impl PanelRuntime {
    pub(super) fn visible_settings(&self, id: WindowId) -> bool {
        self.settings
            .as_ref()
            .is_some_and(|window| window.id() == id && window.is_visible())
    }

    pub(super) fn open_settings(
        &mut self,
        cx: &mut AsyncApp,
        scope: SettingsScope,
        section: Option<SettingsSection>,
    ) -> anyhow::Result<()> {
        if !self.desktop || self.hidden || scope.is_meeting_only() != self.session_running(cx)? {
            return Ok(());
        }
        if let Some(opened) = &mut self.settings {
            if !scope.is_meeting_only() && !opened.scope().is_meeting_only() {
                opened.focus(cx)?;
            }
            return Ok(());
        }
        if !self.panel.window.isVisible()
            || (scope.is_meeting_only() && self.panel.question.editor.hasMarkedText())
        {
            return Ok(());
        }
        match SettingsWindow::open(self.window, scope, cx, self.mtm, &self.send) {
            Ok(Some(opened)) => {
                // A shortcut or the status item can open Settings before
                // mouse-up. Retire the guides and save the still-visible frame.
                self.panel.cancel_drag();
                self.end_drag()?;
                // A floating panel would cover a normal Settings window.
                self.panel.window.orderOut(None);
                let id = opened.id();
                self.settings = Some(opened);
                if let Some(section) =
                    section.filter(|section| *section != SettingsSection::Interface)
                {
                    self.select_section(cx, id, section)?;
                }
            }
            Ok(None) => {}
            Err(_) => self.window.update(cx, |view, _, cx| {
                view.settings = None;
                view.settings_error = true;
                cx.notify();
            })?,
        }
        Ok(())
    }

    pub(super) fn dismiss_settings(
        &mut self,
        cx: &mut AsyncApp,
        id: WindowId,
    ) -> anyhow::Result<()> {
        if !self.hidden
            && self
                .settings
                .as_ref()
                .is_some_and(|settings| settings.id() == id)
            && self.can_close_settings(cx)?
            && self.close_settings(cx)?
        {
            self.panel.show()?;
        }
        Ok(())
    }

    pub(super) fn can_close_settings(&self, cx: &mut AsyncApp) -> anyhow::Result<bool> {
        self.window.update(cx, |view, _, cx| {
            if self
                .settings
                .as_ref()
                .is_some_and(SettingsWindow::context_composing)
            {
                view.meeting_context.finish_composition_before_editing();
                cx.notify();
                return false;
            }
            view.can_close_settings()
        })
    }

    pub(super) fn retire_meeting_settings(&mut self, cx: &mut AsyncApp) -> anyhow::Result<bool> {
        let Some(opened) = self
            .settings
            .as_ref()
            .filter(|opened| opened.scope().is_meeting_only())
        else {
            return Ok(false);
        };
        let id = opened.id();
        // The host still owns a pending Hide for full-display sharing.
        // Its Hide command closes both windows, or its rejection lets us show the primary panel.
        let can_retire = self.window.read_with(cx, |view, _| {
            view.settings.as_ref().is_some_and(|surface| {
                surface.id == id && surface.sharing != SharingPreparation::Pending
            })
        })?;
        Ok(can_retire && self.close_settings(cx)?)
    }

    pub(super) fn close_settings(&mut self, cx: &mut AsyncApp) -> anyhow::Result<bool> {
        if let Some(settings) = self.settings.take() {
            ensure!(
                self.export_dialog.cancel(),
                "the settings save sheet remained visible"
            );
            settings.close(cx)?;
            // ParentClosed can race cancellation. Always close the native window first.
            let _ = publish(&PanelEvent::TestDisplayShareRecovery {
                revision: self.revision,
                enabled: false,
            });
            return Ok(true);
        }
        Ok(false)
    }

    pub(super) fn reveal(&mut self, cx: &mut AsyncApp, revision: u64) -> anyhow::Result<()> {
        if revision == self.revision && (self.settings.is_none() || self.can_close_settings(cx)?) {
            self.close_settings(cx)?;
            self.panel.show()?;
        }
        Ok(())
    }

    pub(super) fn settings_control(
        &mut self,
        cx: &mut AsyncApp,
        control: SettingsControl,
    ) -> anyhow::Result<()> {
        use SettingsControl::*;
        let id = control.window_id();
        if !self.visible_settings(id) {
            return Ok(());
        }
        match control {
            Select(_, section) => self.select_section(cx, id, section)?,
            Done(_)
                if self
                    .window
                    .read_with(cx, |view, _| view.interface_visible())? =>
            {
                self.dismiss_settings(cx, id)?
            }
            Done(_) => {}
            Interface(_, change) => {
                let event = self.window.update(cx, |view, _, cx| {
                    let event = view.edit_interface(id, change);
                    if event.is_some() {
                        cx.notify();
                    }
                    event
                })?;
                publish_if_some(event)?;
            }
            RefreshSpeechSources(_) => {
                self.window.update(cx, |view, _, cx| {
                    if view.settings.as_ref().is_some_and(|settings| {
                        settings.id == id && settings.section == SettingsSection::SoundAndSpeech
                    }) {
                        if let Some(prep) = &mut view.preparation {
                            prep.refresh_sources();
                            cx.notify();
                        }
                    }
                })?;
            }
            ConfigureCloudSpeech(_) => {
                if self.window.read_with(cx, |view, _| {
                    view.can_close_settings()
                        && !view.session_running
                        && view.settings.as_ref().is_some_and(|settings| {
                            settings.id == id && settings.section == SettingsSection::SoundAndSpeech
                        })
                })? && self.close_settings(cx)?
                {
                    self.panel.show()?;
                    let _ = self
                        .send
                        .send(Message::CloudSpeech(CloudSpeechAction::Open));
                }
            }
            OpenAnswerEditor(_, editor) => {
                let previous = self
                    .settings
                    .as_ref()
                    .and_then(SettingsWindow::previous_frontmost);
                if self
                    .window
                    .read_with(cx, |view, _| view.can_edit_answer_models(id))?
                    && self.close_settings(cx)?
                {
                    self.panel.show()?;
                    self.panel.focus_after_settings_handoff(previous);
                    let _ = self.send.send(editor.open());
                }
            }
            EditAnswerOption(_, revision, action) => self.window.update(cx, |view, _, cx| {
                if !view.can_edit_answer_models(id) {
                    return;
                }
                let Some(settings) = &mut view.settings else {
                    return;
                };
                if let Some(saved) = settings
                    .answer_options
                    .as_ref()
                    .filter(|saved| saved.revision == revision)
                {
                    settings.answer_options = saved.edit(action);
                    cx.notify();
                }
            })?,
            ChooseAnswerLanguage(choice) => self.answer_language(cx, choice)?,
            ChooseNextWhisperLanguage(choice) => self.whisper_language(cx, choice)?,
            ChooseSpeechLanguage(_, language) => self.setup_language(cx, id, language)?,
            TestPrivacyRecovery(_) | EnablePrivacyRecovery(_) => {
                let enable = matches!(control, EnablePrivacyRecovery(_));
                let allowed = self.window.read_with(cx, |view, _| {
                    (!enable || view.display_share_recovery.checking)
                        && view.settings.as_ref().is_some_and(|settings| {
                            settings.id == id
                                && settings.section == SettingsSection::Privacy
                                && settings.sharing != SharingPreparation::Pending
                        })
                })?;
                if allowed {
                    publish(&if enable {
                        PanelEvent::EnableDisplayShareRecovery {
                            revision: self.revision,
                        }
                    } else {
                        PanelEvent::TestDisplayShareRecovery {
                            revision: self.revision,
                            enabled: true,
                        }
                    })?;
                }
            }
            HideForSharing(_) => self.prepare_sharing(cx, id)?,
        }
        Ok(())
    }

    fn select_section(
        &mut self,
        cx: &mut AsyncApp,
        id: WindowId,
        section: SettingsSection,
    ) -> anyhow::Result<()> {
        let (leave_privacy, check_model) = self.window.update(cx, |view, _, cx| {
            if !view.can_navigate_settings()
                || !view
                    .settings
                    .as_ref()
                    .is_some_and(|settings| settings.id == id && settings.scope.allows(section))
            {
                return (false, false);
            }
            let answer_options =
                if section == SettingsSection::AnswerModels && !view.session_running {
                    SavedOptions::load(&view.answer_route_selection())
                } else {
                    None
                };
            let Some(settings) = &mut view.settings else {
                return (false, false);
            };
            let leave_privacy =
                settings.section == SettingsSection::Privacy && section != SettingsSection::Privacy;
            let section_changed = settings.section != section;
            settings.section = section;
            settings.answer_options = answer_options;
            if section_changed {
                view.renew_model_controls();
                view.answer_language.renew_controls();
            }
            if leave_privacy {
                view.display_share_recovery.checking = false;
                view.display_share_recovery.unlock_tested = false;
                view.display_share_recovery.show_tested = false;
            }
            let check_model = if section == SettingsSection::SoundAndSpeech {
                let local = view.cloud_speech.saved.is_none();
                view.preparation.as_mut().is_some_and(|prep| {
                    prep.refresh_sources();
                    local
                        && ModelPreparation::needs_settings_check(
                            prep.model.as_ref(),
                            section_changed,
                        )
                })
            } else {
                false
            };
            cx.notify();
            (leave_privacy, check_model)
        })?;
        if leave_privacy {
            publish(&PanelEvent::TestDisplayShareRecovery {
                revision: self.revision,
                enabled: false,
            })?;
        }
        if check_model {
            self.reload_local_model(cx)?;
        }
        Ok(())
    }

    pub(super) fn answer_language(
        &self,
        cx: &mut AsyncApp,
        control: AnswerLanguageControl,
    ) -> anyhow::Result<()> {
        let request = self.window.update(cx, |view, _, cx| {
            if view.answer_language_control(control.window, control.selected) != Some(control) {
                return None;
            }
            let (request_id, expected) = view.answer_language.begin(control)?;
            let session_id = view
                .session
                .active_session_id()
                .filter(|_| view.session_running)
                .map(str::to_owned);
            cx.notify();
            Some((request_id, expected, session_id))
        })?;
        if let Some((request_id, expected, session_id)) = request {
            publish(&PanelEvent::SetAnswerLanguage {
                revision: self.revision,
                request_id,
                session_id,
                expected,
                selected: control.selected,
            })?;
        }
        Ok(())
    }

    pub(super) fn whisper_language(
        &self,
        cx: &mut AsyncApp,
        control: WhisperLanguageControl,
    ) -> anyhow::Result<()> {
        let event = self.window.update(cx, |view, _, cx| {
            if view.next_whisper_language_control(control.window, control.selected) != Some(control)
            {
                return None;
            }
            let session_id = view.session.active_session_id()?.to_owned();
            let prep = view.preparation.as_mut()?;
            let DesktopLocalSpeechModel::Whisper { model_id } = &prep.local_speech else {
                return None;
            };
            let expected_model = model_id.clone();
            let expected_language = prep.choices.speech_language.clone()?;
            let request_id = prep
                .next_whisper_language
                .begin(control, &expected_language)?;
            cx.notify();
            Some(PanelEvent::SetWhisperLanguage {
                revision: self.revision,
                request_id,
                session_id,
                expected_model,
                expected_language,
                selected: control.selected,
            })
        })?;
        publish_if_some(event)?;
        Ok(())
    }

    pub(super) fn setup_language(
        &self,
        cx: &mut AsyncApp,
        id: WindowId,
        language: WhisperLanguage,
    ) -> anyhow::Result<()> {
        self.window.update(cx, |view, _, cx| {
            if view.session_running
                || view.cloud_speech.saved.is_some()
                || !view.settings.as_ref().is_some_and(|settings| {
                    settings.id == id && settings.section == SettingsSection::SoundAndSpeech
                })
            {
                return;
            }
            if let Some(prep) = view.preparation.as_mut().filter(|prep| {
                !prep.local_speech_busy()
                    && matches!(prep.local_speech, DesktopLocalSpeechModel::Whisper { .. })
            }) {
                prep.choices.speech_language = Some(language.preference().into());
                cx.notify();
            }
        })?;
        Ok(())
    }

    pub(super) fn prepare_sharing(&self, cx: &mut AsyncApp, id: WindowId) -> anyhow::Result<()> {
        let accepted = self.window.update(cx, |view, _, cx| {
            if !view.can_prepare_display_share() {
                return false;
            }
            let Some(settings) = view.settings.as_mut().filter(|settings| {
                settings.id == id
                    && settings.section == SettingsSection::Privacy
                    && settings.sharing != SharingPreparation::Pending
            }) else {
                return false;
            };
            settings.sharing = SharingPreparation::Pending;
            cx.notify();
            true
        })?;
        if accepted {
            publish(&PanelEvent::PrepareDisplayShare {
                revision: self.revision,
            })?;
        }
        Ok(())
    }

    pub(super) fn recovery_status(
        &self,
        cx: &mut AsyncApp,
        revision: u64,
        status: DisplayShareRecovery,
    ) -> anyhow::Result<()> {
        if revision != self.revision {
            return Ok(());
        }
        self.window.update(cx, |view, _, cx| {
            view.display_share_recovery = status;
            cx.notify();
        })?;
        Ok(())
    }

    pub(super) fn recovery_failed(
        &mut self,
        cx: &mut AsyncApp,
        revision: u64,
    ) -> anyhow::Result<()> {
        if revision != self.revision {
            return Ok(());
        }
        let rejected = self.window.update(cx, |view, _, cx| {
            if let Some(settings) = &mut view.settings {
                if settings.sharing == SharingPreparation::Pending {
                    settings.sharing = SharingPreparation::Failed;
                    cx.notify();
                    return true;
                }
            }
            false
        })?;
        if rejected && !self.session_running(cx)? && self.retire_meeting_settings(cx)? {
            self.panel.show()?;
        }
        Ok(())
    }

    pub(super) fn opacity_saved(
        &self,
        cx: &mut AsyncApp,
        result: Result<f64, PanelOpacityError>,
    ) -> anyhow::Result<()> {
        self.window.update(cx, |view, _, cx| {
            view.panel_opacity.saving = false;
            view.panel_opacity.error = result.err();
            if let Ok(opacity) = result {
                view.panel_opacity.saved = Some(opacity);
            }
            cx.notify();
        })?;
        self.refresh_appearance(cx)
    }

    pub(super) fn text_size_saved(
        &self,
        cx: &mut AsyncApp,
        result: Result<u8, TextSizeError>,
    ) -> anyhow::Result<()> {
        self.window.update(cx, |view, window, cx| {
            view.text_size.saving = false;
            view.text_size.error = result.err();
            if let Ok(percent) = result {
                view.text_size.saved = percent;
                apply_text_size(window, &self.panel, percent);
            }
            cx.notify();
        })?;
        if let (Some(settings), Ok(percent)) = (&self.settings, result) {
            settings.set_text_size(cx, percent)?;
        }
        Ok(())
    }

    pub(super) fn hint_status(
        &self,
        cx: &mut AsyncApp,
        status: HintShortcutState,
    ) -> anyhow::Result<()> {
        self.window.update(cx, |view, _, cx| {
            view.hint_shortcut.state = Some(status);
            cx.notify();
        })?;
        Ok(())
    }

    pub(super) fn hint_saved(
        &self,
        cx: &mut AsyncApp,
        result: Result<(), HintShortcutError>,
    ) -> anyhow::Result<()> {
        self.window.update(cx, |view, _, cx| {
            view.hint_shortcut.saving = false;
            view.hint_shortcut.error = result.err();
            cx.notify();
        })?;
        Ok(())
    }

    pub(super) fn answer_language_saved(
        &self,
        cx: &mut AsyncApp,
        request_id: u64,
        result: Result<MeetingLanguage, LanguageSaveError>,
    ) -> anyhow::Result<()> {
        self.window.update(cx, |view, _, cx| {
            if view.answer_language.finish(request_id, result) {
                cx.notify();
            }
        })?;
        Ok(())
    }

    pub(super) fn whisper_language_saved(
        &self,
        cx: &mut AsyncApp,
        request_id: u64,
        result: Result<WhisperLanguage, LanguageSaveError>,
    ) -> anyhow::Result<()> {
        self.window.update(cx, |view, _, cx| {
            if view.preparation.as_mut().is_some_and(|prep| {
                prep.next_whisper_language.finish(
                    request_id,
                    result,
                    &mut prep.choices.speech_language,
                )
            }) {
                cx.notify();
            }
        })?;
        Ok(())
    }

    pub(super) fn settings_context(
        &self,
        cx: &mut AsyncApp,
        id: WindowId,
        action: MeetingContextAction,
        running: bool,
    ) -> anyhow::Result<()> {
        if running {
            return Ok(());
        }
        if let Some(settings) = &self.settings {
            if let Some(event) = settings.context_action(cx, id, action)? {
                publish(&event)?;
            }
        }
        Ok(())
    }

    pub(super) fn profile_imported(
        &self,
        cx: &mut AsyncApp,
        id: WindowId,
        revision: Uuid,
        result: Result<Option<String>, PreferencesError>,
        running: bool,
    ) -> anyhow::Result<()> {
        if let Some(settings) = self
            .settings
            .as_ref()
            .filter(|settings| !running && settings.id() == id)
        {
            settings.profile_imported(cx, revision, result)?;
        }
        Ok(())
    }

    pub(super) fn meeting_context(
        &self,
        cx: &mut AsyncApp,
        action: MeetingContextAction,
        running: bool,
    ) -> anyhow::Result<()> {
        if running || self.settings.is_some() {
            return Ok(());
        }
        let event = self.window.update(cx, |view, window, cx| {
            if matches!(
                action,
                MeetingContextAction::Open | MeetingContextAction::OpenNotes
            ) && !(self.panel.window.isVisible() && view.can_open_setup_editor())
            {
                return None;
            }
            let language = view.preparation.as_ref()?.choices.interface_language;
            if let MeetingContextAction::EditorTab { backwards } = action {
                if view.meeting_context.is_open() {
                    if backwards {
                        window.focus_prev();
                    } else {
                        window.focus_next();
                    }
                }
                return None;
            }
            let event = view.meeting_context.action(action, &self.panel, language);
            cx.notify();
            event
        })?;
        publish_if_some(event)?;
        Ok(())
    }

    pub(super) fn context_saved(
        &self,
        cx: &mut AsyncApp,
        result: Result<MeetingContextSettings, MeetingContextSaveFailure>,
    ) -> anyhow::Result<()> {
        self.window.update(cx, |view, _, cx| {
            let owner = self
                .settings
                .as_ref()
                .map_or(&self.panel as &dyn InstructionsHost, |settings| {
                    settings as &dyn InstructionsHost
                });
            view.meeting_context.saved(result, owner);
            cx.notify();
        })?;
        Ok(())
    }
}

pub(super) fn apply_text_size(window: &mut gpui::Window, panel: &NativePanel, percent: u8) {
    let scale = f32::from(percent) / 100.0;
    window.set_rem_size(px(DEFAULT_REM * scale));
    panel.set_text_scale(f64::from(scale));
    window.refresh();
}
