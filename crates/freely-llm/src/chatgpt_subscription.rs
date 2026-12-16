//! ChatGPT plan authorization is separate from the OpenAI API-key route.
//! A verified identity grants no inference access until the user approves plan
//! usage and this exact account has returned a fresh model catalog.
//!
//! Start with [ChatGptSubscriptionClient::begin] in `login`. `transport` validates
//! discovery and HTTP replies. `durable` owns token rotation and sign-out, while
//! `plan` gates uploads and publication for already approved requests.

mod durable;
mod identity;
mod login;
mod loopback;
mod plan;
#[cfg(test)]
mod tests;

mod transport;

pub use durable::{
    ChatGptPlanSignOut, ChatGptPlanStateError, ChatGptPlanVault, ChatGptPlanVaultError,
    ChatGptStoredPlan,
};
pub use login::{ChatGptLoginAttempt, ChatGptPendingExchange};
pub use plan::{ChatGptPlanError, ChatGptPlanProvider};

use crate::oauth::is_opaque;
use freely_storage::{
    valid_chatgpt_host_id, valid_chatgpt_issued_client_id as valid_client_id,
    valid_chatgpt_subject as valid_subject,
};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use thiserror::Error;
use transport::{receive, Endpoints};
use uuid::Uuid;

const ISSUER: &str = "https://auth.openai.com";
const API: &str = "https://api.openai.com";
const RESOURCE: &str = "https://api.openai.com/v1";
const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
const INVOKE_SCOPE: &str = "resource.invoke";
const MAX_AUTH_BYTES: usize = 128 * 1_024;
const MAX_CATALOG_BYTES: usize = 1_024 * 1_024;
const MAX_CATALOG_MODELS: usize = 2_000;

#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum ChatGptAuthError {
    #[error("Invalid ChatGPT registration or host identifier.")]
    InvalidConfiguration,
    #[error("The ChatGPT identity service returned unexpected discovery metadata.")]
    InvalidDiscovery,
    #[error("Freely could not start the local ChatGPT callback listener.")]
    CallbackUnavailable,
    #[error("Invalid ChatGPT authorization callback.")]
    InvalidCallback,
    #[error("ChatGPT authorization was declined.")]
    Denied,
    #[error("The ChatGPT sign-in operation timed out.")]
    TimedOut,
    #[error("Freely could not reach the ChatGPT identity service.")]
    Connection,
    #[error("The ChatGPT authorization code has expired or was already used. Sign in again.")]
    InvalidGrant,
    #[error("ChatGPT rejected the issued client registration.")]
    ClientRejected,
    #[error("ChatGPT returned an invalid token grant.")]
    MalformedToken,
    #[error("The ChatGPT identity could not be verified for the selected account.")]
    InvalidIdentity,
    #[error("This ChatGPT account did not grant plan usage to Freely.")]
    PlanPermissionMissing,
    #[error("Approve use of the selected ChatGPT plan in Freely.")]
    PlanApprovalRequired,
    #[error("The ChatGPT session expired. Sign in again.")]
    SessionExpired,
    #[error("The ChatGPT account model list is invalid.")]
    MalformedCatalog,
    #[error("ChatGPT rejected access to the model list with HTTP status {status}.")]
    CatalogRejected { status: u16 },
    #[error("Local tokens were cleared. Check ChatGPT Settings to confirm remote revocation.")]
    RevocationUnconfirmed,
}

/// Persist one random UUIDv4 per installation before beginning the first sign-in.
/// This metadata identifies the account registration without carrying any credentials.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatGptRegistration {
    host_id: Uuid,
    client_id: String,
    subject: String,
}

/// Non-secret browser registration that can be retained before code exchange.
/// A new authorization attempt can reuse it if the one-time code failed or expired.
#[derive(Clone, Serialize, Deserialize)]
pub struct ChatGptIssuedClient {
    host_id: Uuid,
    client_id: String,
}

impl ChatGptIssuedClient {
    /// Restores a pending registration locator from saved metadata. This checks
    /// its format. The next sign-in still needs a verified identity.
    pub fn restore(host_id: Uuid, client_id: impl Into<String>) -> Result<Self, ChatGptAuthError> {
        let client_id = client_id.into();
        if !valid_chatgpt_host_id(host_id) || !valid_client_id(&client_id) {
            return Err(ChatGptAuthError::InvalidConfiguration);
        }
        Ok(Self { host_id, client_id })
    }

    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    pub fn host_id(&self) -> Uuid {
        self.host_id
    }
}

