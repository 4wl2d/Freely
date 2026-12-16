use freely_storage::{
    ChatGptAccountRegistration, ChatGptPendingRegistration, ChatGptPlanAnswerSettings,
    ChatGptPlanMetadata, DesktopSettings, DesktopSettingsStore,
};
use uuid::Uuid;

use super::{ChatGptPlanCommit, DesktopChatGptPlanError};

pub(super) struct PlanSettings {
    store: DesktopSettingsStore,
}

impl PlanSettings {
    pub(super) fn new(store: DesktopSettingsStore) -> Self {
        Self { store }
    }

    pub(super) fn installation(&self) -> Result<ChatGptPlanMetadata, DesktopChatGptPlanError> {
        let mut writer = self.store.open_writer()?;
        let mut settings = self.snapshot()?;
        let plan = match settings.chatgpt.take() {
            Some(plan) => plan,
            None => ChatGptPlanMetadata::new(Uuid::new_v4())?,
        };
        settings.chatgpt = Some(plan.clone());
        // An earlier rename can be visible after an unconfirmed sync. Confirm
        // durability before letting the caller begin OAuth with this host ID.
        writer.save(&settings)?;
        Ok(plan)
    }

    pub(super) fn snapshot(&self) -> Result<DesktopSettings, DesktopChatGptPlanError> {
        Ok(self.store.read_existing()?)
    }

    pub(super) fn persist_issued(
        &self,
        host_id: Uuid,
        pending: ChatGptPendingRegistration,
    ) -> Result<(), DesktopChatGptPlanError> {
        let mut writer = self.store.open_writer()?;
        let mut settings = self.snapshot()?;
        let plan = editable_plan(&mut settings, host_id)?;
        if plan
            .pending_registration()
            .is_some_and(|saved| saved != &pending)
        {
            return Err(DesktopChatGptPlanError::PendingExists);
        }
        plan.set_pending_registration(pending)?;
        writer.save(&settings)?;
        Ok(())
    }

    pub(super) fn confirm_pending(
        &self,
        host_id: Uuid,
        pending: &ChatGptPendingRegistration,
    ) -> Result<(), DesktopChatGptPlanError> {
        let mut writer = self.store.open_writer()?;
        let settings = self.snapshot()?;
        require_pending(plan_for_host(&settings, host_id)?, pending)?;
        writer.save(&settings)?;
        Ok(())
    }

    pub(super) fn attach(
        &self,
        host_id: Uuid,
        pending: &ChatGptPendingRegistration,
        verified_subject: String,
    ) -> Result<ChatGptAccountRegistration, DesktopChatGptPlanError> {
        let mut writer = self.store.open_writer()?;
        let mut settings = self.snapshot()?;
        let plan = editable_plan(&mut settings, host_id)?;
        require_pending(plan, pending)?;
        let account = plan.finish_pending_registration(pending, verified_subject)?;
        writer.save(&settings)?;
        Ok(account)
    }

    pub(super) fn check_account(
        &self,
        host_id: Uuid,
        registration: &ChatGptAccountRegistration,
    ) -> Result<(), DesktopChatGptPlanError> {
        require_account(&self.snapshot()?, host_id, registration)
    }

    pub(super) fn check_selection(
        &self,
        expected: &DesktopSettings,
        host_id: Uuid,
        registration: &ChatGptAccountRegistration,
    ) -> Result<(), DesktopChatGptPlanError> {
        require_selection(&self.snapshot()?, expected, host_id, registration)
    }

    pub(super) fn select_verified(
        &self,
        expected: &DesktopSettings,
        host_id: Uuid,
        registration: &ChatGptAccountRegistration,
        model_slug: String,
    ) -> Result<ChatGptPlanCommit, DesktopChatGptPlanError> {
        let mut writer = self.store.open_writer()?;
        let mut settings = self.snapshot()?;
        require_selection(&settings, expected, host_id, registration)?;
        settings.select_chatgpt_answer(Some(ChatGptPlanAnswerSettings {
            account_id: registration.account_id,
            model_slug,
        }))?;
        writer.save(&settings)?;
        if !settings.same_answer_routes(&self.snapshot()?) {
            return Err(DesktopChatGptPlanError::SelectionChanged);
        }
        // The locked comparison above bound both old scopes to the reviewed route.
        Ok(ChatGptPlanCommit {
            retired_api: expected.api_answer.clone(),
            retired_custom: expected
                .custom_answer
                .as_ref()
                .filter(|answer| answer.endpoint.auth.credential_id().is_some())
                .cloned(),
        })
    }

    pub(super) fn clear_account_selection(
        &self,
        host_id: Uuid,
        registration: &ChatGptAccountRegistration,
    ) -> Result<(), DesktopChatGptPlanError> {
        let mut writer = self.store.open_writer()?;
        let mut settings = self.snapshot()?;
        require_account(&settings, host_id, registration)?;
        if settings
            .chatgpt_answer
            .as_ref()
            .is_some_and(|selected| selected.account_id == registration.account_id)
        {
            settings.select_chatgpt_answer(None)?;
            writer.save(&settings)?;
        }
        Ok(())
    }

    pub(super) fn cancel_pending(
        &self,
        host_id: Uuid,
        expected: &ChatGptPendingRegistration,
    ) -> Result<(), DesktopChatGptPlanError> {
        let mut writer = self.store.open_writer()?;
        let mut settings = self.snapshot()?;
        let plan = editable_plan(&mut settings, host_id)?;
        require_pending(plan, expected)?;
        plan.cancel_pending_registration(expected)?;
        writer.save(&settings)?;
        Ok(())
    }
}

fn plan_for_host(
    settings: &DesktopSettings,
    host_id: Uuid,
) -> Result<&ChatGptPlanMetadata, DesktopChatGptPlanError> {
    settings
        .chatgpt
        .as_ref()
        .filter(|plan| plan.host_id() == host_id)
        .ok_or(DesktopChatGptPlanError::SelectionChanged)
}

fn editable_plan(
    settings: &mut DesktopSettings,
    host_id: Uuid,
) -> Result<&mut ChatGptPlanMetadata, DesktopChatGptPlanError> {
    settings
        .chatgpt
        .as_mut()
        .filter(|plan| plan.host_id() == host_id)
        .ok_or(DesktopChatGptPlanError::SelectionChanged)
}

fn require_pending(
    plan: &ChatGptPlanMetadata,
    expected: &ChatGptPendingRegistration,
) -> Result<(), DesktopChatGptPlanError> {
    if plan.pending_registration() == Some(expected) {
        Ok(())
    } else {
        Err(DesktopChatGptPlanError::PendingMissing)
    }
}

fn require_account(
    settings: &DesktopSettings,
    host_id: Uuid,
    registration: &ChatGptAccountRegistration,
) -> Result<(), DesktopChatGptPlanError> {
    let saved = plan_for_host(settings, host_id)?
        .account(registration.account_id)
        .ok_or(DesktopChatGptPlanError::SignInRequired)?;
    if saved != registration {
        return Err(DesktopChatGptPlanError::SelectionChanged);
    }
    Ok(())
}

fn require_selection(
    current: &DesktopSettings,
    expected: &DesktopSettings,
    host_id: Uuid,
    registration: &ChatGptAccountRegistration,
) -> Result<(), DesktopChatGptPlanError> {
    if !current.same_answer_routes(expected) {
        return Err(DesktopChatGptPlanError::SelectionChanged);
    }
    require_account(current, host_id, registration)
}
