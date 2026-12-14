//! Shared loopback authority, browser and model fixtures. The submodules
//! exercise browser login, approved plan inference and durable vault recovery.

mod inference;
mod login;
mod vault;

use super::{
    identity::fixtures::signer, now_unix, ChatGptAuthError, ChatGptIssuedClient,
    ChatGptLoginAttempt, ChatGptModel, ChatGptPlanError, ChatGptPlanSignOut, ChatGptPlanStateError,
    ChatGptPlanVault, ChatGptPlanVaultError, ChatGptRegistration, ChatGptSignedInAccount,
    ChatGptStoredPlan, ChatGptSubscriptionClient,
};
use crate::http::fixture::Request;
use crate::{LlmError, LlmEvent, LlmEventStream, LlmProviding, LlmRequest, SharedRequestBudget};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    future::Future,
    io::ErrorKind,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use url::{form_urlencoded, Url};
use uuid::Uuid;

const ISSUER: &str = "https://auth.openai.com";
const RESOURCE: &str = "https://api.openai.com/v1";
const SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const AUTHORIZATION: &str = "/api/accounts/authorize";
const DISCOVERY: &str = "/.well-known/openid-configuration";
const TOKEN: &str = "/api/accounts/oauth/token";
const KEYS: &str = "/.well-known/jwks.json";
const REVOCATION: &str = "/api/accounts/oauth/revoke";
const MODELS: &str = "/v1/models";
const CLIENT_ID: &str = "oaiapp_fixture-issued";
const CODE: &str = "fixture-code+&=Z";
const SUBJECT: &str = "fixture-account";
const ACCESS: &str = "fixture-plan-access";
const REFRESH: &str = "fixture-renewal-token";

async fn within(test: impl Future<Output = ()>) {
    tokio::time::timeout(Duration::from_secs(10), test)
        .await
        .expect("ChatGPT subscription fixture timed out");
}

async fn authority() -> (TcpListener, String, ChatGptSubscriptionClient) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let client = ChatGptSubscriptionClient::with_test_origin(&origin);
    (listener, origin, client)
}

struct Browser {
    redirect: Url,
    state: String,
    nonce: String,
    challenge: String,
}

impl Browser {
    fn for_attempt(
        attempt: &ChatGptLoginAttempt,
        origin: &str,
        host_id: Uuid,
        existing_registration: bool,
    ) -> Self {
        let url = attempt.authorization_url();
        assert_eq!(url.origin(), Url::parse(origin).unwrap().origin());
        assert_eq!(url.path(), AUTHORIZATION);
        let auth: HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(
            auth["client_id"],
            if existing_registration {
                CLIENT_ID
            } else {
                "dynamic_agent_client"
            }
        );
        assert_eq!(auth["ext_agent_host_id"], format!("urn:uuid:{host_id}"));
        assert_eq!(auth["response_type"], "code");
        assert_eq!(auth["resource"], RESOURCE);
        assert_eq!(auth["scope"], SCOPES);
        assert_eq!(auth["code_challenge_method"], "S256");
        assert_eq!(
            auth.get("agent_name_hint").map(String::as_str),
            (!existing_registration).then_some("Freely")
        );
        assert!(!auth.contains_key("code_verifier"));
        let redirect = Url::parse(&auth["redirect_uri"]).unwrap();
        assert_eq!(redirect.scheme(), "http");
        assert_eq!(redirect.host_str(), Some("127.0.0.1"));
        assert_eq!(redirect.path(), "/auth/callback");
        assert_ne!(auth["state"], auth["nonce"]);
        assert!(URL_SAFE_NO_PAD.decode(&auth["state"]).unwrap().len() >= 24);
        assert_eq!(URL_SAFE_NO_PAD.decode(&auth["nonce"]).unwrap().len(), 32);
        assert_eq!(
            URL_SAFE_NO_PAD
                .decode(&auth["code_challenge"])
                .unwrap()
                .len(),
            32,
        );
        Self {
            redirect,
            state: auth["state"].clone(),
            nonce: auth["nonce"].clone(),
            challenge: auth["code_challenge"].clone(),
        }
    }

    fn address(&self) -> String {
        format!("127.0.0.1:{}", self.redirect.port().unwrap())
    }

    async fn reply(&self, parameters: &[(&str, &str)]) {
        let mut callback = self.redirect.clone();
        callback
            .query_pairs_mut()
            .append_pair("state", &self.state)
            .append_pair("iss", ISSUER)
            .extend_pairs(parameters.iter().copied());
        let address = self.address();
        let request = format!(
            "GET {}?{} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n",
            callback.path(),
            callback.query().unwrap()
        );
        let mut socket = TcpStream::connect(&address).await.unwrap();
        socket.write_all(request.as_bytes()).await.unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).await.unwrap();
        assert!(response.starts_with("HTTP/1.1 200 OK"));
        assert!(!response.contains(&self.state) && !response.contains(CODE));
    }
}