impl ChatGptRegistration {
    /// Restores an account locator from saved metadata. The subject binds the
    /// next sign-in to the saved identity. Authorization requires a verified sign-in.
    pub fn restore(
        host_id: Uuid,
        client_id: impl Into<String>,
        subject: impl Into<String>,
    ) -> Result<Self, ChatGptAuthError> {
        let issued = ChatGptIssuedClient::restore(host_id, client_id)?;
        let subject = subject.into();
        if !valid_subject(&subject) {
            return Err(ChatGptAuthError::InvalidConfiguration);
        }
        Ok(Self {
            host_id: issued.host_id,
            client_id: issued.client_id,
            subject,
        })
    }

    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    pub fn subject(&self) -> &str {
        &self.subject
    }

    pub fn host_id(&self) -> Uuid {
        self.host_id
    }
}

/// A verified account and its current protected-in-process grant. Only the
/// registration metadata can be serialized by the caller.
pub struct ChatGptSignedInAccount {
    registration: ChatGptRegistration,
    display_name: Option<String>,
    email: Option<String>,
    id_token: String,
    id_nonce: String,
    identity_binding: identity::IdentityBinding,
    access_token: String,
    refresh_token: Option<String>,
    lifetime: durable::GrantTimes,
    expires_at: Instant,
    scopes: HashSet<String>,
    approval: Option<Arc<plan::PlanApproval>>,
}

impl ChatGptSignedInAccount {
    pub fn registration(&self) -> &ChatGptRegistration {
        &self.registration
    }

    pub fn display_name(&self) -> Option<&str> {
        self.display_name.as_deref()
    }

    pub fn email(&self) -> Option<&str> {
        self.email.as_deref()
    }

    pub fn plan_permission_granted(&self) -> bool {
        plan_allowed(&self.scopes)
    }

    pub fn access_remaining(&self) -> Duration {
        self.expires_at.saturating_duration_since(Instant::now())
    }

    /// Whether this grant permits a refresh without another browser sign-in.
    pub fn can_refresh(&self) -> bool {
        self.refresh_token.is_some() && self.scopes.contains("offline_access")
    }

    pub fn plan_use_approved(&self) -> bool {
        self.approval.is_some() && self.check_grant().is_ok()
    }

    /// Call only in response to the user's explicit decision to use this account's plan.
    /// The token response supplies the service permission for personal and workspace accounts.
    pub fn approve_plan_use(&mut self) -> Result<(), ChatGptAuthError> {
        self.check_grant()?;
        self.approval.get_or_insert_with(|| {
            Arc::new(plan::PlanApproval::new(
                self.access_token.clone(),
                self.expires_at,
            ))
        });
        Ok(())
    }

    pub fn withdraw_plan_approval(&mut self) {
        if let Some(approval) = self.approval.take() {
            approval.withdraw();
        }
    }

    fn check_grant(&self) -> Result<(), ChatGptAuthError> {
        if !self.plan_permission_granted() {
            return Err(ChatGptAuthError::PlanPermissionMissing);
        }
        if Instant::now() >= self.expires_at {
            return Err(ChatGptAuthError::SessionExpired);
        }
        Ok(())
    }

    fn approval(&self) -> Result<&Arc<plan::PlanApproval>, ChatGptAuthError> {
        self.check_grant()?;
        self.approval
            .as_ref()
            .ok_or(ChatGptAuthError::PlanApprovalRequired)
    }
}

impl Drop for ChatGptSignedInAccount {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.withdraw_plan_approval();
        self.access_token.zeroize();
        self.refresh_token.zeroize();
        self.id_token.zeroize();
        self.id_nonce.zeroize();
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChatGptModel {
    pub slug: String,
    pub display_name: String,
}

/// OpenAI's public-client flow for ChatGPT plan usage in local open-source apps.
pub struct ChatGptSubscriptionClient {
    client: Client,
    endpoints: Endpoints,
}

impl ChatGptSubscriptionClient {
    /// Fetch models for this exact verified account, using only its approved plan grant.
    pub async fn models(
        &self,
        account: &ChatGptSignedInAccount,
    ) -> Result<Vec<ChatGptModel>, ChatGptAuthError> {
        let approval = account.approval()?;
        let bearer = approval.catalog_bearer()?;
        let response = receive(
            self.client
                .get(self.endpoints.catalog.clone())
                .bearer_auth(bearer.as_str()),
            MAX_CATALOG_BYTES,
            ChatGptAuthError::MalformedCatalog,
        )
        .await?;
        if response.status != StatusCode::OK {
            if matches!(
                response.status,
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
            ) {
                // The service rejected this account. A previous catalog must
                // no longer admit requests, even through an existing provider.
                approval.record_models(&[])?;
            }
            return Err(ChatGptAuthError::CatalogRejected {
                status: response.status.as_u16(),
            });
        }
        let catalog: Catalog = response.json(ChatGptAuthError::MalformedCatalog)?;
        if catalog.models.len() > MAX_CATALOG_MODELS {
            return Err(ChatGptAuthError::MalformedCatalog);
        }
        let mut seen = HashSet::new();
        if catalog.models.iter().any(|model| {
            !freely_storage::valid_model_id(&model.slug)
                || !valid_display(&model.display_name, 1_024)
                || !is_opaque(&model.visibility, 64)
                || model.slug.contains(bearer.as_str())
                || model.display_name.contains(bearer.as_str())
                || !seen.insert(model.slug.as_bytes())
        }) {
            return Err(ChatGptAuthError::MalformedCatalog);
        }
        let models: Vec<_> = catalog
            .models
            .into_iter()
            .filter(|model| model.visibility == "list")
            .map(|model| ChatGptModel {
                slug: model.slug,
                display_name: model.display_name,
            })
            .collect();
        approval.record_models(&models)?;
        Ok(models)
    }

