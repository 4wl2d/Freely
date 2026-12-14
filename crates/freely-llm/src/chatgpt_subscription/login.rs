//! One browser attempt owns the listener, proof key and nonce. An issued
//! client ID can outlive an expired code without reusing its verifier.

use super::transport::{post_form, receive, token_error};
use super::{
    identity, loopback::Loopback, now_unix, parse_scopes, valid_chatgpt_host_id, valid_client_id,
    valid_subject, validate_token_response, ChatGptAuthError, ChatGptIssuedClient,
    ChatGptRegistration, ChatGptSignedInAccount, ChatGptSubscriptionClient, MAX_AUTH_BYTES,
    RESOURCE,
};
use crate::oauth::PkceChallenge;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use reqwest::StatusCode;
use serde::Deserialize;
use std::time::Duration;
use url::Url;
use uuid::Uuid;

const DYNAMIC_CLIENT: &str = "dynamic_agent_client";
const AUTH_SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);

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

impl ChatGptSubscriptionClient {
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
