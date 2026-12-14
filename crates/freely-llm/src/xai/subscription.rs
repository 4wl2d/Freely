//! The established xAI OAuth vault uses the Swift reference date and stable
//! serialized field names. Preserve that format for existing installations.

use crate::http::ResponseBytes;
use crate::oauth::{
    is_opaque, OAuthError, PkceChallenge, SubscriptionClientConfiguration, AUTHORIZATION_ENDPOINT,
    OAUTH_ISSUER,
};
use serde::{Deserialize, Serialize};
use std::{
    future::Future,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{watch, Mutex, MutexGuard};
use url::Url;
use uuid::Uuid;
use zeroize::Zeroize;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use zeroize::Zeroizing;

const DISCOVERY_ENDPOINT: &str = "https://auth.x.ai/.well-known/openid-configuration";
const TOKEN_ENDPOINT: &str = "https://auth.x.ai/oauth2/token";
const REVOCATION_ENDPOINT: &str = "https://auth.x.ai/oauth2/revoke";
const SCOPES: &str = "api:access offline_access";
const MAX_RESPONSE_BYTES: usize = 64 * 1_024;
const SWIFT_DATE_EPOCH: f64 = 978_307_200.0;

/// One expiring callback flow, bound to the client and epoch that created it.
pub struct OAuthAuthorizationAttempt {
    owner: Uuid,
    epoch: u64,
    expires: Instant,
    challenge: PkceChallenge,
    authorize: Url,
}

impl OAuthAuthorizationAttempt {
    pub fn authorization_url(&self) -> &Url {
        &self.authorize
    }
}

#[derive(Clone, Copy)]
struct SessionState {
    epoch: u64,
    allows_session: bool,
    disconnecting: bool,
    revocation_unconfirmed: bool,
}

/// Registered xAI OAuth connection. Browser presentation is owned by the platform shell.
pub struct OAuthTokenClient {
    id: Uuid,
    configuration: SubscriptionClientConfiguration,
    transport: Transport,
    store: Arc<dyn TokenStore>,
    state: watch::Sender<SessionState>,
    operation: Mutex<()>,
    disconnection: Mutex<()>,
}

impl OAuthTokenClient {
    pub fn new(configuration: SubscriptionClientConfiguration) -> Result<Self, OAuthError> {
        configuration.validate()?;
        Ok(Self::with_transport(
            configuration,
            Transport::new()?,
            platform_token_store()?,
        ))
    }

    #[cfg(target_os = "macos")]
    pub fn with_keychain_interaction(
        configuration: SubscriptionClientConfiguration,
        interaction: Arc<crate::macos_keychain::KeychainInteraction>,
    ) -> Result<Self, OAuthError> {
        configuration.validate()?;
        Ok(Self::with_transport(
            configuration,
            Transport::new()?,
            Arc::new(Vault::subscription().with_interaction(interaction)),
        ))
    }

    fn with_transport(
        configuration: SubscriptionClientConfiguration,
        transport: Transport,
        store: Arc<dyn TokenStore>,
    ) -> Self {
        Self {
            id: Uuid::new_v4(),
            configuration,
            transport,
            store,
            state: watch::channel(SessionState {
                epoch: 0,
                allows_session: true,
                disconnecting: false,
                revocation_unconfirmed: false,
            })
            .0,
            operation: Mutex::new(()),
            disconnection: Mutex::new(()),
        }
    }

    pub async fn begin_authorization(&self) -> Result<OAuthAuthorizationAttempt, OAuthError> {
        let mut epoch = None;
        self.state.send_if_modified(|state| {
            if state.disconnecting {
                return false;
            }
            state.epoch = state.epoch.wrapping_add(1);
            epoch = Some(state.epoch);
            true
        });
        let epoch = epoch.ok_or(OAuthError::Disconnected)?;
        let _operation = self.own_operation(epoch).await?;
        let data = self
            .until_current(epoch, self.transport.discover())
            .await??;
        let metadata: Discovery =
            serde_json::from_slice(&data).map_err(|_| OAuthError::InvalidDiscovery)?;
        metadata.validate()?;
        let challenge = PkceChallenge::generate();
        let authorize =
            challenge.build_authorize_url(&metadata.authorization_endpoint, &self.configuration)?;
        drop(self.current_state(epoch)?);
        Ok(OAuthAuthorizationAttempt {
            owner: self.id,
            epoch,
            expires: Instant::now() + Duration::from_secs(600),
            challenge,
            authorize,
        })
    }

    pub async fn exchange_callback(
        &self,
        attempt: OAuthAuthorizationAttempt,
        callback_url: &str,
    ) -> Result<(), OAuthError> {
        if attempt.owner != self.id || Instant::now() >= attempt.expires {
            return Err(OAuthError::InvalidCallback);
        }
        let epoch = attempt.epoch;
        let code = attempt.challenge.validate_callback(callback_url)?;
        let _operation = self.own_operation(epoch).await?;
        let fields = [
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("client_id", self.configuration.client_id.as_str()),
            ("redirect_uri", self.configuration.redirect_uri.as_str()),
            ("code_verifier", attempt.challenge.verifier.as_str()),
        ];
        let data = self
            .until_current(epoch, self.transport.token(&fields))
            .await??;
        let tokens =
            StoredTokens::from_response(&data, &self.configuration.client_id, SCOPES, None)?;
        let mut result = Err(OAuthError::Cancelled);
        self.state.send_if_modified(|state| {
            if state.epoch != epoch {
                return false;
            }
            result = self.store.save(&tokens);
            if result.is_err() {
                return false;
            }
            state.allows_session = true;
            state.revocation_unconfirmed = false;
            true
        });
        result
    }

    pub async fn has_session(&self) -> Result<bool, OAuthError> {
        let epoch = self.state.borrow().epoch;
        let _operation = self.own_operation(epoch).await?;
        Ok(self.session_tokens(epoch)?.is_some_and(|tokens| {
            tokens.expires_at > current_time() || tokens.refresh_token.is_some()
        }))
    }

    pub async fn access_token(&self) -> Result<String, OAuthError> {
        let epoch = self.state.borrow().epoch;
        // One refresh at a time. Later callers see the newly committed token.
        let _operation = self.own_operation(epoch).await?;
        let mut tokens = self
            .session_tokens(epoch)?
            .ok_or(OAuthError::Disconnected)?;
        let now = current_time();
        if now < tokens.refresh_after.unwrap_or(tokens.expires_at - 60.0)
            || (tokens.refresh_token.is_none() && now < tokens.expires_at)
        {
            drop(self.current_state(epoch)?);
            return Ok(std::mem::take(&mut tokens.access_token));
        }
        let refresh = tokens.refresh_token.as_deref().ok_or(OAuthError::Expired)?;
        let fields = [
            ("grant_type", "refresh_token"),
            ("client_id", self.configuration.client_id.as_str()),
            ("refresh_token", refresh),
        ];
        let data = self
            .until_current(epoch, self.transport.token(&fields))
            .await??;
        let mut updated = StoredTokens::from_response(
            &data,
            &self.configuration.client_id,
            &tokens.scope,
            Some(refresh),
        )?;
        let _current = self.current_state(epoch)?;
        self.store.save(&updated)?;
        Ok(std::mem::take(&mut updated.access_token))
    }

    pub async fn disconnect(&self) -> Result<(), OAuthError> {
        let _serialized = self.disconnection.lock().await;
        let mut epoch = 0;
        self.state.send_modify(|state| {
            state.epoch = state.epoch.wrapping_add(1);
            epoch = state.epoch;
            state.allows_session = false;
            state.disconnecting = true;
        });
        let _disconnection = ResetDisconnection(&self.state);
        let stored = self.store.load();
        self.store
            .delete()
            .map_err(|_| OAuthError::LocalDeletionFailed)?;
        if !matches!(&stored, Ok(None)) {
            self.state
                .send_modify(|state| state.revocation_unconfirmed = true);
        }
        let _operation = self
            .own_operation(epoch)
            .await
            .map_err(|_| OAuthError::RevocationUnconfirmed)?;
        let Some(tokens) = stored.map_err(|_| OAuthError::RevocationUnconfirmed)? else {
            return if self.state.borrow().revocation_unconfirmed {
                Err(OAuthError::RevocationUnconfirmed)
            } else {
                Ok(())
            };
        };
        let (token, hint) = tokens
            .refresh_token
            .as_deref()
            .map_or((tokens.access_token.as_str(), "access_token"), |refresh| {
                (refresh, "refresh_token")
            });
        let fields = [
            ("token", token),
            ("client_id", tokens.client_id.as_str()),
            ("token_type_hint", hint),
        ];
        self.until_current(epoch, self.transport.revoke(&fields))
            .await
            .and_then(|result| result)
            .map_err(|_| OAuthError::RevocationUnconfirmed)?;
        self.state
            .send_modify(|state| state.revocation_unconfirmed = false);
        Ok(())
    }

    pub async fn cancel_pending(&self) {
        self.state
            .send_modify(|state| state.epoch = state.epoch.wrapping_add(1));
        let _operation = self.operation.lock().await;
    }

    fn session_tokens(&self, epoch: u64) -> Result<Option<StoredTokens>, OAuthError> {
        let state = self.current_state(epoch)?;
        if !state.allows_session || state.disconnecting {
            return Ok(None);
        }
        Ok(self
            .store
            .load()?
            .filter(|tokens| tokens.client_id == self.configuration.client_id))
    }

    fn current_state(&self, epoch: u64) -> Result<watch::Ref<'_, SessionState>, OAuthError> {
        let state = self.state.borrow();
        if state.epoch == epoch {
            Ok(state)
        } else {
            Err(OAuthError::Cancelled)
        }
    }

    async fn own_operation(&self, epoch: u64) -> Result<MutexGuard<'_, ()>, OAuthError> {
        self.until_current(epoch, self.operation.lock()).await
    }

    async fn until_current<T>(
        &self,
        epoch: u64,
        future: impl Future<Output = T>,
    ) -> Result<T, OAuthError> {
        let mut changed = self.state.subscribe();
        tokio::select! {
            biased;
            _ = changed.wait_for(|state| state.epoch != epoch) => Err(OAuthError::Cancelled),
            result = future => Ok(result),
        }
    }
}

