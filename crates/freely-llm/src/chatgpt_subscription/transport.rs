//! Fixed authority endpoints, discovery checks and bounded HTTP replies.

use super::{
    ChatGptAuthError, ChatGptRegistration, ChatGptSubscriptionClient, API, ISSUER, MAX_AUTH_BYTES,
};
use reqwest::{Client, RequestBuilder, StatusCode};
use serde::Deserialize;
use std::time::Duration;
use url::{form_urlencoded, Url};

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
    pub(super) fn with_test_origin(origin: &str) -> Self {
        Self::with_endpoints(Endpoints::new(origin, origin), false)
            .expect("local authority fixture")
    }

    pub(super) async fn revoke_renewal_token(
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

    pub(super) async fn identity_keys(
        &self,
    ) -> Result<crate::http::ResponseBytes, ChatGptAuthError> {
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

    pub(super) async fn check_discovery(&self) -> Result<(), ChatGptAuthError> {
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

pub(super) struct Endpoints {
    pub(super) authorization: Url,
    pub(super) token: Url,
    discovery: Url,
    jwks: Url,
    revoke: Url,
    pub(super) catalog: Url,
    pub(super) responses: Url,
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

pub(super) struct Reply {
    pub(super) status: StatusCode,
    is_json: bool,
    pub(super) bytes: crate::http::ResponseBytes,
}

impl Reply {
    pub(super) fn json<T: serde::de::DeserializeOwned>(
        self,
        invalid: ChatGptAuthError,
    ) -> Result<T, ChatGptAuthError> {
        if self.status != StatusCode::OK || !self.is_json {
            return Err(invalid);
        }
        serde_json::from_slice(&self.bytes).map_err(|_| invalid)
    }
}

pub(super) async fn receive(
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
    let is_json = crate::http::has_content_type(&response, "application/json");
    let bytes = crate::http::bounded_body(&mut response, cap, invalid, connection_error).await?;
    Ok(Reply {
        status,
        is_json,
        bytes,
    })
}

pub(super) fn post_form(client: &Client, target: Url, pairs: &[(&str, &str)]) -> RequestBuilder {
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

pub(super) fn token_error(status: StatusCode, bytes: &[u8]) -> ChatGptAuthError {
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
