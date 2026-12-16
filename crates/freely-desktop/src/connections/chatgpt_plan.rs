//! Own one selected ChatGPT plan account and native vault lease.
//!
//! Browser callbacks belong to `sign_in`. The settings writer owns persistent
//! metadata. `binding` transfers the verified account into a meeting session.
//! Only the bounded text relay crosses the helper process boundary.

mod binding;
pub mod relay;
mod session;
mod settings;
mod sign_in;
#[cfg(test)]
mod tests;

pub use session::DesktopChatGptSession;
pub use sign_in::{
    is_chatgpt_authorization_url, DesktopChatGptSignInAttempt, DesktopChatGptSignInChoice,
    PresentedRegistration,
};

use freely_llm::{
    ChatGptAuthError, ChatGptModel, ChatGptPlanError, ChatGptPlanProvider, ChatGptPlanSignOut,
    ChatGptPlanStateError, ChatGptPlanVault, ChatGptPlanVaultError, ChatGptRegistration,
    ChatGptSignedInAccount, ChatGptStoredPlan, ChatGptSubscriptionClient, LlmError, LlmEvent,
    LlmProviding, LlmRequest,
};
use freely_storage::{
    ApiAnswerSettings, ChatGptAccountRegistration, ChatGptPlanMetadata, CustomAnswerSettings,
    DesktopSettings, DesktopSettingsStore, PreferencesError,
};
use settings::PlanSettings;
use std::sync::Arc;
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

impl DesktopChatGptPlanError {
    /// The selected account or model needs attention before another meeting.
    /// Transport, rate and vault availability errors can instead be retried.
    pub fn requires_reconnect(&self) -> bool {
        use ChatGptAuthError as Auth;
        use ChatGptPlanError as Plan;
        use ChatGptPlanStateError as State;

        match self {
            Self::SignInRequired
            | Self::Stored(State::ReauthorizationRequired | State::SignOutPending) => true,
            Self::Authentication(auth)
            | Self::Stored(State::Authentication(auth))
            | Self::Provider(Plan::Account(auth))
            | Self::Response(LlmError::ChatGptPlan(Plan::Account(auth))) => matches!(
                auth,
                Auth::PlanPermissionMissing
                    | Auth::PlanApprovalRequired
                    | Auth::InvalidGrant
                    | Auth::ClientRejected
                    | Auth::InvalidIdentity
                    | Auth::SessionExpired
                    | Auth::CatalogRejected { status: 401 | 403 }
            ),
            Self::Provider(plan) | Self::Response(LlmError::ChatGptPlan(plan)) => {
                matches!(plan, Plan::Unauthorized { .. } | Plan::ModelUnavailable)
            }
            _ => false,
        }
    }

    /// Expose the same actionable cause whether sign-in failed directly, while
    /// reopening a saved account, or during a model's verification request.
    pub fn into_plan_cause(self) -> Self {
        let cause = match self {
            Self::Stored(ChatGptPlanStateError::Authentication(auth))
            | Self::Provider(ChatGptPlanError::Account(auth))
            | Self::Response(LlmError::ChatGptPlan(ChatGptPlanError::Account(auth))) => {
                Self::Authentication(auth)
            }
            Self::Response(LlmError::ChatGptPlan(plan)) => Self::Provider(plan),
            other => other,
        };
        // Catalog requests and synthetic responses use different transports.
        // Match their status codes without parsing or forwarding response bodies.
        match cause {
            Self::Authentication(ChatGptAuthError::CatalogRejected { status: 401 })
            | Self::Provider(ChatGptPlanError::Unauthorized { status: 401 }) => {
                Self::SignInRequired
            }
            Self::Authentication(ChatGptAuthError::CatalogRejected { status: 403 }) => {
                Self::Provider(ChatGptPlanError::Unauthorized { status: 403 })
            }
            Self::Authentication(ChatGptAuthError::CatalogRejected { status: 429 }) => {
                Self::Provider(ChatGptPlanError::RateLimited { retry_after: None })
            }
            Self::Authentication(ChatGptAuthError::CatalogRejected {
                status: status @ 500..=599,
            }) => Self::Provider(ChatGptPlanError::Unavailable { status }),
            other => other,
        }
    }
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

/// Only returned once the verified plan selection is durable and read back.
pub struct ChatGptPlanCommit {
    pub retired_api: Option<ApiAnswerSettings>,
    pub retired_custom: Option<CustomAnswerSettings>,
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

    pub fn resume(&mut self, account_id: Uuid) -> Result<(), DesktopChatGptPlanError> {
        self.open_account(account_id)?;
        self.signed_in().map(|_| ())
    }

    /// Only after the user chooses an account. Listing registrations stays local
    /// and never opens a vault. A renewal cannot grant plan approval.
    pub async fn check_account_grant(
        &mut self,
        account_id: Uuid,
    ) -> Result<(), DesktopChatGptPlanError> {
        self.resume(account_id)?;
        self.renew_if_due().await
    }

    pub fn account_profile(
        &mut self,
        account_id: Uuid,
    ) -> Result<DesktopChatGptAccount, DesktopChatGptPlanError> {
        self.resume(account_id)?;
        let account = self.signed_in()?;
        if account.access_remaining().is_zero() {
            return Err(DesktopChatGptPlanError::SignInRequired);
        }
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
        let opened = self
            .open
            .as_mut()
            .ok_or(DesktopChatGptPlanError::SignInRequired)?;
        opened.plan.withdraw_plan_approval()?;
        self.settings
            .clear_account_selection(opened.host_id, &opened.registration)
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
    pub async fn verify_and_select_model_with_retirement(
        &mut self,
        account_id: Uuid,
        model_slug: &str,
    ) -> Result<ChatGptPlanCommit, DesktopChatGptPlanError> {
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
            .clear_account_selection(opened.host_id, &opened.registration)?;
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
    let margin = if account.can_refresh() {
        REFRESH_MARGIN_SECONDS
    } else {
        0
    };
    if account.access_remaining() <= Duration::from_secs(margin) {
        return Ok(true);
    }
    let expires_at = plan
        .access_expires_at_unix()
        .ok_or(DesktopChatGptPlanError::SignInRequired)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| DesktopChatGptPlanError::ClockUnavailable)?
        .as_secs();
    Ok(now >= expires_at.saturating_sub(margin))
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
