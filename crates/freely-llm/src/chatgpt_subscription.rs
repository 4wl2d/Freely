mod durable;
mod identity;
mod loopback;
mod plan;
#[cfg(test)]
mod tests;

pub use durable::{
    ChatGptPlanSignOut, ChatGptPlanStateError, ChatGptPlanVault, ChatGptPlanVaultError,
    ChatGptStoredPlan,
};
pub use plan::{ChatGptPlanError, ChatGptPlanProvider};

use crate::oauth::{is_opaque, PkceChallenge};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use freely_storage::{
    valid_chatgpt_host_id, valid_chatgpt_issued_client_id as valid_client_id,
    valid_chatgpt_subject as valid_subject,
};
use loopback::Loopback;
use reqwest::{Client, RequestBuilder, StatusCode};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use thiserror::Error;
use url::{form_urlencoded, Url};
use uuid::Uuid;

const ISSUER: &str = "https://auth.openai.com";
const API: &str = "https://api.openai.com";
const RESOURCE: &str = "https://api.openai.com/v1";
const DYNAMIC_CLIENT: &str = "dynamic_agent_client";
const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
const INVOKE_SCOPE: &str = "resource.invoke";
const AUTH_SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);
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

/// Owns the loopback listener and security state from one authorization attempt.
/// Open this URL via the system browser. Dropping the attempt closes the listener.
pub struct ChatGptLoginAttempt {
    browser_url: Url,
    loopback: Loopback,
    host_id: Uuid,
    pkce: PkceChallenge,
    nonce: String,
    client_id: Option<String>,
    saved: Option<ChatGptRegistration>,
}

impl ChatGptLoginAttempt {
    pub fn authorization_url(&self) -> &Url {
        &self.browser_url
    }

    /// Completes the one-shot loopback stage. The returned registration can be
    /// saved before sending the authorization code to the token endpoint.
    pub async fn receive(self) -> Result<ChatGptPendingExchange, ChatGptAuthError> {
        let redirect_uri = self.loopback.redirect_uri().clone();
        let callback = self
            .loopback
            .receive(&self.pkce.state, LOGIN_TIMEOUT)
            .await?;
        let client_id = match (self.client_id, callback.issued_client_id) {
            (Some(saved), Some(issued)) if issued != saved => {
                return Err(ChatGptAuthError::InvalidCallback)
            }
            (Some(saved), _) => saved,
            (None, Some(issued)) if valid_client_id(&issued) => issued,
            _ => return Err(ChatGptAuthError::InvalidCallback),
        };
        Ok(ChatGptPendingExchange {
            issued_client: ChatGptIssuedClient {
                host_id: self.host_id,
                client_id,
            },
            code: callback.code,
            redirect_uri,
            verifier: self.pkce.verifier,
            nonce: self.nonce,
            expected_subject: self.saved.map(|saved| saved.subject),
        })
    }
}

pub struct ChatGptPendingExchange {
    issued_client: ChatGptIssuedClient,
    code: String,
    redirect_uri: Url,
    verifier: String,
    nonce: String,
    expected_subject: Option<String>,
}

impl ChatGptPendingExchange {
    pub fn issued_client(&self) -> Option<&ChatGptIssuedClient> {
        self.expected_subject
            .is_none()
            .then_some(&self.issued_client)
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
        self.scopes.contains(PLAN_SCOPE) && self.scopes.contains(INVOKE_SCOPE)
    }