struct ResetDisconnection<'a>(&'a watch::Sender<SessionState>);

impl Drop for ResetDisconnection<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|state| state.disconnecting = false);
    }
}

#[derive(Deserialize)]
struct Discovery {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    revocation_endpoint: Option<String>,
    scopes_supported: Vec<String>,
    code_challenge_methods_supported: Vec<String>,
    token_endpoint_auth_methods_supported: Vec<String>,
    grant_types_supported: Vec<String>,
    response_types_supported: Vec<String>,
}

impl Discovery {
    fn validate(&self) -> Result<(), OAuthError> {
        let supports =
            |actual: &[String], expected: &str| actual.iter().any(|value| value == expected);
        if self.issuer != OAUTH_ISSUER
            || self.authorization_endpoint != AUTHORIZATION_ENDPOINT
            || self.token_endpoint != TOKEN_ENDPOINT
            || self
                .revocation_endpoint
                .as_deref()
                .is_some_and(|url| url != REVOCATION_ENDPOINT)
            || !supports(&self.scopes_supported, "api:access")
            || !supports(&self.scopes_supported, "offline_access")
            || !supports(&self.code_challenge_methods_supported, "S256")
            || !supports(&self.token_endpoint_auth_methods_supported, "none")
            || !supports(&self.grant_types_supported, "authorization_code")
            || !supports(&self.grant_types_supported, "refresh_token")
            || !supports(&self.response_types_supported, "code")
        {
            return Err(OAuthError::InvalidDiscovery);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    token_type: String,
    expires_in: f64,
    scope: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredTokens {
    access_token: String,
    refresh_token: Option<String>,
    expires_at: f64,
    #[serde(rename = "clientID")]
    client_id: String,
    scope: String,
    refresh_after: Option<f64>,
}

impl Drop for StoredTokens {
    fn drop(&mut self) {
        self.access_token.zeroize();
        self.refresh_token.zeroize();
    }
}

impl StoredTokens {
    fn from_response(
        data: &[u8],
        client_id: &str,
        previous_scope: &str,
        previous_refresh: Option<&str>,
    ) -> Result<Self, OAuthError> {
        let response: TokenResponse =
            serde_json::from_slice(data).map_err(|_| OAuthError::MalformedResponse)?;
        if !response.token_type.eq_ignore_ascii_case("bearer")
            || !(0.0 < response.expires_in && response.expires_in <= 31_536_000.0)
        {
            return Err(OAuthError::MalformedResponse);
        }
        let expires_at = current_time() + response.expires_in;
        Self {
            access_token: response.access_token,
            refresh_token: response
                .refresh_token
                .or_else(|| previous_refresh.map(str::to_owned)),
            expires_at,
            client_id: client_id.to_string(),
            scope: response.scope.unwrap_or_else(|| previous_scope.to_string()),
            refresh_after: Some(expires_at - f64::min(60.0, response.expires_in * 0.1)),
        }
        .validated()
    }

    fn validated(self) -> Result<Self, OAuthError> {
        if !is_opaque(&self.access_token, 32_768)
            || self
                .refresh_token
                .as_deref()
                .is_some_and(|token| !is_opaque(token, 32_768))
            || !is_opaque(&self.client_id, 256)
            || !self.expires_at.is_finite()
            || self
                .refresh_after
                .is_some_and(|time| !time.is_finite() || time > self.expires_at)
            || self.scope.len() > 2_048
        {
            return Err(OAuthError::MalformedResponse);
        }
        if !self.scope.split(' ').any(|scope| scope == "api:access") {
            return Err(OAuthError::ScopeUnavailable);
        }
        Ok(self)
    }
}

fn current_time() -> f64 {
    chrono::Utc::now().timestamp_millis() as f64 / 1_000.0 - SWIFT_DATE_EPOCH
}

struct Transport {
    client: reqwest::Client,
    discovery_endpoint: String,
    token_endpoint: String,
    revocation_endpoint: String,
}

impl Transport {
    fn new() -> Result<Self, OAuthError> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            // The application owns code exchange and refresh-token rotation.
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(20))
            .read_timeout(Duration::from_secs(20))
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| OAuthError::Unavailable)?;
        Ok(Self {
            client,
            discovery_endpoint: DISCOVERY_ENDPOINT.into(),
            token_endpoint: TOKEN_ENDPOINT.into(),
            revocation_endpoint: REVOCATION_ENDPOINT.into(),
        })
    }

