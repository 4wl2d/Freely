use super::{
    identity, now_unix, parse_scopes, plan_allowed,
    transport::{post_form, receive, token_error},
    valid_client_id, valid_display, valid_scope, valid_subject, validate_token_response,
    ChatGptAuthError, ChatGptRegistration, ChatGptSignedInAccount, ChatGptSubscriptionClient,
    MAX_AUTH_BYTES, RESOURCE,
};
use crate::oauth::is_opaque;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::future::Future;
use std::time::{Duration, Instant};
use thiserror::Error;
use zeroize::{Zeroize, Zeroizing};

const RECORD_VERSION: u32 = 1;
const MAX_GRANT_AGE: u64 = 86_400;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
#[error("Unable to read or replace the protected ChatGPT plan record.")]
pub struct ChatGptPlanVaultError;

/// One protected account record and its exclusive owner lease. Keep the lease for
/// the lifetime of this handle, including during HTTP operations. Implementations
/// must protect these opaque record bytes at rest and publish replacements
/// atomically and durably before returning success. Do not log the bytes.
pub trait ChatGptPlanVault: Send {
    fn load(&self) -> Result<Option<Vec<u8>>, ChatGptPlanVaultError>;
    fn replace(&mut self, record: &[u8]) -> Result<(), ChatGptPlanVaultError>;
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ChatGptPlanStateError {
    #[error("Unable to read or replace the protected ChatGPT plan record.")]
    Vault,
    #[error("The protected ChatGPT plan record is invalid.")]
    RecordInvalid,
    #[error("This credential belongs to a different ChatGPT registration.")]
    RegistrationMismatch,
    #[error("Sign in to this ChatGPT registration again.")]
    ReauthorizationRequired,
    #[error("Finish signing out of this ChatGPT registration before connecting again.")]
    SignOutPending,
    #[error(transparent)]
    Authentication(#[from] ChatGptAuthError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatGptPlanSignOut {
    Revoked,
    LocalOnly,
    AlreadySignedOut,
}

/// The recoverable, exclusive owner of one verified registration's grant.
/// Selections and non-secret account metadata are managed separately.
pub struct ChatGptStoredPlan {
    registration: ChatGptRegistration,
    vault: Box<dyn ChatGptPlanVault>,
    active: Option<ChatGptSignedInAccount>,
}

impl Drop for ChatGptStoredPlan {
    fn drop(&mut self) {
        // Close admission before dropping the native owner lease.
        drop(self.active.take());
    }
}

impl ChatGptStoredPlan {
    pub const MAXIMUM_RECORD_BYTES: usize = 256 * 1_024;

    pub fn open(
        registration: ChatGptRegistration,
        vault: Box<dyn ChatGptPlanVault>,
    ) -> Result<Self, ChatGptPlanStateError> {
        if registration.host_id.get_version_num() != 4
            || registration.host_id.get_variant() != uuid::Variant::RFC4122
            || !valid_client_id(registration.client_id())
            || !valid_subject(registration.subject())
        {
            return Err(ChatGptPlanStateError::RegistrationMismatch);
        }
        let mut plan = Self {
            registration,
            vault,
            active: None,
        };
        if let Some(RecordState::Active { grant }) = plan.read()? {
            plan.active = Some(grant.account(plan.registration.clone())?);
        }
        Ok(plan)
    }

    pub fn account(&self) -> Option<&ChatGptSignedInAccount> {
        self.active.as_ref()
    }

    /// UTC deadline for scheduling renewal near expiry.
    pub fn access_expires_at_unix(&self) -> Option<u64> {
        self.active
            .as_ref()
            .map(|account| account.lifetime.expires_at)
    }

    /// Installs the result of a verified interactive sign-in without reusing the
    /// previous grant's catalog or carrying consent to a different identity.
    pub fn install(
        &mut self,
        account: ChatGptSignedInAccount,
    ) -> Result<(), ChatGptPlanStateError> {
        if account.registration() != &self.registration {
            return Err(ChatGptPlanStateError::RegistrationMismatch);
        }
        if matches!(self.read()?, Some(RecordState::SigningOut { .. })) {
            return Err(ChatGptPlanStateError::SignOutPending);
        }
        self.commit_active(Box::new(StoredGrant::from_account(&account)))
    }

    /// Records the explicit local decision before permitting account catalog and plan requests.
    pub fn approve_plan_use(&mut self) -> Result<(), ChatGptPlanStateError> {
        let mut grant = self.read_active()?;
        let active = self
            .active
            .as_ref()
            .ok_or(ChatGptPlanStateError::ReauthorizationRequired)?;
        active.check_grant()?;
        if grant.approved && active.approval.is_some() {
            return Ok(());
        }
        grant.approved = true;
        self.commit_active(grant)
    }

    pub fn withdraw_plan_approval(&mut self) -> Result<(), ChatGptPlanStateError> {
        drop(self.active.take());
        let mut grant = self.read_active()?;
        grant.approved = false;
        self.commit_active(grant)
    }

    /// Rotate the persisted renewable grant once. Until a new Active record is
    /// confirmed, an interrupted/rejected exchange requires interactive sign-in.
    pub async fn refresh(
        &mut self,
        client: &ChatGptSubscriptionClient,
    ) -> Result<(), ChatGptPlanStateError> {
        let mut previous = self.read_active()?;
        if self.active.is_none() {
            // A failed local write may leave prior consent on disk, but cannot
            // reopen admission in this owner. Retry the local operation first.
            return Err(ChatGptPlanStateError::ReauthorizationRequired);
        }
        let refresh_token = previous
            .refresh_token
            .as_deref()
            .filter(|_| previous.scopes.contains("offline_access"))
            .ok_or(ChatGptPlanStateError::ReauthorizationRequired)?;

        // Discovery does not consume the refresh token. Its failure leaves the grant alone.
        client.check_discovery().await?;
        drop(self.active.take());
        self.replace(RecordState::Refreshing)?;

        let request = post_form(
            &client.client,
            client.endpoints.token.clone(),
            &[
                ("grant_type", "refresh_token"),
                ("client_id", self.registration.client_id()),
                ("refresh_token", refresh_token),
                ("resource", RESOURCE),
            ],
        );
        let reply = receive(request, MAX_AUTH_BYTES, ChatGptAuthError::MalformedToken).await?;
        if reply.status != StatusCode::OK {
            return Err(refresh_error(reply.status, &reply.bytes));
        }
        let replacement: RefreshGrant = reply.json(ChatGptAuthError::MalformedToken)?;
        if replacement.refresh_token == refresh_token
            || replacement.access_token == previous.access_token
        {
            return Err(ChatGptAuthError::MalformedToken.into());
        }
        let lifetime = validate_token_response(
            &replacement.access_token,
            Some(&replacement.refresh_token),
            replacement.id_token.as_deref(),
            &replacement.token_type,
            replacement.expires_in,
        )?;
        let scopes = match replacement.scope.as_deref() {
            Some(value) => parse_scopes(Some(value), Some(&replacement.refresh_token))?,
            None => previous.scopes.clone(),
        };
        if !scopes.is_subset(&previous.scopes) {
            return Err(ChatGptAuthError::MalformedToken.into());
        }

        if let Some(id_token) = replacement.id_token {
            let jwks = client.identity_keys().await?;
            let identity = identity::verify_refreshed_id_token(
                &id_token,
                &jwks,
                self.registration.client_id(),
                self.registration.subject(),
                &previous.id_nonce,
                &previous.identity_binding,
                now_unix()?,
            )?;
            previous.id_token.zeroize();
            previous.id_token = id_token;
            if identity.display_name.is_some() {
                previous.display_name = identity.display_name;
            }
            if identity.email.is_some() {
                previous.email = identity.email;
            }
        }
        previous.access_token.zeroize();
        previous.refresh_token.zeroize();
        previous.access_token = replacement.access_token;
        previous.refresh_token = Some(replacement.refresh_token);
        previous.lifetime = lifetime;
        previous.approved &= plan_allowed(&scopes);
        previous.scopes = scopes;
        self.commit_active(previous)
    }

    /// Stops local admission and records the durable sign-out fence immediately.
    /// Poll the returned operation to revoke remotely and erase the cleanup token.
    /// Repeat to resume a sign-out interrupted before local cleanup.
    pub fn sign_out<'a>(
        &'a mut self,
        client: &'a ChatGptSubscriptionClient,
    ) -> impl Future<Output = Result<ChatGptPlanSignOut, ChatGptPlanStateError>> + Send + 'a {
        drop(self.active.take());
        let pending = self.prepare_sign_out();
        async move {
            let Some(pending) = pending? else {
                return Ok(ChatGptPlanSignOut::AlreadySignedOut);
            };
            let outcome = match pending.refresh_token.as_deref() {
                Some(token)
                    if client
                        .revoke_renewal_token(&self.registration, token, true)
                        .await
                        .is_ok() =>
                {
                    ChatGptPlanSignOut::Revoked
                }
                _ => ChatGptPlanSignOut::LocalOnly,
            };
            self.replace(RecordState::SignedOut)?;
            Ok(outcome)
        }
    }

