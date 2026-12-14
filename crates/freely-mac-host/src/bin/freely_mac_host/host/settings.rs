//! Authenticate edits against the current meeting and display-sharing state.
//! Persistence policies live beside the relevant setting. The originating
//! panel owns the receipt until delivery or process exit.

mod appearance;
mod connections;
mod custom_answer;
mod hint_shortcut;
mod meeting;
mod meeting_context;
mod placement;
#[cfg(test)]
mod tests;

use super::{DisplayShare, Host};
use appearance::{save_answer_language, save_panel_opacity, save_text_size, save_whisper_language};
pub(super) use connections::ApiAnswerSelection;
use connections::{save_api_answer, save_cloud_speech, save_local_answer, save_local_speech_model};
use freely_mac_host::local::DESKTOP_RELEASE;
use freely_mac_host::protocol::{
    ApiAnswerSettingsFailure, CustomAnswerSettingsRequest, HintShortcutError, LanguageSaveError,
    MeetingContextSave, MeetingContextSaveFailure, MeetingLanguage, PanelOpacityError,
    TextSizeError, WhisperLanguage,
};
use freely_storage::{
    CloudSpeechSettings, DesktopLocalSpeechModel, DesktopSettingsStore, LocalAnswerSettings,
    ShortcutChord,
};
pub(super) use hint_shortcut::desktop_shortcuts;
use hint_shortcut::save_hint_shortcut;
pub(super) use meeting::{meeting_preparation, save_meeting_preparation};
pub(super) use placement::{last_panel_placement, PanelWrites};

const CONNECTION_SETTINGS_UNAVAILABLE: &str =
    "Return to meeting preparation before changing the connection.";
pub(super) const CONNECTION_SETTINGS_UNCONFIRMED: &str =
    "Hide and reopen Freely to confirm the saved connection before starting.";

impl Host {
    pub(super) fn settings_panel_revision(&self) -> Option<u64> {
        if !DESKTOP_RELEASE
            || !self.desired_visible
            || self.quitting
            || self.pending_start.is_some()
            || self.session.is_some()
            || self.shell.display_share() != DisplayShare::Inactive
        {
            return None;
        }
        self.panel
            .as_ref()
            .filter(|panel| panel.visible && !panel.is_closing())
            .map(|panel| panel.revision)
    }

    fn editable_desktop_settings(&self) -> Option<&DesktopSettingsStore> {
        self.desktop_settings.as_ref().filter(|_| {
            !self.quitting
                && self.pending_start.is_none()
                && !self.connection_settings_unconfirmed
                && !self.grok_build_settings_busy()
                && self.shell.display_share() == DisplayShare::Inactive
        })
    }

    fn connection_settings_store(&self) -> Option<&DesktopSettingsStore> {
        self.editable_desktop_settings()
            .filter(|_| self.session.is_none())
    }

    pub(super) fn set_local_answer(&mut self, connection: Option<LocalAnswerSettings>) {
        let result = if let Some(store) = self.connection_settings_store() {
            save_local_answer(store, connection).map_err(|error| error.to_string())
        } else {
            Err(CONNECTION_SETTINGS_UNAVAILABLE.into())
        };
        if let Some(panel) = &mut self.panel {
            panel.replies.local_answer = Some(result);
        }
    }

    fn update_connection<T>(
        &mut self,
        update: impl FnOnce(&DesktopSettingsStore) -> Result<T, ApiAnswerSettingsFailure>,
    ) -> Result<T, ApiAnswerSettingsFailure> {
        let result = self
            .connection_settings_store()
            .ok_or_else(|| {
                ApiAnswerSettingsFailure::Rejected(CONNECTION_SETTINGS_UNAVAILABLE.into())
            })
            .and_then(update);
        if matches!(
            result,
            Err(ApiAnswerSettingsFailure::PublicationUnknown(_)
                | ApiAnswerSettingsFailure::SelectionChanged)
        ) {
            self.connection_settings_unconfirmed = true;
        }
        result
    }

    pub(super) fn set_api_answer(&mut self, selection: ApiAnswerSelection) {
        let result = self.update_connection(|store| save_api_answer(store, selection));
        if let Some(panel) = &mut self.panel {
            panel.replies.api_answer = Some(result);
        }
    }