    pub fn access_remaining(&self) -> Duration {
        self.expires_at.saturating_duration_since(Instant::now())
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
        self.withdraw_plan_approval();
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
    pub fn new() -> Result<Self, ChatGptAuthError> {
        Self::with_endpoints(Endpoints::new(ISSUER, API), true)
    }

    fn with_endpoints(endpoints: Endpoints, https_only: bool) -> Result<Self, ChatGptAuthError> {
        let mut builder = Client::builder()
            .https_only(https_only)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15));
        if !https_only {
            builder = builder.no_proxy();
        }
        let client = builder.build().map_err(connection_error)?;
        Ok(Self { client, endpoints })
    }

    #[cfg(test)]
    fn with_test_origin(origin: &str) -> Self {
        Self::with_endpoints(Endpoints::new(origin, origin), false)
            .expect("local authority fixture")
    }

    pub async fn begin(
        &self,
        host_id: Uuid,
        saved: Option<&ChatGptRegistration>,
    ) -> Result<ChatGptLoginAttempt, ChatGptAuthError> {
        self.prepare(
            host_id,
            saved.map(ChatGptRegistration::client_id),
            saved,
            None,
        )
        .await
    }

    /// Retries an incomplete first registration that has no verified identity yet.
    /// For a verified account, call `begin` or `begin_reauthorization` to bind the subject.
    pub async fn begin_issued_client(
        &self,
        issued_client: &ChatGptIssuedClient,
    ) -> Result<ChatGptLoginAttempt, ChatGptAuthError> {
        self.prepare(
            issued_client.host_id,
            Some(&issued_client.client_id),
            None,
            None,
        )
        .await
    }

    /// Reuses the verified identity, issued client ID and existing runtime's host ID.
    /// The authorization URL may carry an ID-token hint and should only be sent to the system browser.
    pub async fn begin_reauthorization(
        &self,
        account: &ChatGptSignedInAccount,
    ) -> Result<ChatGptLoginAttempt, ChatGptAuthError> {
        self.prepare(
            account.registration.host_id,
            Some(account.registration.client_id()),
            Some(&account.registration),
            Some(&account.id_token),
        )
        .await
    }

    async fn prepare(
        &self,
        host_id: Uuid,
        client_id: Option<&str>,
        saved: Option<&ChatGptRegistration>,
        id_hint: Option<&str>,
    ) -> Result<ChatGptLoginAttempt, ChatGptAuthError> {
        if !valid_chatgpt_host_id(host_id)
            || client_id.is_some_and(|id| !valid_client_id(id))
            || saved.is_some_and(|registration| {
                registration.host_id != host_id || !valid_subject(&registration.subject)
            })
        {
            return Err(ChatGptAuthError::InvalidConfiguration);
        }
        let loopback = Loopback::bind().await?;
        let pkce = PkceChallenge::generate();
        let mut nonce_bytes = [0; 32];
        aws_lc_rs::rand::fill(&mut nonce_bytes)
            .map_err(|_| ChatGptAuthError::InvalidConfiguration)?;
        let nonce = URL_SAFE_NO_PAD.encode(nonce_bytes);
        let mut browser_url = self.endpoints.authorization.clone();
        let host = format!("urn:uuid:{host_id}");
        {
            let mut query = browser_url.query_pairs_mut();
            query
                .append_pair("client_id", client_id.unwrap_or(DYNAMIC_CLIENT))
                .append_pair("ext_agent_host_id", &host)
                .append_pair("response_type", "code")
                .append_pair("redirect_uri", loopback.redirect_uri().as_str())
                .append_pair("scope", AUTH_SCOPES)
                .append_pair("resource", RESOURCE)
                .append_pair("state", &pkce.state)
                .append_pair("nonce", &nonce)
                .append_pair("code_challenge_method", "S256")
                .append_pair("code_challenge", &pkce.challenge);
            if client_id.is_none() {
                query.append_pair("agent_name_hint", "Freely");
            } else if let Some(hint) = id_hint {
                query.append_pair("id_token_hint", hint);
            }
        }
        Ok(ChatGptLoginAttempt {
            browser_url,
            loopback,
            host_id,
            pkce,
            nonce,
            client_id: client_id.map(str::to_owned),
            saved: saved.cloned(),
        })
    }

    /// Finish the browser attempt after validating the callback and exchanging the code.
    /// Cancellation drops all pending transport work. No token is committed until validation completes.
    pub async fn complete(
        &self,
        attempt: ChatGptLoginAttempt,
    ) -> Result<ChatGptSignedInAccount, ChatGptAuthError> {
        self.exchange(attempt.receive().await?).await
    }

    /// Exchanges a validated callback with its original code verifier and redirect URI.
    pub async fn exchange(
        &self,
        pending: ChatGptPendingExchange,
    ) -> Result<ChatGptSignedInAccount, ChatGptAuthError> {
        let client_id = pending.issued_client.client_id;
        self.check_discovery().await?;
        let request = post_form(
            &self.client,
            self.endpoints.token.clone(),
            &[
                ("grant_type", "authorization_code"),
                ("client_id", &client_id),
                ("code", &pending.code),
                ("code_verifier", &pending.verifier),
                ("redirect_uri", pending.redirect_uri.as_str()),
                ("resource", RESOURCE),
            ],
        );
        let reply = receive(request, MAX_AUTH_BYTES, ChatGptAuthError::MalformedToken).await?;
        if reply.status != StatusCode::OK {
            return Err(token_error(reply.status, &reply.bytes));
        }
        let grant: CodeGrant = reply.json(ChatGptAuthError::MalformedToken)?;
        let lifetime = validate_token_response(
            &grant.access_token,
            grant.refresh_token.as_deref(),
            Some(&grant.id_token),
            &grant.token_type,
            grant.expires_in,
        )?;
        let scopes = parse_scopes(grant.scope.as_deref(), grant.refresh_token.as_deref())?;
        let jwks = self.identity_keys().await?;
        let identity = identity::verify_id_token(
            &grant.id_token,
            &jwks,
            &client_id,
            &pending.nonce,
            now_unix()?,
        )?;
        if pending
            .expected_subject
            .is_some_and(|subject| subject != identity.subject)
        {
            return Err(ChatGptAuthError::InvalidIdentity);
        }
        Ok(ChatGptSignedInAccount {
            registration: ChatGptRegistration {
                host_id: pending.issued_client.host_id,
                client_id,
                subject: identity.subject,
            },
            display_name: identity.display_name,
            email: identity.email,
            id_token: grant.id_token,
            id_nonce: pending.nonce,
            identity_binding: identity.binding,
            access_token: grant.access_token,
            refresh_token: grant.refresh_token,
            expires_at: lifetime.runtime_expiry()?,
            lifetime,
            scopes,
            approval: None,
        })
    }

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
                .bearer_auth(&bearer),
            MAX_CATALOG_BYTES,
            ChatGptAuthError::MalformedCatalog,
        )
        .await?;
        if response.status != StatusCode::OK {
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
            !valid_display(&model.slug, 256)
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

    async fn revoke_renewal_token(
        &self,
        registration: &ChatGptRegistration,
        refresh_token: &str,
        retry_transient: bool,
    ) -> Result<(), ChatGptAuthError> {
        let first = self.revoke_attempt(registration, refresh_token).await;
        let result = if retry_transient && first == Err(RevokeFailure::Transient) {
            tokio::time::sleep(Duration::from_millis(250)).await;
            self.revoke_attempt(registration, refresh_token).await
        } else {
            first
        };
        result.map_err(|_| ChatGptAuthError::RevocationUnconfirmed)
    }

    async fn revoke_attempt(
        &self,
        registration: &ChatGptRegistration,
        refresh_token: &str,
    ) -> Result<(), RevokeFailure> {
        self.check_discovery()
            .await
            .map_err(RevokeFailure::from_auth)?;
        let response = receive(
            post_form(
                &self.client,
                self.endpoints.revoke.clone(),
                &[
                    ("token", refresh_token),
                    ("token_type_hint", "refresh_token"),
                    ("client_id", registration.client_id()),
                ],
            ),
            MAX_AUTH_BYTES,
            ChatGptAuthError::RevocationUnconfirmed,
        )
        .await
        .map_err(RevokeFailure::from_auth)?;
        if response.status.is_server_error() {
            return Err(RevokeFailure::Transient);
        }
        if response.status != StatusCode::OK || !response.bytes.is_empty() {
            return Err(RevokeFailure::Unconfirmed);
        }
        Ok(())
    }

    async fn identity_keys(&self) -> Result<Vec<u8>, ChatGptAuthError> {
        let response = receive(
            self.client.get(self.endpoints.jwks.clone()),
            MAX_AUTH_BYTES,
            ChatGptAuthError::InvalidIdentity,
        )
        .await?;
        if response.status != StatusCode::OK || !response.is_json {
            return Err(ChatGptAuthError::InvalidIdentity);
        }
        Ok(response.bytes)
    }

    async fn check_discovery(&self) -> Result<(), ChatGptAuthError> {
        let document: Discovery = receive(
            self.client.get(self.endpoints.discovery.clone()),
            MAX_AUTH_BYTES,
            ChatGptAuthError::InvalidDiscovery,
        )
        .await?
        .json(ChatGptAuthError::InvalidDiscovery)?;
        if document.issuer != ISSUER
            || document.authorization_endpoint != self.endpoints.authorization.as_str()
            || document.token_endpoint != self.endpoints.token.as_str()
            || document.jwks_uri != self.endpoints.jwks.as_str()
            || document.revocation_endpoint != self.endpoints.revoke.as_str()
            || !document
                .code_challenge_methods_supported
                .iter()
                .any(|method| method == "S256")
            || !document
                .id_token_signing_alg_values_supported
                .iter()
                .any(|algorithm| algorithm == "RS256")
        {
            return Err(ChatGptAuthError::InvalidDiscovery);
        }
        Ok(())
    }
}

