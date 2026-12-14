use base64::Engine as _;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use url::Url;

pub const OAUTH_REDIRECT_URI: &str = "freely://oauth/callback";
pub const OAUTH_ISSUER: &str = "https://auth.x.ai";
pub(crate) const AUTHORIZATION_ENDPOINT: &str = "https://auth.x.ai/oauth2/authorize";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionClientConfiguration {
    #[serde(rename = "clientID", alias = "clientId")]
    pub client_id: String,
    #[serde(rename = "redirectURI", alias = "redirectUri")]
    pub redirect_uri: String,
}

impl Default for SubscriptionClientConfiguration {
    fn default() -> Self {
        Self {
            client_id: String::new(),
            redirect_uri: OAUTH_REDIRECT_URI.to_string(),
        }
    }
}

impl SubscriptionClientConfiguration {
    pub fn is_configured(&self) -> bool {
        !self.client_id.trim().is_empty()
    }

    pub fn validate(&self) -> Result<(), OAuthError> {
        if !self.is_configured() {
            return Err(OAuthError::RegistrationRequired);
        }
        if self.client_id.len() > 256
            || !self
                .client_id
                .chars()
                .all(|c| c.is_ascii() && (c.is_ascii_alphanumeric() || "-._".contains(c)))
            || self.redirect_uri != OAUTH_REDIRECT_URI
        {
            return Err(OAuthError::InvalidConfiguration);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum OAuthError {
    #[error("Native OAuth requires a registered Freely client ID.")]
    RegistrationRequired,
    #[error("Invalid OAuth client configuration.")]
    InvalidConfiguration,
    #[error("Invalid OAuth discovery metadata.")]
    InvalidDiscovery,
    #[error("Invalid OAuth callback or state mismatch.")]
    InvalidCallback,
    #[error("OAuth authorization was denied.")]
    Denied,
    #[error("Malformed OAuth token response.")]
    MalformedResponse,
    #[error("OAuth session expired.")]
    Expired,
    #[error(
        "The xAI authentication service could not be reached. Check the connection and try again."
    )]
    Unavailable,
    #[error("xAI rejected the registered Freely OAuth client.")]
    ClientRejected,
    #[error("This client registration does not grant inference access.")]
    ScopeUnavailable,
    #[error("Connect your Grok subscription to use this connection.")]
    Disconnected,
    #[error("Subscription sign-in timed out. Start sign-in again when ready.")]
    TimedOut,
    #[error("Unable to read or save the local subscription credential.")]
    CredentialStore,
    #[error(
        "Unable to remove local subscription credentials. Unlock the credential vault and retry."
    )]
    LocalDeletionFailed,
    #[error("Local sign-in was cleared. Check connected applications in your xAI account to confirm server-side revocation.")]
    RevocationUnconfirmed,
    #[error("Subscription operation cancelled.")]
    Cancelled,
}

/// RFC 7636 S256 PKCE verifier & challenge pair.
#[derive(Clone)]
pub struct PkceChallenge {
    pub verifier: String,
    pub challenge: String,
    pub state: String,
}

impl PkceChallenge {
    pub fn generate() -> Self {
        let mut verifier_bytes = [0u8; 32];
        let mut state_bytes = [0u8; 24];
        let mut rng = rand::rng();
        rng.fill_bytes(&mut verifier_bytes);
        rng.fill_bytes(&mut state_bytes);
        let verifier = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(verifier_bytes);
        let state = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(state_bytes);
        let digest = Sha256::digest(verifier.as_bytes());
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest);
        Self {
            verifier,
            challenge,
            state,
        }
    }

    pub fn build_authorize_url(
        &self,
        authorization_endpoint: &str,
        config: &SubscriptionClientConfiguration,
    ) -> Result<Url, OAuthError> {
        config.validate()?;
        if authorization_endpoint != AUTHORIZATION_ENDPOINT {
            return Err(OAuthError::InvalidDiscovery);
        }
        let mut url =
            Url::parse(authorization_endpoint).map_err(|_| OAuthError::InvalidDiscovery)?;
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &config.client_id)
            .append_pair("redirect_uri", &config.redirect_uri)
            .append_pair("scope", "api:access offline_access")
            .append_pair("state", &self.state)
            .append_pair("code_challenge", &self.challenge)
            .append_pair("code_challenge_method", "S256");
        Ok(url)
    }

    pub fn validate_callback(&self, callback_url: &str) -> Result<String, OAuthError> {
        if callback_url.len() > 8_192 {
            return Err(OAuthError::InvalidCallback);
        }
        let url = Url::parse(callback_url).map_err(|_| OAuthError::InvalidCallback)?;
        if url.scheme() != "freely"
            || url.host_str() != Some("oauth")
            || url.path() != "/callback"
            || !callback_url.starts_with("freely://oauth/callback?")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.port().is_some()
            || url.fragment().is_some()
        {
            return Err(OAuthError::InvalidCallback);
        }
        let mut code = None;
        let mut state = None;
        let mut error = None;
        let mut issuer = None;
        let mut error_description = None;
        let mut error_uri = None;
        for (index, (key, value)) in url.query_pairs().enumerate() {
            if index >= 16 {
                return Err(OAuthError::InvalidCallback);
            }
            let target = match key.as_ref() {
                "code" => &mut code,
                "state" => &mut state,
                "error" => &mut error,
                "iss" => &mut issuer,
                "error_description" => &mut error_description,
                "error_uri" => &mut error_uri,
                _ => continue,
            };
            if target.replace(value).is_some() {
                return Err(OAuthError::InvalidCallback);
            }
        }
        if state.as_deref() != Some(self.state.as_str())
            || issuer.as_deref().is_some_and(|value| value != OAUTH_ISSUER)
        {
            return Err(OAuthError::InvalidCallback);
        }
        if let Some(error) = error {
            return Err(match error.as_ref() {
                _ if code.is_some() || error.is_empty() => OAuthError::InvalidCallback,
                "invalid_client" | "unauthorized_client" => OAuthError::ClientRejected,
                "invalid_scope" => OAuthError::ScopeUnavailable,
                _ => OAuthError::Denied,
            });
        }
        code.filter(|value| is_opaque(value, 4_096))
            .map(|value| value.into_owned())
            .ok_or(OAuthError::InvalidCallback)
    }
}

pub(crate) fn is_opaque(value: &str, max_bytes: usize) -> bool {
    !value.is_empty()
        && value.len() <= max_bytes
        && value.bytes().all(|byte| (b'!'..=b'~').contains(&byte))
}