    pub(super) fn set_custom_answer(&mut self, request: CustomAnswerSettingsRequest) {
        let result = self.update_connection(|store| custom_answer::save(store, request));
        if result
            .as_ref()
            .is_ok_and(|update| update.durability_warning)
        {
            self.connection_settings_unconfirmed = true;
        }
        if let Some(panel) = &mut self.panel {
            panel.replies.custom_answer = Some(result);
        }
    }

    pub(super) fn set_cloud_speech(&mut self, connection: Option<CloudSpeechSettings>) {
        let result = self.update_connection(|store| save_cloud_speech(store, connection));
        if let Some(panel) = &mut self.panel {
            panel.replies.cloud_speech = Some(result);
        }
    }

    pub(super) fn set_local_speech_model(&mut self, model: DesktopLocalSpeechModel) {
        let result = self.update_connection(|store| save_local_speech_model(store, model));
        if let Some(panel) = &mut self.panel {
            panel.replies.local_speech = Some(result);
        }
    }

    pub(super) fn set_hint_shortcut(
        &mut self,
        expected: Option<ShortcutChord>,
        selected: Option<ShortcutChord>,
    ) {
        let result = self
            .connection_settings_store()
            .ok_or(HintShortcutError::Busy)
            .and_then(|store| save_hint_shortcut(store, expected, selected));
        let result = result.map(|shortcuts| self.hotkeys.replace_bindings(&shortcuts));
        if let Some(panel) = &mut self.panel {
            panel.replies.hint_shortcut = Some(result);
        }
    }

    pub(super) fn set_panel_opacity(&mut self, expected: f64, selected: f64) {
        let result = self
            .connection_settings_store()
            .ok_or(PanelOpacityError::Busy)
            .and_then(|store| save_panel_opacity(store, expected, selected));
        if let Some(panel) = self.panel.as_mut() {
            panel.replies.panel_opacity = Some(result);
        }
    }

    pub(super) fn set_text_size(&mut self, expected: u8, selected: u8) {
        let result = self
            .connection_settings_store()
            .filter(|_| self.desired_visible)
            .ok_or(TextSizeError::Busy)
            .and_then(|store| save_text_size(store, expected, selected));
        if let Some(panel) = self.panel.as_mut() {
            panel.replies.text_size = Some(result);
        }
    }

    pub(super) fn set_answer_language(
        &mut self,
        request_id: u64,
        session_id: Option<&str>,
        expected: &str,
        selected: MeetingLanguage,
    ) {
        let store = match session_id {
            Some(session_id) => self.active_meeting_settings_store(session_id),
            None => self.connection_settings_store(),
        };
        let result = store
            .ok_or(LanguageSaveError::Busy)
            .and_then(|store| save_answer_language(store, expected, selected));
        if let Some(panel) = self.panel.as_mut() {
            panel.replies.answer_language = Some((request_id, result));
        }
    }

    pub(super) fn set_whisper_language(
        &mut self,
        request_id: u64,
        session_id: &str,
        expected_model: &str,
        expected_language: &str,
        selected: WhisperLanguage,
    ) {
        let result = self
            .active_meeting_settings_store(session_id)
            .ok_or(LanguageSaveError::Busy)
            .and_then(|store| {
                save_whisper_language(store, expected_model, expected_language, selected)
            });
        if let Some(panel) = self.panel.as_mut() {
            panel.replies.whisper_language = Some((request_id, result));
        }
    }

    fn active_meeting_settings_store(&self, session_id: &str) -> Option<&DesktopSettingsStore> {
        self.editable_desktop_settings().filter(|_| {
            self.session_snapshot.active_session_id() == Some(session_id)
                && self.session.as_ref().is_some_and(|session| {
                    !session.ending() && session.export_panel_revision.is_none()
                })
        })
    }

    pub(super) fn set_meeting_context(&mut self, edit: MeetingContextSave) {
        let result = self
            .connection_settings_store()
            .ok_or(MeetingContextSaveFailure::Unavailable)
            .and_then(|store| meeting_context::save(store, edit));
        if matches!(
            &result,
            Err(MeetingContextSaveFailure::SelectionChanged
                | MeetingContextSaveFailure::PublicationUnknown)
        ) {
            self.connection_settings_unconfirmed = true;
        }
        if let Some(panel) = &mut self.panel {
            panel.replies.meeting_context = Some(result);
        }
    }
}