    fn prepare_sign_out(&mut self) -> Result<Option<PendingSignOut>, ChatGptPlanStateError> {
        let refresh_token = match self.read()? {
            None | Some(RecordState::SignedOut) => return Ok(None),
            Some(RecordState::SigningOut { refresh_token }) => {
                return Ok(Some(PendingSignOut { refresh_token }));
            }
            Some(RecordState::Active { mut grant }) => grant.refresh_token.take(),
            // The old token may have rotated, so there is no confirmed token to revoke.
            Some(RecordState::Refreshing) => None,
        };
        self.replace(RecordState::SigningOut {
            refresh_token: refresh_token.clone(),
        })?;
        Ok(Some(PendingSignOut { refresh_token }))
    }

    fn read_active(&self) -> Result<Box<StoredGrant>, ChatGptPlanStateError> {
        match self.read()? {
            Some(RecordState::Active { grant }) => Ok(grant),
            Some(RecordState::SigningOut { .. }) => Err(ChatGptPlanStateError::SignOutPending),
            _ => Err(ChatGptPlanStateError::ReauthorizationRequired),
        }
    }

    fn read(&self) -> Result<Option<RecordState>, ChatGptPlanStateError> {
        let Some(bytes) = self
            .vault
            .load()
            .map_err(|_| ChatGptPlanStateError::Vault)?
        else {
            return Ok(None);
        };
        let bytes = Zeroizing::new(bytes);
        if bytes.len() > Self::MAXIMUM_RECORD_BYTES {
            return Err(ChatGptPlanStateError::RecordInvalid);
        }
        let record: PlanRecord =
            serde_json::from_slice(&bytes).map_err(|_| ChatGptPlanStateError::RecordInvalid)?;
        if record.version != RECORD_VERSION {
            return Err(ChatGptPlanStateError::RecordInvalid);
        }
        if record.registration != self.registration {
            return Err(ChatGptPlanStateError::RegistrationMismatch);
        }
        match &record.state {
            RecordState::Active { grant } => grant.validate(&self.registration)?,
            RecordState::SigningOut {
                refresh_token: Some(token),
            } if !is_opaque(token, 16_384) => {
                return Err(ChatGptPlanStateError::RecordInvalid);
            }
            _ => {}
        }
        Ok(Some(record.state))
    }