struct HttpRequest {
    socket: TcpStream,
    method_path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl HttpRequest {
    async fn accept(listener: &TcpListener, expected: &str) -> Self {
        let request = Request::read(listener, 16_384).await;
        assert_eq!(request.line, format!("{expected} HTTP/1.1"));
        assert_eq!(request.headers["cache-control"], "no-store");
        Self {
            socket: request.socket,
            method_path: request.line,
            headers: request.headers,
            body: request.body,
        }
    }

    fn assert_form(&self, fields: &[(&str, &str)]) {
        assert_eq!(
            self.headers["content-type"],
            "application/x-www-form-urlencoded"
        );
        assert!(!self.headers.contains_key("authorization"));
        let decoded: Vec<_> = form_urlencoded::parse(&self.body).collect();
        assert_eq!(decoded.len(), fields.len());
        for (key, value) in fields {
            assert!(
                decoded
                    .iter()
                    .any(|(candidate, content)| candidate.as_ref() == *key
                        && content.as_ref() == *value),
                "unexpected fields in {}: {decoded:?}",
                self.method_path
            );
        }
    }

    async fn json(self, payload: Value) {
        self.send("200 OK", "application/json", payload.to_string().as_bytes())
            .await;
    }

    async fn send(self, status: &str, content_type: &str, body: &[u8]) {
        self.send_with_length(status, content_type, body, body.len())
            .await;
    }

    async fn send_with_length(
        mut self,
        status: &str,
        content_type: &str,
        body: &[u8],
        length: usize,
    ) -> TcpStream {
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n",
        );
        self.socket.write_all(response.as_bytes()).await.unwrap();
        self.socket.write_all(body).await.unwrap();
        self.socket
    }
}

fn discovery(origin: &str) -> Value {
    json!({
        "issuer": ISSUER,
        "authorization_endpoint": format!("{origin}{AUTHORIZATION}"),
        "token_endpoint": format!("{origin}{TOKEN}"),
        "jwks_uri": format!("{origin}{KEYS}"),
        "revocation_endpoint": format!("{origin}{REVOCATION}"),
        "code_challenge_methods_supported": ["S256"],
        "id_token_signing_alg_values_supported": ["RS256"],
    })
}

async fn send_discovery(listener: &TcpListener, origin: &str) {
    let request = HttpRequest::accept(listener, &format!("GET {DISCOVERY}")).await;
    assert!(!request.headers.contains_key("authorization"));
    request.json(discovery(origin)).await;
}

async fn serve_login(
    listener: &TcpListener,
    origin: &str,
    browser: &Browser,
    scope: Option<&str>,
    subject: &str,
) {
    send_discovery(listener, origin).await;
    let exchange = HttpRequest::accept(listener, &format!("POST {TOKEN}")).await;
    let verifier = form_urlencoded::parse(&exchange.body)
        .find_map(|(name, value)| (name == "code_verifier").then(|| value.into_owned()))
        .expect("PKCE verifier");
    assert_eq!(URL_SAFE_NO_PAD.decode(&verifier).unwrap().len(), 32);
    assert_eq!(
        URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())),
        browser.challenge,
    );
    exchange.assert_form(&[
        ("grant_type", "authorization_code"),
        ("client_id", CLIENT_ID),
        ("code", CODE),
        ("code_verifier", &verifier),
        ("redirect_uri", browser.redirect.as_str()),
        ("resource", RESOURCE),
    ]);
    let mut grant = json!({
        "token_type": "Bearer",
        "access_token": ACCESS,
        "refresh_token": REFRESH,
        "id_token": signer().token(CLIENT_ID, &browser.nonce, subject, now_unix().unwrap()),
        "expires_in": 3600,
    });
    if let Some(scope) = scope {
        grant["scope"] = json!(scope);
    }
    exchange.json(grant).await;
    let jwks = HttpRequest::accept(listener, &format!("GET {KEYS}")).await;
    assert!(!jwks.headers.contains_key("authorization"));
    jwks.send("200 OK", "application/json", &signer().jwks())
        .await;
}

async fn finish_login(
    client: &ChatGptSubscriptionClient,
    attempt: ChatGptLoginAttempt,
    browser: &Browser,
    issue_client: bool,
) -> Result<ChatGptSignedInAccount, ChatGptAuthError> {
    let mut callback = vec![("code", CODE), ("scope", SCOPES)];
    if issue_client {
        callback.push(("client_id", CLIENT_ID));
    }
    let (result, ()) = tokio::join!(client.complete(attempt), browser.reply(&callback));
    result
}

const PLAN_SLUG: &str = "plan:Model-Cafe\u{301}-v1";
const HIDDEN_PLAN_SLUG: &str = "plan:Model-Café-v1";
const PLAN_INSTRUCTIONS: &str = "Answer in one sentence.";
const PLAN_CONTEXT: &str = "Текст текущей встречи";
const PLAN_ANSWER: &str = "Ответ по плану";
const PLAN_DELTA: &[u8] = "event: response.output_text.delta\r\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"Ответ по плану\",\"sequence_number\":1}\r\n\r\n".as_bytes();
const PLAN_COMPLETE: &[u8] = b"event: response.completed\ndata: {\"type\":\"response.completed\",\"sequence_number\":2,\"response\":{\"status\":\"completed\"}}\n\n";

fn plan_request() -> LlmRequest {
    LlmRequest::new(PLAN_INSTRUCTIONS, PLAN_CONTEXT, 50, "fixture-session")
}

async fn serve_plan_catalog(listener: &TcpListener) {
    let request = HttpRequest::accept(listener, "GET /v1/models").await;
    assert_eq!(request.headers["authorization"], format!("Bearer {ACCESS}"));
    request
        .json(json!({
            "models": [
                {"slug": PLAN_SLUG, "display_name": "Модель", "visibility": "list"},
                {"slug": HIDDEN_PLAN_SLUG, "display_name": "Скрытая", "visibility": "hidden"},
            ],
        }))
        .await;
}
