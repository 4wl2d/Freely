//! Restore the same entity after Hide. A failed or indeterminate write is
//! reconciled against the host's new read, leaving unrelated drafts alone.

use super::*;
use crate::native::NativePanel;
use freely_mac_host::protocol::{
    AnswerRouteSelection, HintShortcutError, PanelLaunch, PanelOpacityError, TextSizeError,
};

impl PanelView {
    pub(crate) fn refresh_saved_settings(
        &mut self,
        launch: &PanelLaunch,
        panel: &NativePanel,
    ) -> bool {
        let Some(saved) = launch.preparation.as_ref() else {
            return false;
        };
        if self.hint_shortcut.error == Some(HintShortcutError::ReloadRequired) {
            self.hint_shortcut = HintShortcutPanel::new(launch.hint_shortcut);
        }
        if self.panel_opacity.error == Some(PanelOpacityError::ReloadRequired) {
            self.panel_opacity.saved = launch.panel_opacity;
            self.panel_opacity.error = None;
        }
        if self.text_size.error == Some(TextSizeError::ReloadRequired) {
            self.text_size.saved = launch.text_size_percent;
            self.text_size.error = None;
        }
        self.answer_language
            .recover(launch.answer_language.as_deref());
        let idle =
            !self.session_running && self.can_open_setup_editor() && !self.awaiting_save_receipt();
        let mut reload_model = self.preparation.as_mut().is_some_and(|prep| {
            prep.recover_speech(&launch.local_speech, saved.speech_language.as_deref(), idle)
        });
        if self.session_running || self.awaiting_save_receipt() {
            return reload_model;
        }
        if self.meeting_context.requires_reload() {
            self.meeting_context
                .recover(launch.meeting_context.clone(), panel);
        }
        if self.cloud_speech.needs_reload()
            || (idle && self.cloud_speech.saved != launch.cloud_speech)
        {
            self.cloud_speech.close(panel);
            self.cloud_speech = self.cloud_speech.reload(launch.cloud_speech.clone());
            reload_model = true;
        }
        let received = AnswerRouteSelection {
            local_answer: launch.local_answer.clone(),
            api_answer: launch.api_answer.clone(),
            custom_answer: launch.custom_answer.clone(),
            chatgpt_answer: launch.chatgpt_answer.clone(),
            grok_build_answer: launch.grok_build_answer.clone(),
        };
        let stale = self.grok_build_settings.needs_reload()
            || self.custom_answers.needs_reload()
            || self
                .local_answers
                .as_ref()
                .is_some_and(LocalAnswers::requires_reload)
            || self
                .api_answers
                .as_ref()
                .is_some_and(ApiAnswers::requires_reload);
        if stale || (self.can_open_setup_editor() && self.answer_route_selection() != received) {
            let local = self
                .local_answers
                .get_or_insert_with(|| LocalAnswers::new(None));
            if local.open {
                local.close(panel);
            }
            let api = self
                .api_answers
                .get_or_insert_with(|| ApiAnswers::new(None));
            if api.open {
                api.close(panel);
            }
            if self.custom_answers.open {
                self.custom_answers.close(panel);
            }
            // A settings read is not a new authorization. Keep a rejected
            // selection blocked and retire stale worker IDs across Hide.
            *local = local.reload(received.local_answer);
            *api = api.reload(received.api_answer);
            self.custom_answers = self.custom_answers.reload(received.custom_answer);
            self.chatgpt_settings = self.chatgpt_settings.reload(received.chatgpt_answer);
            self.grok_build_settings = self.grok_build_settings.reload(received.grok_build_answer);
        }
        reload_model
    }
}