    async fn discover(&self) -> Result<ResponseBytes, OAuthError> {
        self.send(self.client.get(&self.discovery_endpoint)).await
    }

    async fn token(&self, fields: &[(&str, &str)]) -> Result<ResponseBytes, OAuthError> {
        self.send(self.form(&self.token_endpoint, fields)).await
    }

    async fn revoke(&self, fields: &[(&str, &str)]) -> Result<ResponseBytes, OAuthError> {
        self.send(self.form(&self.revocation_endpoint, fields))
            .await
    }

    fn form(&self, endpoint: &str, fields: &[(&str, &str)]) -> reqwest::RequestBuilder {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(fields.iter().copied())
            .finish();
        self.client
            .post(endpoint)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body)
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> Result<ResponseBytes, OAuthError> {
        fn network(error: reqwest::Error) -> OAuthError {
            if error.is_timeout() {
                OAuthError::TimedOut
            } else {
                OAuthError::Unavailable
            }
        }
        let mut response = request
            .header("Accept", "application/json")
            .header("Cache-Control", "no-store")
            .send()
            .await
            .map_err(network)?;
        let status = response.status();
        if status.is_redirection() {
            return Err(OAuthError::Unavailable);
        }
        let data = crate::http::bounded_body(
            &mut response,
            MAX_RESPONSE_BYTES,
            OAuthError::MalformedResponse,
            network,
        )
        .await?;
        if status.is_success() {
            return Ok(data);
        }
        #[derive(Deserialize)]
        struct Rejection {
            error: String,
        }
        let failure = serde_json::from_slice::<Rejection>(&data).ok();
        Err(
            match failure.as_ref().map(|failure| failure.error.as_str()) {
                Some("invalid_grant") => OAuthError::Expired,
                Some("invalid_scope") => OAuthError::ScopeUnavailable,
                Some("access_denied") => OAuthError::Denied,
                _ if matches!(status.as_u16(), 400 | 401 | 403) => OAuthError::ClientRejected,
                _ => OAuthError::Unavailable,
            },
        )
    }
}

