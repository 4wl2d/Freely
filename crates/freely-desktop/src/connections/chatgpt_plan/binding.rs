//! Acquire the selected provider for one meeting. Check the saved selection
//! again after account renewal and model discovery, before handing over the lease.

use super::{binding, DesktopChatGptPlan, DesktopChatGptPlanError, DesktopChatGptSession};
use crate::pending_settings::PendingSettingsWork;
use freely_llm::{ChatGptPlanError, ChatGptPlanProvider, SharedRequestBudget};
use freely_storage::{ChatGptPlanAnswerSettings, DesktopSettings};
use std::future::{poll_fn, Future};
use std::sync::Arc;
use std::task::Poll;

impl DesktopChatGptPlan {
    /// Resolves the selected exact account and model and transfers the vault
    /// lease to the session. The session renews only this account and model.
    pub async fn bind_selected_session(
        mut self,
        expected: &ChatGptPlanAnswerSettings,
        budget: Arc<SharedRequestBudget>,
    ) -> Result<DesktopChatGptSession, DesktopChatGptPlanError> {
        let provider = self
            .resume_selected_provider(Some(expected), budget)
            .await?;
        Ok(DesktopChatGptSession::new(self, provider))
    }

    /// Let startup end independently of an in-flight credential rotation.
    /// Vault lookup and model catalog still belong to the startup waiter.
    pub async fn bind_selected_session_with_pending_settings(
        mut self,
        expected: &ChatGptPlanAnswerSettings,
        budget: Arc<SharedRequestBudget>,
        pending_settings: &PendingSettingsWork,
    ) -> Result<DesktopChatGptSession, DesktopChatGptPlanError> {
        let before = self.open_selected_provider_scope(Some(expected))?;
        let mut renewal = Box::pin(async move {
            self.renew_if_due().await?;
            Ok::<_, DesktopChatGptPlanError>(self)
        });
        // The first poll opens no detached Keychain read after a cancelled
        // Start. Only a renewal already waiting on auth may outlive startup.
        let first = poll_fn(|cx| Poll::Ready(renewal.as_mut().poll(cx))).await;
        let mut owner = match first {
            Poll::Ready(result) => result?,
            Poll::Pending => pending_settings
                .spawn(renewal)
                .await
                .map_err(|_| ChatGptPlanError::SessionUnavailable)??,
        };
        let provider = owner.finish_selected_provider(&before, budget).await?;
        Ok(DesktopChatGptSession::new(owner, provider)
            .with_pending_settings(pending_settings.clone()))
    }

    pub(super) async fn resume_selected_provider(
        &mut self,
        expected: Option<&ChatGptPlanAnswerSettings>,
        budget: Arc<SharedRequestBudget>,
    ) -> Result<ChatGptPlanProvider, DesktopChatGptPlanError> {
        let before = self.open_selected_provider_scope(expected)?;
        self.renew_if_due().await?;
        self.finish_selected_provider(&before, budget).await
    }

    fn open_selected_provider_scope(
        &mut self,
        expected: Option<&ChatGptPlanAnswerSettings>,
    ) -> Result<DesktopSettings, DesktopChatGptPlanError> {
        let before = self.settings.snapshot()?;
        if expected.is_some() && before.chatgpt_answer.as_ref() != expected {
            return Err(DesktopChatGptPlanError::SelectionChanged);
        }
        let selected = before
            .chatgpt_answer
            .as_ref()
            .ok_or(DesktopChatGptPlanError::SelectionMissing)?;
        let (host_id, registration) = binding(&before, selected.account_id)?;
        self.open_registered(host_id, &registration)?;
        Ok(before)
    }

    async fn finish_selected_provider(
        &mut self,
        before: &DesktopSettings,
        budget: Arc<SharedRequestBudget>,
    ) -> Result<ChatGptPlanProvider, DesktopChatGptPlanError> {
        self.read_catalog().await?;
        let selected = before
            .chatgpt_answer
            .as_ref()
            .ok_or(DesktopChatGptPlanError::SelectionMissing)?;
        let opened = self
            .open
            .as_ref()
            .ok_or(DesktopChatGptPlanError::SignInRequired)?;
        self.settings
            .check_selection(before, opened.host_id, &opened.registration)?;
        Ok(self
            .client
            .answer_provider(self.signed_in()?, &selected.model_slug, budget)?)
    }
}
