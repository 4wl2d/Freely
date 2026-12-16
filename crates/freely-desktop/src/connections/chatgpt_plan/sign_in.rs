//! Browser authorization and durable registration. The installed plan is
//! selected separately, after the synthetic answer has been verified.

use super::{restore_registration, DesktopChatGptPlan, DesktopChatGptPlanError};
use freely_llm::{ChatGptAuthError, ChatGptIssuedClient, ChatGptLoginAttempt};
use freely_storage::{ChatGptAccountRegistration, ChatGptPendingRegistration, DesktopSettings};
use uuid::Uuid;

/// Both native clients admit the same browser destination, including after
/// the Mac host forwards the authorization request across a process boundary.
pub fn is_chatgpt_authorization_url(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some("auth.openai.com")
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/api/accounts/authorize"
        && url.fragment().is_none()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DesktopChatGptSignInChoice {
    NewAccount,
    /// Begin from the latest saved registration. For a previously rendered
    /// prompt, use [`PresentedRegistration::resume`] to reject stale actions.
    ResumePending,
    ExistingAccount(Uuid),
}

/// Installation and issued client shown by one Settings inspection. Keep this
/// in the account owner. Panels only need to know whether Resume is available.
#[derive(Clone, PartialEq, Eq)]
pub struct PresentedRegistration {
    host_id: Uuid,
    registration: ChatGptPendingRegistration,
}

impl PresentedRegistration {
    pub fn displayed(settings: &DesktopSettings) -> Option<Self> {
        let metadata = settings.chatgpt.as_ref()?;
        Some(Self {
            host_id: metadata.host_id(),
            registration: metadata.pending_registration()?.clone(),
        })
    }

    pub async fn resume(
        self,
        plan: &mut DesktopChatGptPlan,
    ) -> Result<DesktopChatGptSignInAttempt, DesktopChatGptPlanError> {
        let metadata = plan
            .registrations()?
            .ok_or(DesktopChatGptPlanError::PendingMissing)?;
        let current = metadata
            .pending_registration()
            .ok_or(DesktopChatGptPlanError::PendingMissing)?;
        if self.host_id != metadata.host_id() || self.registration != *current {
            return Err(DesktopChatGptPlanError::SelectionChanged);
        }
        // A stale click must not allocate a callback listener or invalidate a
        // newer sign-in. The exchange checks this same registration again.
        plan.authorize(self.host_id, SignInTarget::Pending(self.registration))
            .await
    }

    pub fn discard(&self, plan: &mut DesktopChatGptPlan) -> Result<(), DesktopChatGptPlanError> {
        plan.cancel_pending(self.host_id, &self.registration)
    }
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

impl DesktopChatGptPlan {
    /// Persist the installation ID before returning a browser authorization URL.
    /// The caller opens the browser. This service never launches it.
    pub async fn begin(
        &mut self,
        choice: DesktopChatGptSignInChoice,
    ) -> Result<DesktopChatGptSignInAttempt, DesktopChatGptPlanError> {
        let (host_id, target) = match choice {
            DesktopChatGptSignInChoice::NewAccount => {
                let metadata = self.settings.installation()?;
                if metadata.pending_registration().is_some() {
                    return Err(DesktopChatGptPlanError::PendingExists);
                }
                (metadata.host_id(), SignInTarget::New(Uuid::new_v4()))
            }
            DesktopChatGptSignInChoice::ResumePending => {
                let metadata = self
                    .registrations()?
                    .ok_or(DesktopChatGptPlanError::PendingMissing)?;
                let pending = metadata
                    .pending_registration()
                    .cloned()
                    .ok_or(DesktopChatGptPlanError::PendingMissing)?;
                (metadata.host_id(), SignInTarget::Pending(pending))
            }
            DesktopChatGptSignInChoice::ExistingAccount(account_id) => {
                let metadata = self
                    .registrations()?
                    .ok_or(DesktopChatGptPlanError::SignInRequired)?;
                let account = metadata
                    .account(account_id)
                    .cloned()
                    .ok_or(DesktopChatGptPlanError::SignInRequired)?;
                (metadata.host_id(), SignInTarget::Registered(account))
            }
        };
        self.authorize(host_id, target).await
    }

    async fn authorize(
        &mut self,
        host_id: Uuid,
        target: SignInTarget,
    ) -> Result<DesktopChatGptSignInAttempt, DesktopChatGptPlanError> {
        let attempt = match &target {
            SignInTarget::New(_) => self.client.begin(host_id, None).await?,
            SignInTarget::Pending(pending) => {
                let issued = ChatGptIssuedClient::restore(host_id, &pending.issued_client_id)?;
                self.client.begin_issued_client(&issued).await?
            }
            SignInTarget::Registered(account) => {
                let locator = restore_registration(host_id, account)?;
                self.client.begin(host_id, Some(&locator)).await?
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
}