    /// Binds a text response provider to this account's current approval and an exact
    /// visible model slug obtained through `models`. A new approval needs a fresh catalog.
    pub fn answer_provider(
        &self,
        account: &ChatGptSignedInAccount,
        model_slug: &str,
        budget: Arc<crate::SharedRequestBudget>,
    ) -> Result<ChatGptPlanProvider, ChatGptPlanError> {
        ChatGptPlanProvider::new(
            account.registration().clone(),
            account.approval()?.clone(),
            model_slug,
            self.endpoints.responses.as_str(),
            budget,
        )
    }

    /// Withdraws local authorization immediately and returns the remote revocation operation.
    /// Retain the registration separately to reuse the same issued ID on sign-in.
    pub fn disconnect(
        &self,
        mut account: ChatGptSignedInAccount,
    ) -> impl std::future::Future<Output = Result<(), ChatGptAuthError>> + '_ {
        account.withdraw_plan_approval();
        async move {
            let Some(refresh_token) = account.refresh_token.as_deref() else {
                return Ok(());
            };
            self.revoke_renewal_token(&account.registration, refresh_token, false)
                .await
        }
    }
}

fn plan_allowed(scopes: &HashSet<String>) -> bool {
    scopes.contains(PLAN_SCOPE) && scopes.contains(INVOKE_SCOPE)
}

fn validate_token_response(
    access_token: &str,
    refresh_token: Option<&str>,
    id_token: Option<&str>,
    token_type: &str,
    expires_in: u64,
) -> Result<durable::GrantTimes, ChatGptAuthError> {
    if !token_type.eq_ignore_ascii_case("Bearer")
        || !is_opaque(access_token, 16_384)
        || id_token.is_some_and(|token| !is_opaque(token, 32_768))
        || refresh_token.is_some_and(|token| !is_opaque(token, 16_384))
    {
        return Err(ChatGptAuthError::MalformedToken);
    }
    durable::GrantTimes::from_ttl(expires_in)
}

fn valid_display(text: &str, max_bytes: usize) -> bool {
    !text.is_empty() && text.len() <= max_bytes && !text.chars().any(char::is_control)
}

fn now_unix() -> Result<u64, ChatGptAuthError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .map_err(|_| ChatGptAuthError::InvalidIdentity)
}

fn parse_scopes(
    value: Option<&str>,
    refresh_token: Option<&str>,
) -> Result<HashSet<String>, ChatGptAuthError> {
    let text = value.unwrap_or_default();
    if text.len() > 8_192 {
        return Err(ChatGptAuthError::MalformedToken);
    }
    let values: Vec<&str> = text.split(' ').filter(|scope| !scope.is_empty()).collect();
    if values.len() > 128 || values.iter().any(|scope| !valid_scope(scope)) {
        return Err(ChatGptAuthError::MalformedToken);
    }
    let scopes: HashSet<String> = values.into_iter().map(str::to_owned).collect();
    if scopes.contains("offline_access") && refresh_token.is_none() {
        return Err(ChatGptAuthError::MalformedToken);
    }
    Ok(scopes)
}

fn valid_scope(scope: &str) -> bool {
    !scope.is_empty()
        && scope.len() <= 256
        && scope
            .bytes()
            .all(|byte| matches!(byte, 0x21 | 0x23..=0x5b | 0x5d..=0x7e))
}

#[derive(Deserialize)]
struct Catalog {
    models: Vec<WireModel>,
}

#[derive(Deserialize)]
struct WireModel {
    slug: String,
    display_name: String,
    visibility: String,
}