#[derive(PartialEq, Eq)]
enum RevokeFailure {
    Transient,
    Unconfirmed,
}

impl RevokeFailure {
    fn from_auth(error: ChatGptAuthError) -> Self {
        match error {
            ChatGptAuthError::Connection | ChatGptAuthError::TimedOut => Self::Transient,
            _ => Self::Unconfirmed,
        }
    }
}

struct Endpoints {
    authorization: Url,
    token: Url,
    discovery: Url,
    jwks: Url,
    revoke: Url,
    catalog: Url,
    responses: Url,
}

impl Endpoints {
    fn new(auth: &str, api: &str) -> Self {
        let auth = Url::parse(auth).expect("valid ChatGPT authority");
        let api = Url::parse(api).expect("valid ChatGPT API authority");
        Self {
            authorization: auth
                .join("/api/accounts/authorize")
                .expect("fixed authorization path"),
            token: auth
                .join("/api/accounts/oauth/token")
                .expect("fixed token path"),
            discovery: auth
                .join("/.well-known/openid-configuration")
                .expect("fixed discovery path"),
            jwks: auth
                .join("/.well-known/jwks.json")
                .expect("fixed signing key path"),
            revoke: auth
                .join("/api/accounts/oauth/revoke")
                .expect("fixed revocation path"),
            catalog: api.join("/v1/models").expect("fixed model catalog path"),
            responses: api.join("/v1/responses").expect("fixed plan response path"),
        }
    }
}

