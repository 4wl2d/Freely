pub mod relay;
mod session;
mod settings;
#[cfg(test)]
mod tests;

pub use session::DesktopChatGptSession;

use crate::pending_settings::PendingSettingsWork;
use freely_llm::{
    ChatGptAuthError, ChatGptIssuedClient, ChatGptLoginAttempt, ChatGptModel, ChatGptPlanError,
    ChatGptPlanProvider, ChatGptPlanSignOut, ChatGptPlanStateError, ChatGptPlanVault,
    ChatGptPlanVaultError, ChatGptRegistration, ChatGptSignedInAccount, ChatGptStoredPlan,
    ChatGptSubscriptionClient, LlmError, LlmEvent, LlmProviding, LlmRequest, SharedRequestBudget,
};
use freely_storage::{
    ChatGptAccountRegistration, ChatGptPendingRegistration, ChatGptPlanAnswerSettings,
    ChatGptPlanMetadata, CustomAnswerSettings, DesktopSettings, DesktopSettingsStore,
    PreferencesError,
};
use settings::PlanSettings;
use std::future::{poll_fn, Future};
use std::sync::Arc;
use std::task::Poll;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use thiserror::Error;
use uuid::Uuid;

const REFRESH_MARGIN_SECONDS: u64 = 60;

/// Opens the protected account record and owns its exclusive native lease.
pub type ChatGptPlanVaultFactory =
    Arc<dyn Fn(Uuid) -> Result<Box<dyn ChatGptPlanVault>, ChatGptPlanVaultError> + Send + Sync>;