    fn replace(&mut self, state: RecordState) -> Result<(), ChatGptPlanStateError> {
        let record = PlanRecord {
            version: RECORD_VERSION,
            registration: self.registration.clone(),
            state,
        };
        let bytes = Zeroizing::new(
            serde_json::to_vec(&record).map_err(|_| ChatGptPlanStateError::RecordInvalid)?,
        );
        if bytes.len() > Self::MAXIMUM_RECORD_BYTES {
            return Err(ChatGptPlanStateError::RecordInvalid);
        }
        self.vault
            .replace(&bytes)
            .map_err(|_| ChatGptPlanStateError::Vault)
    }

    fn commit_active(&mut self, grant: Box<StoredGrant>) -> Result<(), ChatGptPlanStateError> {
        grant.validate(&self.registration)?;
        let account = grant.account(self.registration.clone())?;
        drop(self.active.take());
        self.replace(RecordState::Active { grant })?;
        self.active = Some(account);
        Ok(())
    }
}

struct PendingSignOut {
    refresh_token: Option<String>,
}

impl Drop for PendingSignOut {
    fn drop(&mut self) {
        self.refresh_token.zeroize();
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanRecord {
    version: u32,
    registration: ChatGptRegistration,
    state: RecordState,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case", deny_unknown_fields)]
enum RecordState {
    Active { grant: Box<StoredGrant> },
    Refreshing,
    SigningOut { refresh_token: Option<String> },
    SignedOut,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredGrant {
    access_token: String,
    refresh_token: Option<String>,
    id_token: String,
    id_nonce: String,
    identity_binding: identity::IdentityBinding,
    display_name: Option<String>,
    email: Option<String>,
    lifetime: GrantTimes,
    scopes: HashSet<String>,
    approved: bool,
}

impl Drop for StoredGrant {
    fn drop(&mut self) {
        self.access_token.zeroize();
        self.refresh_token.zeroize();
        self.id_token.zeroize();
        self.id_nonce.zeroize();
    }
}

impl StoredGrant {
    fn from_account(account: &ChatGptSignedInAccount) -> Self {
        Self {
            access_token: account.access_token.clone(),
            refresh_token: account.refresh_token.clone(),
            id_token: account.id_token.clone(),
            id_nonce: account.id_nonce.clone(),
            identity_binding: account.identity_binding.clone(),
            display_name: account.display_name.clone(),
            email: account.email.clone(),
            lifetime: account.lifetime,
            scopes: account.scopes.clone(),
            approved: account.approval.is_some(),
        }
    }

    fn validate(&self, registration: &ChatGptRegistration) -> Result<(), ChatGptPlanStateError> {
        let now = now_unix()?;
        if !self.lifetime.valid_at(now)
            || !self
                .identity_binding
                .valid_for(registration.client_id(), now)
            || !is_opaque(&self.access_token, 16_384)
            || !is_opaque(&self.id_token, 32_768)
            || !is_opaque(&self.id_nonce, 256)
            || self
                .refresh_token
                .as_deref()
                .is_some_and(|token| !is_opaque(token, 16_384))
            || self
                .display_name
                .as_deref()
                .is_some_and(|name| !valid_display(name, 1_024))
            || self
                .email
                .as_deref()
                .is_some_and(|email| !valid_display(email, 1_024))
            || self.scopes.len() > 128
            || self.scopes.iter().any(|scope| !valid_scope(scope))
            || self.scopes.iter().map(String::len).sum::<usize>()
                + self.scopes.len().saturating_sub(1)
                > 8_192
            || (self.scopes.contains("offline_access") && self.refresh_token.is_none())
            || (self.approved && !plan_allowed(&self.scopes))
        {
            return Err(ChatGptPlanStateError::RecordInvalid);
        }
        Ok(())
    }

    fn account(
        &self,
        registration: ChatGptRegistration,
    ) -> Result<ChatGptSignedInAccount, ChatGptPlanStateError> {
        let mut account = ChatGptSignedInAccount {
            registration,
            display_name: self.display_name.clone(),
            email: self.email.clone(),
            id_token: self.id_token.clone(),
            id_nonce: self.id_nonce.clone(),
            identity_binding: self.identity_binding.clone(),
            access_token: self.access_token.clone(),
            refresh_token: self.refresh_token.clone(),
            lifetime: self.lifetime,
            expires_at: self.lifetime.runtime_expiry()?,
            scopes: self.scopes.clone(),
            approval: None,
        };
        if self.approved && Instant::now() < account.expires_at {
            account.approve_plan_use()?;
        }
        Ok(account)
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GrantTimes {
    received_at: u64,
    expires_at: u64,
}

impl GrantTimes {
    pub(super) fn from_ttl(seconds: u64) -> Result<Self, ChatGptAuthError> {
        if !(1..=MAX_GRANT_AGE).contains(&seconds) {
            return Err(ChatGptAuthError::MalformedToken);
        }
        let received_at = now_unix()?;
        let expires_at = received_at
            .checked_add(seconds)
            .ok_or(ChatGptAuthError::MalformedToken)?;
        Ok(Self {
            received_at,
            expires_at,
        })
    }

    fn valid_at(self, now: u64) -> bool {
        self.received_at <= now
            && self
                .expires_at
                .checked_sub(self.received_at)
                .is_some_and(|age| (1..=MAX_GRANT_AGE).contains(&age))
    }

    pub(super) fn runtime_expiry(self) -> Result<Instant, ChatGptAuthError> {
        let now = now_unix()?;
        if !self.valid_at(now) {
            return Err(ChatGptAuthError::MalformedToken);
        }
        Ok(Instant::now() + Duration::from_secs(self.expires_at.saturating_sub(now)))
    }
}

#[derive(Deserialize)]
struct RefreshGrant {
    access_token: String,
    refresh_token: String,
    #[serde(default, deserialize_with = "present_string")]
    id_token: Option<String>,
    token_type: String,
    expires_in: u64,
    #[serde(default, deserialize_with = "present_string")]
    scope: Option<String>,
}

fn present_string<'de, D: serde::Deserializer<'de>>(
    decoder: D,
) -> Result<Option<String>, D::Error> {
    String::deserialize(decoder).map(Some)
}

fn refresh_error(status: StatusCode, bytes: &[u8]) -> ChatGptPlanStateError {
    #[derive(Deserialize)]
    struct Failure {
        error: String,
    }
    if serde_json::from_slice::<Failure>(bytes).is_ok_and(|failure| {
        matches!(
            failure.error.as_str(),
            "invalid_grant"
                | "invalid_refresh_token"
                | "token_expired"
                | "refresh_token_expired"
                | "refresh_token_invalidated"
                | "refresh_token_reused"
        )
    }) {
        return ChatGptPlanStateError::ReauthorizationRequired;
    }
    token_error(status, bytes).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    #[test]
    fn refresh_grant_distinguishes_omitted_fields_from_null() {
        let grant = json!({
            "access_token": "fixture-access",
            "refresh_token": "fixture-renewal",
            "token_type": "Bearer",
            "expires_in": 3600,
        });
        let unchanged: RefreshGrant = serde_json::from_value(grant.clone()).unwrap();
        assert!(unchanged.scope.is_none() && unchanged.id_token.is_none());
        for field in ["scope", "id_token"] {
            let mut null = grant.clone();
            null[field] = Value::Null;
            assert!(serde_json::from_value::<RefreshGrant>(null).is_err());
        }
    }
}
