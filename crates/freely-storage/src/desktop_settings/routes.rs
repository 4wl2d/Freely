//! The v1 disk format has a separate optional field per answer provider.
//! Validate before replacement so failed setup leaves the current route usable.

use super::{ApiAnswerSettings, DesktopSettings, GrokBuildAnswerSettings};
use crate::{
    ChatGptPlanAnswerSettings, CustomAnswerSettings, LocalAnswerSettings, PreferencesError,
};
use sha2::{Digest, Sha256};

impl DesktopSettings {
    fn answer_route_count(&self) -> usize {
        [
            self.local_answer.is_some(),
            self.api_answer.is_some(),
            self.custom_answer.is_some(),
            self.chatgpt_answer.is_some(),
            self.grok_build_answer.is_some(),
        ]
        .into_iter()
        .filter(|selected| *selected)
        .count()
    }

    pub fn has_answer_provider(&self) -> bool {
        self.answer_route_count() != 0
    }

    /// Clear the selection and approval. Registrations and credentials are
    /// owned separately and can only be retired after a successful save.
    pub fn clear_answer_routes(&mut self) {
        self.remove_answer_selection();
        self.disable_automatic_answers();
    }

    fn remove_answer_selection(&mut self) {
        self.local_answer = None;
        self.api_answer = None;
        self.custom_answer = None;
        self.chatgpt_answer = None;
        self.grok_build_answer = None;
    }

    /// Selecting a route replaces every other provider. Clearing a single
    /// provider must preserve a different selection and its approval.
    fn select_route<T>(&mut self, choice: Option<T>, slot: fn(&mut Self) -> &mut Option<T>) {
        if choice.is_some() {
            self.remove_answer_selection();
        }
        *slot(self) = choice;
        self.reset_unapproved_automation();
    }

    pub fn select_local_answer(
        &mut self,
        choice: Option<LocalAnswerSettings>,
    ) -> Result<(), PreferencesError> {
        if choice.as_ref().is_some_and(|answer| !answer.valid()) {
            return Err(PreferencesError::InvalidConfiguration);
        }
        self.select_route(choice, |settings| &mut settings.local_answer);
        Ok(())
    }

    pub fn select_api_answer(
        &mut self,
        choice: Option<ApiAnswerSettings>,
    ) -> Result<(), PreferencesError> {
        if choice.as_ref().is_some_and(|answer| !answer.valid()) {
            return Err(PreferencesError::InvalidConfiguration);
        }
        self.select_route(choice, |settings| &mut settings.api_answer);
        Ok(())
    }

    pub fn select_custom_answer(
        &mut self,
        choice: Option<CustomAnswerSettings>,
    ) -> Result<(), PreferencesError> {
        if choice.as_ref().is_some_and(|answer| !answer.valid()) {
            return Err(PreferencesError::InvalidConfiguration);
        }
        self.select_route(choice, |settings| &mut settings.custom_answer);
        Ok(())
    }

    pub fn select_grok_build_answer(
        &mut self,
        choice: Option<GrokBuildAnswerSettings>,
    ) -> Result<(), PreferencesError> {
        if choice
            .as_ref()
            .is_some_and(|answer| !GrokBuildAnswerSettings::supports_model(&answer.model))
        {
            return Err(PreferencesError::InvalidConfiguration);
        }
        self.select_route(choice, |settings| &mut settings.grok_build_answer);
        Ok(())
    }

    pub fn select_chatgpt_answer(
        &mut self,
        choice: Option<ChatGptPlanAnswerSettings>,
    ) -> Result<(), PreferencesError> {
        if let Some(answer) = &choice {
            self.validate_chatgpt_choice(answer)?;
        }
        self.select_route(choice, |settings| &mut settings.chatgpt_answer);
        Ok(())
    }

    pub fn same_answer_routes(&self, other: &Self) -> bool {
        self.local_answer == other.local_answer
            && self.api_answer == other.api_answer
            && self.custom_answer == other.custom_answer
            && self.chatgpt_answer == other.chatgpt_answer
            && self.grok_build_answer == other.grok_build_answer
    }

    fn validate_chatgpt_choice(
        &self,
        answer: &ChatGptPlanAnswerSettings,
    ) -> Result<(), PreferencesError> {
        let registrations = self
            .chatgpt
            .as_ref()
            .ok_or(PreferencesError::InvalidConfiguration)?;
        registrations.validate()?;
        if !answer.valid_for(registrations) {
            return Err(PreferencesError::InvalidConfiguration);
        }
        Ok(())
    }