#[derive(Deserialize)]
struct Discovery {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
    revocation_endpoint: String,
    code_challenge_methods_supported: Vec<String>,
    id_token_signing_alg_values_supported: Vec<String>,
}

#[derive(Deserialize)]
struct CodeGrant {
    access_token: String,
    refresh_token: Option<String>,
    id_token: String,
    token_type: String,
    expires_in: u64,
    scope: Option<String>,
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

struct Reply {
    status: StatusCode,
    is_json: bool,
    bytes: Vec<u8>,
}

impl Reply {
    fn json<T: serde::de::DeserializeOwned>(
        self,
        invalid: ChatGptAuthError,
    ) -> Result<T, ChatGptAuthError> {
        if self.status != StatusCode::OK || !self.is_json {
            return Err(invalid);
        }
        serde_json::from_slice(&self.bytes).map_err(|_| invalid)
    }
}

async fn receive(
    request: RequestBuilder,
    cap: usize,
    invalid: ChatGptAuthError,
) -> Result<Reply, ChatGptAuthError> {
    let mut response = request
        .header(reqwest::header::ACCEPT, "application/json")
        .header(reqwest::header::CACHE_CONTROL, "no-store")
        .send()
        .await
        .map_err(connection_error)?;
    let status = response.status();
    let is_json = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"));
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(connection_error)? {
        if chunk.len() > cap - bytes.len() {
            return Err(invalid);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(Reply {
        status,
        is_json,
        bytes,
    })
}

fn post_form(client: &Client, target: Url, pairs: &[(&str, &str)]) -> RequestBuilder {
    let body = form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs.iter().copied())
        .finish();
    client
        .post(target)
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body(body)
}

fn connection_error(error: reqwest::Error) -> ChatGptAuthError {
    if error.is_timeout() {
        ChatGptAuthError::TimedOut
    } else {
        ChatGptAuthError::Connection
    }
}

fn token_error(status: StatusCode, bytes: &[u8]) -> ChatGptAuthError {
    #[derive(Deserialize)]
    struct WireFailure {
        error: String,
    }
    let code = serde_json::from_slice::<WireFailure>(bytes)
        .ok()
        .map(|value| value.error);
    match (status, code.as_deref()) {
        (StatusCode::BAD_REQUEST, Some("invalid_grant")) => ChatGptAuthError::InvalidGrant,
        (_, Some("invalid_client" | "unauthorized_client")) => ChatGptAuthError::ClientRejected,
        (status, _) if status.is_server_error() => ChatGptAuthError::Connection,
        _ => ChatGptAuthError::MalformedToken,
    }
}