trait TokenStore: Send + Sync {
    fn load(&self) -> Result<Option<StoredTokens>, OAuthError>;
    fn save(&self, tokens: &StoredTokens) -> Result<(), OAuthError>;
    fn delete(&self) -> Result<(), OAuthError>;
}

#[cfg(target_os = "macos")]
type Vault = crate::macos_keychain::KeychainCredentialStore;
#[cfg(target_os = "windows")]
type Vault = crate::windows_credman::WindowsCredentialStore;

#[cfg(any(target_os = "macos", target_os = "windows"))]
impl TokenStore for Vault {
    fn load(&self) -> Result<Option<StoredTokens>, OAuthError> {
        let data = self
            .load_data(MAX_RESPONSE_BYTES)
            .map_err(|_| OAuthError::CredentialStore)?;
        data.map(|data| {
            serde_json::from_slice::<StoredTokens>(&Zeroizing::new(data))
                .map_err(|_| OAuthError::MalformedResponse)?
                .validated()
        })
        .transpose()
    }

    fn save(&self, tokens: &StoredTokens) -> Result<(), OAuthError> {
        let data =
            Zeroizing::new(serde_json::to_vec(tokens).map_err(|_| OAuthError::MalformedResponse)?);
        if data.len() > MAX_RESPONSE_BYTES {
            return Err(OAuthError::MalformedResponse);
        }
        self.save_data(&data)
            .map_err(|_| OAuthError::CredentialStore)
    }

    fn delete(&self) -> Result<(), OAuthError> {
        self.delete_data().map_err(|_| OAuthError::CredentialStore)
    }
}

fn platform_token_store() -> Result<Arc<dyn TokenStore>, OAuthError> {
    #[cfg(target_os = "macos")]
    {
        Ok(Arc::new(Vault::subscription()))
    }
    #[cfg(target_os = "windows")]
    {
        Ok(Arc::new(Vault::new("Freely/subscription/oauth-tokens")))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Err(OAuthError::CredentialStore)
    }
}

#[cfg(test)]
mod tests;