    pub(super) fn validate_answer_routes(&self) -> Result<(), PreferencesError> {
        if self.answer_route_count() > 1
            || self
                .local_answer
                .as_ref()
                .is_some_and(|answer| !answer.valid())
            || self
                .api_answer
                .as_ref()
                .is_some_and(|answer| !answer.valid())
            || self
                .custom_answer
                .as_ref()
                .is_some_and(|answer| !answer.valid())
            || self
                .grok_build_answer
                .as_ref()
                .is_some_and(|answer| !GrokBuildAnswerSettings::supports_model(&answer.model))
        {
            return Err(PreferencesError::InvalidConfiguration);
        }
        if let Some(answer) = self.chatgpt_answer.as_ref() {
            self.validate_chatgpt_choice(answer)?;
        } else if let Some(registrations) = self.chatgpt.as_ref() {
            registrations.validate()?;
        }
        Ok(())
    }

    /// Identity covers the selected provider, model, credential and recipient.
    /// Image probes, token refreshes and unrelated registrations leave it stable.
    pub fn answer_recipient_id(&self) -> Option<[u8; 32]> {
        let registration = if let Some(plan) = &self.chatgpt_answer {
            let metadata = self.chatgpt.as_ref()?;
            Some((metadata.host_id(), metadata.account(plan.account_id)?))
        } else {
            None
        };
        let api = self
            .api_answer
            .as_ref()
            .map(|api| (api.provider, api.credential_id, &api.model));
        if self.answer_route_count() != 1 {
            return None;
        }
        // Keep the tuple order stable. Desktop v1 hashes these exact bytes.
        let identity = serde_json::to_vec(&(
            &self.local_answer,
            api,
            &self.custom_answer,
            &self.chatgpt_answer,
            registration,
            &self.grok_build_answer,
        ))
        .ok()?;
        Some(Sha256::digest(identity).into())
    }

    pub fn can_automate_answers(&self) -> bool {
        // Grok Build exposes a model list but no stable login identity for
        // persistent approval. Windows custom servers are manual-only.
        self.answer_route_count() == 1
            && self.grok_build_answer.is_none()
            && !(cfg!(target_os = "windows") && self.custom_answer.is_some())
    }

    pub fn approve_automatic_answers(&mut self, microphone: bool) -> Result<(), PreferencesError> {
        self.record_automatic_scope(microphone, false)
    }

    pub fn set_speculative_answers(&mut self, enabled: bool) -> Result<(), PreferencesError> {
        if !self.preferences.ai.automatic_answers || self.needs_automatic_reset() {
            return Err(PreferencesError::InvalidConfiguration);
        }
        self.record_automatic_scope(self.preferences.ai.local_speech_triggers_answers, enabled)
    }

    fn record_automatic_scope(
        &mut self,
        microphone: bool,
        speculative: bool,
    ) -> Result<(), PreferencesError> {
        let Some(proof) = self.automatic_scope(microphone, speculative) else {
            return Err(PreferencesError::InvalidConfiguration);
        };
        self.automatic_answer_approval = Some(proof);
        self.preferences.ai.automatic_answers = true;
        self.preferences.ai.local_speech_triggers_answers = microphone;
        self.preferences.ai.experimental_speculation = speculative;
        Ok(())
    }

    pub fn disable_automatic_answers(&mut self) {
        self.automatic_answer_approval = None;
        self.preferences.ai.automatic_answers = false;
        self.preferences.ai.local_speech_triggers_answers = false;
        self.preferences.ai.experimental_speculation = false;
    }

    fn automatic_scope(&self, microphone: bool, speculative: bool) -> Option<[u8; 32]> {
        if !self.can_automate_answers() {
            return None;
        }
        Some(
            Sha256::new()
                .chain_update(b"desktop-auto-answers-v1")
                .chain_update(self.answer_recipient_id()?)
                .chain_update([u8::from(microphone), u8::from(speculative)])
                .finalize()
                .into(),
        )
    }

    pub(super) fn needs_automatic_reset(&self) -> bool {
        let ai = &self.preferences.ai;
        if !ai.automatic_answers {
            return self.automatic_answer_approval.is_some()
                || ai.local_speech_triggers_answers
                || ai.experimental_speculation;
        }
        self.automatic_answer_approval.is_none()
            || self.automatic_answer_approval
                != self.automatic_scope(
                    ai.local_speech_triggers_answers,
                    ai.experimental_speculation,
                )
    }

    pub(super) fn reset_unapproved_automation(&mut self) {
        if self.needs_automatic_reset() {
            self.disable_automatic_answers();
        }
    }
}