#[derive(Debug, Error)]
pub enum DesktopChatGptPlanError {
    #[error(transparent)]
    Settings(#[from] PreferencesError),
    #[error(transparent)]
    Authentication(#[from] ChatGptAuthError),
    #[error(transparent)]
    Vault(#[from] ChatGptPlanVaultError),
    #[error(transparent)]
    Stored(#[from] ChatGptPlanStateError),
    #[error(transparent)]
    Provider(#[from] ChatGptPlanError),
    #[error(transparent)]
    Response(#[from] LlmError),
    #[error("The selected account or answer route changed. Reload the settings and try again.")]
    SelectionChanged,
    #[error("Sign in to the selected ChatGPT account.")]
    SignInRequired,
    #[error("Resume or cancel the existing ChatGPT registration first.")]
    PendingExists,
    #[error("The pending ChatGPT registration is unavailable.")]
    PendingMissing,
    #[error("Choose a ChatGPT account and model before starting the plan route.")]
    SelectionMissing,
    #[error("The selected ChatGPT model did not complete a sample with visible text.")]
    VerificationFailed,
    #[error("Unable to determine ChatGPT credential expiry from the system clock.")]
    ClockUnavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DesktopChatGptSignInChoice {
    NewAccount,
    ResumePending,
    ExistingAccount(Uuid),
}

/// Browser handoff. Keep the URL in memory and pass it to the system browser
/// only for the explicit sign-in action. Dropping this closes the listener.
pub struct DesktopChatGptSignInAttempt {
    generation: Uuid,
    host_id: Uuid,
    target: SignInTarget,
    attempt: ChatGptLoginAttempt,
}

impl DesktopChatGptSignInAttempt {
    pub fn authorization_url(&self) -> &reqwest::Url {
        self.attempt.authorization_url()
    }
}

enum SignInTarget {
    New(Uuid),
    Pending(ChatGptPendingRegistration),
    Registered(ChatGptAccountRegistration),
}

struct OpenAccount {
    host_id: Uuid,
    registration: ChatGptAccountRegistration,
    plan: ChatGptStoredPlan,
}

/// One process-local owner of the selected ChatGPT plan account. It publishes
/// only non-secret settings metadata and never selects a different billing route.
pub struct DesktopChatGptPlan {
    settings: PlanSettings,
    client: ChatGptSubscriptionClient,
    vault_factory: ChatGptPlanVaultFactory,
    open: Option<OpenAccount>,
    sign_in_generation: Option<Uuid>,
}

/// The verified account information for the local settings surface.
pub struct DesktopChatGptAccount {
    pub account_id: Uuid,
    pub display_name: Option<String>,
    pub email: Option<String>,
    pub plan_permission_granted: bool,
    pub plan_use_approved: bool,
}

impl DesktopChatGptPlan {
    pub fn new(
        store: DesktopSettingsStore,
        vault_factory: ChatGptPlanVaultFactory,
    ) -> Result<Self, DesktopChatGptPlanError> {
        Ok(Self {
            settings: PlanSettings::new(store),
            client: ChatGptSubscriptionClient::new()?,
            vault_factory,
            open: None,
            sign_in_generation: None,
        })
    }

    pub fn registrations(&self) -> Result<Option<ChatGptPlanMetadata>, DesktopChatGptPlanError> {
        Ok(self.settings.snapshot()?.chatgpt)
    }

    /// Persist the installation ID before returning a browser authorization URL.
    /// The caller opens the browser. This service never launches it.
    pub async fn begin(
        &mut self,
        choice: DesktopChatGptSignInChoice,
    ) -> Result<DesktopChatGptSignInAttempt, DesktopChatGptPlanError> {
        let metadata = match choice {
            DesktopChatGptSignInChoice::NewAccount => self.settings.installation()?,
            DesktopChatGptSignInChoice::ResumePending => self
                .registrations()?
                .ok_or(DesktopChatGptPlanError::PendingMissing)?,
            DesktopChatGptSignInChoice::ExistingAccount(_) => self
                .registrations()?
                .ok_or(DesktopChatGptPlanError::SignInRequired)?,
        };
        let host_id = metadata.host_id();
        let (target, attempt) = match choice {
            DesktopChatGptSignInChoice::NewAccount => {
                if metadata.pending_registration().is_some() {
                    return Err(DesktopChatGptPlanError::PendingExists);
                }
                (
                    SignInTarget::New(Uuid::new_v4()),
                    self.client.begin(host_id, None).await?,
                )
            }
            DesktopChatGptSignInChoice::ResumePending => {
                let pending = metadata
                    .pending_registration()
                    .cloned()
                    .ok_or(DesktopChatGptPlanError::PendingMissing)?;
                let issued =
                    ChatGptIssuedClient::restore(host_id, pending.issued_client_id.clone())?;
                let attempt = self.client.begin_issued_client(&issued).await?;
                (SignInTarget::Pending(pending), attempt)
            }
            DesktopChatGptSignInChoice::ExistingAccount(account_id) => {
                let registration = metadata
                    .account(account_id)
                    .cloned()
                    .ok_or(DesktopChatGptPlanError::SignInRequired)?;
                let locator = restore_registration(host_id, &registration)?;
                let attempt = self.client.begin(host_id, Some(&locator)).await?;
                (SignInTarget::Registered(registration), attempt)
            }
        };
        let generation = Uuid::new_v4();
        self.sign_in_generation = Some(generation);
        Ok(DesktopChatGptSignInAttempt {
            generation,
            host_id,
            target,
            attempt,
        })
    }

    /// Accept the verified browser event and save its issued client ID before
    /// code exchange. Mount the protected grant only after identity is attached.
    pub async fn complete(
        &mut self,
        attempt: DesktopChatGptSignInAttempt,
    ) -> Result<ChatGptAccountRegistration, DesktopChatGptPlanError> {
        if self.sign_in_generation != Some(attempt.generation) {
            return Err(DesktopChatGptPlanError::SelectionChanged);
        }
        self.sign_in_generation = None;
        let host_id = attempt.host_id;
        let exchange = attempt.attempt.receive().await?;
        let target = match attempt.target {
            SignInTarget::New(account_id) => {
                let issued = exchange
                    .issued_client()
                    .ok_or(ChatGptAuthError::InvalidCallback)?;
                if issued.host_id() != host_id {
                    return Err(DesktopChatGptPlanError::SelectionChanged);
                }
                let pending = ChatGptPendingRegistration {
                    account_id,
                    issued_client_id: issued.client_id().to_owned(),
                };
                self.settings.persist_issued(host_id, pending.clone())?;
                ExchangeTarget::Pending(pending)
            }
            SignInTarget::Pending(pending) => {
                if !exchange.issued_client().is_some_and(|issued| {
                    issued.host_id() == host_id && issued.client_id() == pending.issued_client_id
                }) {
                    return Err(DesktopChatGptPlanError::SelectionChanged);
                }
                self.settings.confirm_pending(host_id, &pending)?;
                ExchangeTarget::Pending(pending)
            }
            SignInTarget::Registered(registration) => {
                self.settings.check_account(host_id, &registration)?;
                ExchangeTarget::Registered(registration)
            }
        };
        let verified = self.client.exchange(exchange).await?;
        if verified.registration().host_id() != host_id
            || verified.registration().client_id() != target.client_id()
        {
            return Err(DesktopChatGptPlanError::SelectionChanged);
        }
        let registration = match target {
            ExchangeTarget::Pending(pending) => self.settings.attach(
                host_id,
                &pending,
                verified.registration().subject().to_owned(),
            )?,
            ExchangeTarget::Registered(registration) => {
                if verified.registration().subject() != registration.subject {
                    return Err(DesktopChatGptPlanError::SelectionChanged);
                }
                registration
            }
        };
        self.open_registered(host_id, &registration)?;
        self.open_plan_mut()?.plan.install(verified)?;
        if let Err(error) = self.settings.check_account(host_id, &registration) {
            drop(self.open.take());
            return Err(error);
        }
        Ok(registration)
    }

    pub fn cancel_pending(
        &mut self,
        host_id: Uuid,
        expected: &ChatGptPendingRegistration,
    ) -> Result<(), DesktopChatGptPlanError> {
        self.settings.cancel_pending(host_id, expected)?;
        self.sign_in_generation = None;
        Ok(())
    }

    pub fn resume(&mut self, account_id: Uuid) -> Result<(), DesktopChatGptPlanError> {
        self.open_account(account_id)?;
        self.signed_in().map(|_| ())
    }

    pub fn account_profile(
        &mut self,
        account_id: Uuid,
    ) -> Result<DesktopChatGptAccount, DesktopChatGptPlanError> {
        self.resume(account_id)?;
        let account = self.signed_in()?;
        Ok(DesktopChatGptAccount {
            account_id,
            display_name: account.display_name().map(str::to_owned),
            email: account.email().map(str::to_owned),
            plan_permission_granted: account.plan_permission_granted(),
            plan_use_approved: account.plan_use_approved(),
        })
    }

    /// Call for the user's separate authorization to use this account's plan.
    pub fn approve_plan_use(&mut self, account_id: Uuid) -> Result<(), DesktopChatGptPlanError> {
        self.resume(account_id)?;
        self.open_plan_mut()?.plan.approve_plan_use()?;
        Ok(())
    }

    pub fn withdraw_plan_use(&mut self, account_id: Uuid) -> Result<(), DesktopChatGptPlanError> {
        self.open_for_revocation(account_id)?;
        self.open_plan_mut()?.plan.withdraw_plan_approval()?;
        Ok(())
    }

    pub async fn catalog(
        &mut self,
        account_id: Uuid,
    ) -> Result<Vec<ChatGptModel>, DesktopChatGptPlanError> {
        self.resume(account_id)?;
        self.current_catalog().await
    }

    /// Run only a synthetic verification request with the approved plan.
    /// Commit the chosen model only if the account and prior route still match.
    pub async fn verify_and_select_model(
        &mut self,
        account_id: Uuid,
        model_slug: &str,
    ) -> Result<(), DesktopChatGptPlanError> {
        self.verify_and_select_model_with_retirement(account_id, model_slug)
            .await?;
        Ok(())
    }

    pub async fn verify_and_select_model_with_retirement(
        &mut self,
        account_id: Uuid,
        model_slug: &str,
    ) -> Result<Option<CustomAnswerSettings>, DesktopChatGptPlanError> {
        let before = self.settings.snapshot()?;
        let (host_id, registration) = binding(&before, account_id)?;
        self.open_registered(host_id, &registration)?;
        self.current_catalog().await?;
        self.settings
            .check_selection(&before, host_id, &registration)?;

        let provider =
            self.client
                .answer_provider(self.signed_in()?, model_slug, Arc::default())?;
        verify_synthetic(&provider).await?;
        self.settings
            .select_verified(&before, host_id, &registration, model_slug.to_owned())
    }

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

    async fn resume_selected_provider(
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

    /// The vault fences the account locally before the remote revocation starts.
    /// Keep the lease until removing the exact same account's selected route.
    pub async fn disconnect(
        &mut self,
        account_id: Uuid,
    ) -> Result<ChatGptPlanSignOut, DesktopChatGptPlanError> {
        self.sign_in_generation = None;
        self.open_for_revocation(account_id)?;
        let opened = self
            .open
            .as_mut()
            .ok_or(DesktopChatGptPlanError::SignInRequired)?;
        let result = opened.plan.sign_out(&self.client).await?;
        self.settings
            .clear_signed_out(opened.host_id, &opened.registration)?;
        drop(self.open.take());
        Ok(result)
    }

    fn open_account(&mut self, account_id: Uuid) -> Result<(), DesktopChatGptPlanError> {
        let settings = self.settings.snapshot()?;
        let (host_id, registration) = binding(&settings, account_id)?;
        self.open_registered(host_id, &registration)
    }

    fn open_for_revocation(&mut self, account_id: Uuid) -> Result<(), DesktopChatGptPlanError> {
        // A settings read error must not delay revocation of a mounted account.
        if self
            .open
            .as_ref()
            .is_some_and(|opened| opened.registration.account_id == account_id)
        {
            return Ok(());
        }
        self.open_account(account_id)
    }

    fn open_registered(
        &mut self,
        host_id: Uuid,
        registration: &ChatGptAccountRegistration,
    ) -> Result<(), DesktopChatGptPlanError> {
        self.settings.check_account(host_id, registration)?;
        if self
            .open
            .as_ref()
            .is_some_and(|opened| opened.host_id == host_id && &opened.registration == registration)
        {
            return Ok(());
        }
        let identity = restore_registration(host_id, registration)?;
        let vault = (self.vault_factory)(registration.account_id)?;
        let plan = ChatGptStoredPlan::open(identity, vault)?;
        self.settings.check_account(host_id, registration)?;
        self.open = Some(OpenAccount {
            host_id,
            registration: registration.clone(),
            plan,
        });
        Ok(())
    }

    fn open_plan_mut(&mut self) -> Result<&mut OpenAccount, DesktopChatGptPlanError> {
        self.open
            .as_mut()
            .ok_or(DesktopChatGptPlanError::SignInRequired)
    }

    fn signed_in(&self) -> Result<&ChatGptSignedInAccount, DesktopChatGptPlanError> {
        self.open
            .as_ref()
            .and_then(|opened| opened.plan.account())
            .ok_or(DesktopChatGptPlanError::SignInRequired)
    }

    async fn current_catalog(&mut self) -> Result<Vec<ChatGptModel>, DesktopChatGptPlanError> {
        self.renew_if_due().await?;
        self.read_catalog().await
    }

    async fn renew_if_due(&mut self) -> Result<(), DesktopChatGptPlanError> {
        let opened = self
            .open
            .as_mut()
            .ok_or(DesktopChatGptPlanError::SignInRequired)?;
        self.settings
            .check_account(opened.host_id, &opened.registration)?;
        if refresh_due(&opened.plan)? {
            opened.plan.refresh(&self.client).await?;
            self.settings
                .check_account(opened.host_id, &opened.registration)?;
        }
        Ok(())
    }

    async fn read_catalog(&mut self) -> Result<Vec<ChatGptModel>, DesktopChatGptPlanError> {
        let opened = self
            .open
            .as_mut()
            .ok_or(DesktopChatGptPlanError::SignInRequired)?;
        self.settings
            .check_account(opened.host_id, &opened.registration)?;
        let signed_in = opened
            .plan
            .account()
            .ok_or(DesktopChatGptPlanError::SignInRequired)?;
        let models = self.client.models(signed_in).await?;
        self.settings
            .check_account(opened.host_id, &opened.registration)?;
        Ok(models)
    }
}

fn refresh_due(plan: &ChatGptStoredPlan) -> Result<bool, DesktopChatGptPlanError> {
    let account = plan
        .account()
        .ok_or(DesktopChatGptPlanError::SignInRequired)?;
    if account.access_remaining() <= Duration::from_secs(REFRESH_MARGIN_SECONDS) {
        return Ok(true);
    }
    let expires_at = plan
        .access_expires_at_unix()
        .ok_or(DesktopChatGptPlanError::SignInRequired)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| DesktopChatGptPlanError::ClockUnavailable)?
        .as_secs();
    Ok(now >= expires_at.saturating_sub(REFRESH_MARGIN_SECONDS))
}

enum ExchangeTarget {
    Pending(ChatGptPendingRegistration),
    Registered(ChatGptAccountRegistration),
}

impl ExchangeTarget {
    fn client_id(&self) -> &str {
        match self {
            Self::Pending(registration) => &registration.issued_client_id,
            Self::Registered(registration) => &registration.issued_client_id,
        }
    }
}

fn binding(
    settings: &DesktopSettings,
    account_id: Uuid,
) -> Result<(Uuid, ChatGptAccountRegistration), DesktopChatGptPlanError> {
    let metadata = settings
        .chatgpt
        .as_ref()
        .ok_or(DesktopChatGptPlanError::SignInRequired)?;
    let registration = metadata
        .account(account_id)
        .cloned()
        .ok_or(DesktopChatGptPlanError::SignInRequired)?;
    Ok((metadata.host_id(), registration))
}

fn restore_registration(
    host_id: Uuid,
    registration: &ChatGptAccountRegistration,
) -> Result<ChatGptRegistration, ChatGptAuthError> {
    ChatGptRegistration::restore(
        host_id,
        registration.issued_client_id.clone(),
        registration.subject.clone(),
    )
}

async fn verify_synthetic(provider: &ChatGptPlanProvider) -> Result<(), DesktopChatGptPlanError> {
    let proof = tokio::time::timeout(Duration::from_secs(20), async {
        let mut stream = provider
            .stream(LlmRequest::new(
                "Reply with one word.",
                "Say hello.",
                32,
                "desktop-chatgpt-plan-test",
            ))
            .await?;
        let mut visible = false;
        while let Some(event) = stream.recv().await {
            match event? {
                LlmEvent::TextDelta(text) => visible |= !text.trim().is_empty(),
                LlmEvent::Completed => return Ok(visible),
                LlmEvent::Incomplete(_) => break,
                _ => {}
            }
        }
        Ok::<bool, LlmError>(false)
    })
    .await;
    provider.cancel_all().await;
    match proof {
        Ok(Ok(true)) => Ok(()),
        Ok(Err(error)) => Err(error.into()),
        _ => Err(DesktopChatGptPlanError::VerificationFailed),
    }
}
