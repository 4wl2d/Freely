use super::{
    identity::fixtures::signer, now_unix, ChatGptAuthError, ChatGptIssuedClient,
    ChatGptLoginAttempt, ChatGptModel, ChatGptPlanError, ChatGptPlanSignOut, ChatGptPlanStateError,
    ChatGptPlanVault, ChatGptPlanVaultError, ChatGptRegistration, ChatGptSignedInAccount,
    ChatGptStoredPlan, ChatGptSubscriptionClient,
};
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

#[test]
fn restores_registration_locators_without_normalizing_opaque_identifiers() {
    let host = Uuid::parse_str("12345678-1234-4234-8234-123456789abc").unwrap();
    let client_id = "oaiapp_Fixture+%/=:Z";
    let subject = "Subject+%/=:Z";

    let pending = ChatGptIssuedClient::restore(host, client_id).unwrap();
    assert_eq!(pending.host_id(), host);
    assert_eq!(pending.client_id().as_bytes(), client_id.as_bytes());

    let registration = ChatGptRegistration::restore(host, client_id, subject).unwrap();
    assert_eq!(registration.host_id(), host);
    assert_eq!(registration.client_id().as_bytes(), client_id.as_bytes());
    assert_eq!(registration.subject().as_bytes(), subject.as_bytes());

    let maximum = "a".repeat(1_024);
    assert!(ChatGptRegistration::restore(host, maximum.as_str(), maximum.as_str()).is_ok());
}

#[test]
fn registration_locators_reject_invalid_host_client_and_subject() {
    let host = Uuid::parse_str("12345678-1234-4234-8234-123456789abc").unwrap();
    for invalid in [
        Uuid::nil(),
        Uuid::parse_str("12345678-1234-1234-8234-123456789abc").unwrap(),
        Uuid::parse_str("12345678-1234-4234-0234-123456789abc").unwrap(),
    ] {
        assert!(matches!(
            ChatGptIssuedClient::restore(invalid, CLIENT_ID),
            Err(ChatGptAuthError::InvalidConfiguration)
        ));
        assert!(matches!(
            ChatGptRegistration::restore(invalid, CLIENT_ID, SUBJECT),
            Err(ChatGptAuthError::InvalidConfiguration)
        ));
    }

    let oversized = "a".repeat(1_025);
    for invalid in [
        "",
        " ",
        "part other",
        "\n",
        "\u{7f}",
        "café",
        oversized.as_str(),
    ] {
        assert!(matches!(
            ChatGptIssuedClient::restore(host, invalid),
            Err(ChatGptAuthError::InvalidConfiguration)
        ));
        assert!(matches!(
            ChatGptRegistration::restore(host, invalid, SUBJECT),
            Err(ChatGptAuthError::InvalidConfiguration)
        ));
        assert!(matches!(
            ChatGptRegistration::restore(host, CLIENT_ID, invalid),
            Err(ChatGptAuthError::InvalidConfiguration)
        ));
    }
    assert!(matches!(
        ChatGptIssuedClient::restore(host, "dynamic_agent_client"),
        Err(ChatGptAuthError::InvalidConfiguration)
    ));
    assert!(matches!(
        ChatGptRegistration::restore(host, "dynamic_agent_client", SUBJECT),
        Err(ChatGptAuthError::InvalidConfiguration)
    ));
}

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
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut buffer = [0; 1024];
        loop {
            let length = socket.read(&mut buffer).await.unwrap();
            assert!(length > 0 && request.len() + length <= 16_384);
            request.extend_from_slice(&buffer[..length]);
            let Some(end) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n") else {
                continue;
            };
            let header = std::str::from_utf8(&request[..end]).unwrap();
            let mut lines = header.lines();
            let method_path = lines.next().unwrap().to_owned();
            assert_eq!(method_path, format!("{expected} HTTP/1.1"));
            let headers: HashMap<_, _> = lines
                .map(|line| {
                    let (key, value) = line.split_once(':').unwrap();
                    (key.to_ascii_lowercase(), value.trim().to_owned())
                })
                .collect();
            assert_eq!(headers["cache-control"], "no-store");
            let length = headers
                .get("content-length")
                .map_or(0, |value| value.parse::<usize>().unwrap());
            let start = end + 4;
            if request.len() >= start + length {
                return Self {
                    socket,
                    method_path,
                    headers,
                    body: request[start..start + length].to_vec(),
                };
            }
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

#[tokio::test]
async fn verifies_pkce_identity_and_uses_only_the_explicitly_approved_account_plan() {
    within(async {
        let (listener, origin, client) = authority().await;
        let host_id = Uuid::new_v4();
        let attempt = client.begin(host_id, None).await.unwrap();
        let browser = Browser::for_attempt(&attempt, &origin, host_id, false);
        let server = async {
            serve_login(&listener, &origin, &browser, Some(SCOPES), SUBJECT).await;
            let catalog = HttpRequest::accept(&listener, &format!("GET {MODELS}")).await;
            assert_eq!(catalog.headers["authorization"], format!("Bearer {ACCESS}"));
            catalog
                .json(json!({
                    "models": [
                        {"slug": "hidden-ping", "display_name": "Ping", "visibility": "hidden"},
                        {"slug": "account:Model-V1", "display_name": "Модель плана", "visibility": "list"},
                        {"slug": "internal-route", "display_name": "Internal", "visibility": "private"},
                    ],
                }))
                .await;
            send_discovery(&listener, &origin).await;
            let revoke = HttpRequest::accept(&listener, &format!("POST {REVOCATION}")).await;
            revoke.assert_form(&[
                ("token", REFRESH),
                ("token_type_hint", "refresh_token"),
                ("client_id", CLIENT_ID),
            ]);
            revoke.send("200 OK", "application/json", b"").await;
        };
        let workflow = async {
            let mut account = finish_login(&client, attempt, &browser, true).await.unwrap();
            assert_eq!(account.registration().host_id(), host_id);
            assert_eq!(account.registration().client_id(), CLIENT_ID);
            assert_eq!(account.registration().subject(), SUBJECT);
            assert_eq!(account.display_name(), Some("Тестовый аккаунт"));
            assert_eq!(account.email(), Some("test-account@example.invalid"));
            assert!(account.plan_permission_granted());
            assert_eq!(
                client.models(&account).await,
                Err(ChatGptAuthError::PlanApprovalRequired)
            );
            account.approve_plan_use().unwrap();
            assert_eq!(
                client.models(&account).await.unwrap(),
                [ChatGptModel {
                    slug: "account:Model-V1".into(),
                    display_name: "Модель плана".into(),
                }]
            );
            account.withdraw_plan_approval();
            assert_eq!(
                client.models(&account).await,
                Err(ChatGptAuthError::PlanApprovalRequired)
            );
            client.disconnect(account).await.unwrap();
        };
        tokio::join!(server, workflow);
    })
    .await;
}

#[tokio::test]
async fn browser_callback_scope_does_not_grant_subscription_permission() {
    for scope in [
        None,
        Some("openid resource.invoke"),
        Some("openid chatgpt.tokens.use.direct"),
    ] {
        within(async {
            let (listener, origin, client) = authority().await;
            let host_id = Uuid::new_v4();
            let attempt = client.begin(host_id, None).await.unwrap();
            let browser = Browser::for_attempt(&attempt, &origin, host_id, false);
            let ((), result) = tokio::join!(
                serve_login(&listener, &origin, &browser, scope, SUBJECT),
                finish_login(&client, attempt, &browser, true),
            );
            let mut account = result.unwrap();
            assert!(!account.plan_permission_granted());
            assert_eq!(
                account.approve_plan_use(),
                Err(ChatGptAuthError::PlanPermissionMissing)
            );
            assert_eq!(
                client.models(&account).await,
                Err(ChatGptAuthError::PlanPermissionMissing)
            );
        })
        .await;
    }
}

#[tokio::test]
async fn reauthorization_requires_the_same_signed_account_subject() {
    within(async {
        let (listener, origin, client) = authority().await;
        let host_id = Uuid::new_v4();
        let previous = ChatGptRegistration {
            host_id,
            client_id: CLIENT_ID.into(),
            subject: SUBJECT.into(),
        };
        let attempt = client.begin(host_id, Some(&previous)).await.unwrap();
        let browser = Browser::for_attempt(&attempt, &origin, host_id, true);
        let ((), result) = tokio::join!(
            serve_login(&listener, &origin, &browser, Some(SCOPES), "other-account"),
            finish_login(&client, attempt, &browser, false),
        );
        assert!(matches!(result, Err(ChatGptAuthError::InvalidIdentity)));
    })
    .await;
}

#[tokio::test]
async fn a_browser_denial_closes_the_callback_before_any_authority_request() {
    within(async {
        let (listener, origin, client) = authority().await;
        let host_id = Uuid::new_v4();
        let attempt = client.begin(host_id, None).await.unwrap();
        let browser = Browser::for_attempt(&attempt, &origin, host_id, false);
        let (result, ()) = tokio::join!(
            client.complete(attempt),
            browser.reply(&[
                ("error", "access_denied"),
                ("error_description", "synthetic")
            ]),
        );
        assert!(matches!(result, Err(ChatGptAuthError::Denied)));
        assert!(TcpStream::connect(browser.address()).await.is_err());
        assert!(
            tokio::time::timeout(Duration::from_millis(100), listener.accept())
                .await
                .is_err()
        );
    })
    .await;
}

#[tokio::test]
async fn rejects_changed_discovery_endpoint_before_sending_the_code() {
    within(async {
        let (listener, origin, client) = authority().await;
        let substitute = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut changed = discovery(&origin);
        changed["token_endpoint"] = json!(format!(
            "http://{}{TOKEN}",
            substitute.local_addr().unwrap()
        ));
        let host_id = Uuid::new_v4();
        let attempt = client.begin(host_id, None).await.unwrap();
        let browser = Browser::for_attempt(&attempt, &origin, host_id, false);
        let server = async {
            HttpRequest::accept(&listener, &format!("GET {DISCOVERY}"))
                .await
                .json(changed)
                .await;
        };
        let ((), result) = tokio::join!(server, finish_login(&client, attempt, &browser, true));
        assert!(matches!(result, Err(ChatGptAuthError::InvalidDiscovery)));
        assert!(
            tokio::time::timeout(Duration::from_millis(100), substitute.accept())
                .await
                .is_err()
        );
    })
    .await;
}

#[tokio::test]
async fn retries_an_expired_code_with_the_issued_client_and_fresh_pkce() {
    within(async {
        let (listener, origin, client) = authority().await;
        let host_id = Uuid::new_v4();
        let attempt = client.begin(host_id, None).await.unwrap();
        let browser = Browser::for_attempt(&attempt, &origin, host_id, false);
        let (pending, ()) = tokio::join!(
            attempt.receive(),
            browser.reply(&[("code", CODE), ("client_id", CLIENT_ID)]),
        );
        let pending = pending.unwrap();
        let issued = pending.issued_client().unwrap().clone();
        assert_eq!(issued.client_id(), CLIENT_ID);
        let expired_exchange = async {
            send_discovery(&listener, &origin).await;
            HttpRequest::accept(&listener, &format!("POST {TOKEN}"))
                .await
                .send(
                    "400 Bad Request",
                    "application/json",
                    br#"{"error":"invalid_grant"}"#,
                )
                .await;
        };
        let ((), result) = tokio::join!(expired_exchange, client.exchange(pending));
        assert!(matches!(result, Err(ChatGptAuthError::InvalidGrant)));

        let attempt = client.begin_issued_client(&issued).await.unwrap();
        let next_browser = Browser::for_attempt(&attempt, &origin, host_id, true);
        assert_ne!(next_browser.state, browser.state);
        assert_ne!(next_browser.nonce, browser.nonce);
        assert_ne!(next_browser.challenge, browser.challenge);
    })
    .await;
}

#[tokio::test]
async fn dropping_or_aborting_sign_in_releases_its_loopback_listener() {
    within(async {
        let (_listener, origin, client) = authority().await;
        let host_id = Uuid::new_v4();

        let attempt = client.begin(host_id, None).await.unwrap();
        let browser = Browser::for_attempt(&attempt, &origin, host_id, false);
        drop(attempt);
        assert!(TcpStream::connect(browser.address()).await.is_err());

        let attempt = client.begin(host_id, None).await.unwrap();
        let browser = Browser::for_attempt(&attempt, &origin, host_id, false);
        let active = tokio::spawn(async move { client.complete(attempt).await });
        let mut browser_socket = TcpStream::connect(browser.address()).await.unwrap();
        browser_socket
            .write_all(b"GET /auth/callback?state=")
            .await
            .unwrap();
        active.abort();
        assert!(matches!(active.await, Err(error) if error.is_cancelled()));
        assert!(TcpStream::connect(browser.address()).await.is_err());
    })
    .await;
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

async fn accept_plan_response_request(listener: &TcpListener) -> HttpRequest {
    let request = HttpRequest::accept(listener, "POST /v1/responses").await;
    assert_eq!(request.headers["authorization"], format!("Bearer {ACCESS}"));
    assert_eq!(request.headers["content-type"], "application/json");
    assert_eq!(request.headers["accept"], "text/event-stream");
    let body: Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(
        body["model"].as_str().unwrap().as_bytes(),
        PLAN_SLUG.as_bytes()
    );
    assert_eq!(
        body,
        json!({
            "model": PLAN_SLUG,
            "instructions": PLAN_INSTRUCTIONS,
            "input": [{
                "role": "user",
                "content": [{"type": "input_text", "text": PLAN_CONTEXT}],
            }],
            "store": false,
            "stream": true,
        }),
    );
    request
}

async fn serve_complete_plan_response(listener: &TcpListener) {
    let body = [PLAN_DELTA, PLAN_COMPLETE].concat();
    accept_plan_response_request(listener)
        .await
        .send("200 OK", "text/event-stream", &body)
        .await;
}

async fn serve_plan_response_until_cancelled(listener: &TcpListener) {
    let mut socket = accept_plan_response_request(listener)
        .await
        .send_with_length(
            "200 OK",
            "text/event-stream",
            PLAN_DELTA,
            PLAN_DELTA.len() + PLAN_COMPLETE.len(),
        )
        .await;
    match socket.read(&mut [0; 1]).await {
        Ok(0) => {}
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
            ) => {}
        result => panic!("cancelled ChatGPT plan request retained its transport: {result:?}"),
    }
}

async fn expect_plan_text(stream: &mut LlmEventStream) {
    assert_eq!(
        stream.recv().await,
        Some(Ok(LlmEvent::TextDelta(PLAN_ANSWER.into())))
    );
}

async fn expect_plan_answer(mut stream: LlmEventStream) {
    expect_plan_text(&mut stream).await;
    assert_eq!(stream.recv().await, Some(Ok(LlmEvent::Completed)));
    assert_eq!(stream.recv().await, None);
}

#[tokio::test]
async fn plan_inference_requires_current_catalog_and_sends_only_the_plan_payload() {
    within(async {
        let (listener, origin, client) = authority().await;
        let host_id = Uuid::new_v4();
        let attempt = client.begin(host_id, None).await.unwrap();
        let browser = Browser::for_attempt(&attempt, &origin, host_id, false);
        let server = async {
            serve_login(&listener, &origin, &browser, Some(SCOPES), SUBJECT).await;
            serve_plan_catalog(&listener).await;
            serve_complete_plan_response(&listener).await;
            accept_plan_response_request(&listener)
                .await
                .send("200 OK", "text/event-stream", PLAN_DELTA)
                .await;
        };
        let workflow = async {
            let mut account = finish_login(&client, attempt, &browser, true)
                .await
                .unwrap();
            let budget = Arc::new(SharedRequestBudget::default());
            assert!(matches!(
                client.answer_provider(&account, PLAN_SLUG, budget.clone()),
                Err(ChatGptPlanError::Account(
                    ChatGptAuthError::PlanApprovalRequired
                ))
            ));
            account.approve_plan_use().unwrap();
            assert!(matches!(
                client.answer_provider(&account, PLAN_SLUG, budget.clone()),
                Err(ChatGptPlanError::ModelUnavailable)
            ));

            let models = client.models(&account).await.unwrap();
            assert_eq!(models.len(), 1);
            assert_eq!(models[0].slug.as_bytes(), PLAN_SLUG.as_bytes());
            assert!(matches!(
                client.answer_provider(&account, HIDDEN_PLAN_SLUG, budget.clone()),
                Err(ChatGptPlanError::ModelUnavailable)
            ));
            let provider = client.answer_provider(&account, PLAN_SLUG, budget).unwrap();
            expect_plan_answer(provider.stream(plan_request()).await.unwrap()).await;
            let mut interrupted = provider.stream(plan_request()).await.unwrap();
            expect_plan_text(&mut interrupted).await;
            assert_eq!(
                interrupted.recv().await,
                Some(Err(LlmError::ChatGptPlan(ChatGptPlanError::Interrupted)))
            );
            assert_eq!(interrupted.recv().await, None);

            drop(account);
            assert!(matches!(
                provider.stream(plan_request()).await,
                Err(LlmError::ChatGptPlan(ChatGptPlanError::Account(
                    ChatGptAuthError::PlanApprovalRequired
                )))
            ));
        };
        tokio::join!(server, workflow);
    })
    .await;
}

#[tokio::test]
async fn plan_inference_cancels_transport_and_withdrawal_requires_new_consent_and_catalog() {
    within(async {
        let (listener, origin, client) = authority().await;
        let host_id = Uuid::new_v4();
        let attempt = client.begin(host_id, None).await.unwrap();
        let browser = Browser::for_attempt(&attempt, &origin, host_id, false);
        let server = async {
            serve_login(&listener, &origin, &browser, Some(SCOPES), SUBJECT).await;
            serve_plan_catalog(&listener).await;
            serve_plan_response_until_cancelled(&listener).await;
            serve_complete_plan_response(&listener).await;
            serve_plan_response_until_cancelled(&listener).await;
            serve_plan_catalog(&listener).await;
            serve_complete_plan_response(&listener).await;
        };
        let workflow = async {
            let mut account = finish_login(&client, attempt, &browser, true)
                .await
                .unwrap();
            let budget = Arc::new(SharedRequestBudget::default());
            account.approve_plan_use().unwrap();
            client.models(&account).await.unwrap();
            let provider = client
                .answer_provider(&account, PLAN_SLUG, budget.clone())
                .unwrap();

            let mut active = provider.stream(plan_request()).await.unwrap();
            expect_plan_text(&mut active).await;
            provider.cancel_all().await;
            assert_eq!(active.recv().await, Some(Err(LlmError::Cancelled)));
            assert_eq!(active.recv().await, None);
            expect_plan_answer(provider.stream(plan_request()).await.unwrap()).await;

            let mut active = provider.stream(plan_request()).await.unwrap();
            expect_plan_text(&mut active).await;
            account.withdraw_plan_approval();
            assert_eq!(active.recv().await, Some(Err(LlmError::Cancelled)));
            assert_eq!(active.recv().await, None);
            assert!(matches!(
                provider.stream(plan_request()).await,
                Err(LlmError::ChatGptPlan(ChatGptPlanError::Account(
                    ChatGptAuthError::PlanApprovalRequired
                )))
            ));

            account.approve_plan_use().unwrap();
            assert!(matches!(
                client.answer_provider(&account, PLAN_SLUG, budget.clone()),
                Err(ChatGptPlanError::ModelUnavailable)
            ));
            client.models(&account).await.unwrap();
            let replacement = client.answer_provider(&account, PLAN_SLUG, budget).unwrap();
            expect_plan_answer(replacement.stream(plan_request()).await.unwrap()).await;
        };
        tokio::join!(server, workflow);
    })
    .await;
}

#[tokio::test]
async fn plan_inference_requires_fresh_catalog_for_a_new_grant_of_the_same_account() {
    within(async {
        let (listener, origin, client) = authority().await;
        let host_id = Uuid::new_v4();
        let attempt = client.begin(host_id, None).await.unwrap();
        let browser = Browser::for_attempt(&attempt, &origin, host_id, false);
        let sign_in = async {
            let mut account = finish_login(&client, attempt, &browser, true)
                .await
                .unwrap();
            account.approve_plan_use().unwrap();
            client.models(&account).await.unwrap();
            account
        };
        let initial = async {
            serve_login(&listener, &origin, &browser, Some(SCOPES), SUBJECT).await;
            serve_plan_catalog(&listener).await;
        };
        let ((), previous) = tokio::join!(initial, sign_in);
        let attempt = client
            .begin(host_id, Some(previous.registration()))
            .await
            .unwrap();
        let browser = Browser::for_attempt(&attempt, &origin, host_id, true);
        let sign_in = async {
            let mut account = finish_login(&client, attempt, &browser, false)
                .await
                .unwrap();
            assert_eq!(
                previous.registration().subject(),
                account.registration().subject()
            );
            let budget = Arc::new(SharedRequestBudget::default());
            account.approve_plan_use().unwrap();
            assert!(matches!(
                client.answer_provider(&account, PLAN_SLUG, budget),
                Err(ChatGptPlanError::ModelUnavailable)
            ));
        };
        tokio::join!(
            serve_login(&listener, &origin, &browser, Some(SCOPES), SUBJECT),
            sign_in,
        );
        let provider = client
            .answer_provider(&previous, PLAN_SLUG, Arc::default())
            .unwrap();
        // The local fence is installed before the asynchronous revocation is polled.
        let remote_revocation = client.disconnect(previous);
        assert!(matches!(
            provider.stream(plan_request()).await,
            Err(LlmError::ChatGptPlan(ChatGptPlanError::Account(
                ChatGptAuthError::PlanApprovalRequired
            )))
        ));
        drop(remote_revocation);
    })
    .await;
}

#[tokio::test]
async fn plan_catalog_rejects_a_reflected_bearer_before_publishing_any_models() {
    within(async {
        let (listener, origin, client) = authority().await;
        let host_id = Uuid::new_v4();
        let attempt = client.begin(host_id, None).await.unwrap();
        let browser = Browser::for_attempt(&attempt, &origin, host_id, false);
        let server = async {
            serve_login(&listener, &origin, &browser, Some(SCOPES), SUBJECT).await;
            for (slug, display_name) in [
                (format!("model-{ACCESS}-suffix"), "Visible label".to_owned()),
                (PLAN_SLUG.to_owned(), format!("Visible label ({ACCESS})")),
            ] {
                let request = HttpRequest::accept(&listener, "GET /v1/models").await;
                assert_eq!(request.headers["authorization"], format!("Bearer {ACCESS}"));
                request
                    .json(json!({
                        "models": [
                            {"slug": "safe-model", "display_name": "Safe model", "visibility": "list"},
                            {"slug": slug, "display_name": display_name, "visibility": "list"},
                        ]
                    }))
                    .await;
            }
            serve_plan_catalog(&listener).await;
        };
        let workflow = async {
            let mut account = finish_login(&client, attempt, &browser, true)
                .await
                .unwrap();
            account.approve_plan_use().unwrap();
            for _ in 0..2 {
                assert_eq!(
                    client.models(&account).await,
                    Err(ChatGptAuthError::MalformedCatalog),
                );
                assert!(matches!(
                    client.answer_provider(&account, "safe-model", Arc::default()),
                    Err(ChatGptPlanError::ModelUnavailable),
                ));
            }
            let models = client.models(&account).await.unwrap();
            assert_eq!(models.len(), 1);
            assert_eq!(models[0].slug, PLAN_SLUG);
        };
        tokio::join!(server, workflow);
    })
    .await;
}

const ROTATED_ACCESS: &str = "fixture-rotated-plan-access";
const ROTATED_REFRESH: &str = "fixture-rotated-renewal-token";

#[derive(Default)]
struct VaultContents {
    record: Option<Vec<u8>>,
    fail_next_replace: bool,
}

#[derive(Clone, Default)]
struct MemoryPlanVault(Arc<Mutex<VaultContents>>);

impl MemoryPlanVault {
    fn phase_is(&self, expected: &str) {
        let bytes = self.load().unwrap().expect("durable plan record");
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["state"]["phase"], expected);
    }

    fn fail_next_replace(&self) {
        self.0.lock().unwrap().fail_next_replace = true;
    }
}

impl ChatGptPlanVault for MemoryPlanVault {
    fn load(&self) -> Result<Option<Vec<u8>>, ChatGptPlanVaultError> {
        Ok(self.0.lock().unwrap().record.clone())
    }

    fn replace(&mut self, record: &[u8]) -> Result<(), ChatGptPlanVaultError> {
        let mut state = self.0.lock().unwrap();
        if std::mem::take(&mut state.fail_next_replace) {
            return Err(ChatGptPlanVaultError);
        }
        state.record = Some(record.to_vec());
        Ok(())
    }
}

async fn sign_in_to_vault(
    listener: &TcpListener,
    origin: &str,
    client: &ChatGptSubscriptionClient,
    vault: &MemoryPlanVault,
) -> (ChatGptRegistration, ChatGptStoredPlan) {
    let host_id = Uuid::new_v4();
    let attempt = client.begin(host_id, None).await.unwrap();
    let browser = Browser::for_attempt(&attempt, origin, host_id, false);
    let ((), account) = tokio::join!(
        serve_login(listener, origin, &browser, Some(SCOPES), SUBJECT),
        finish_login(client, attempt, &browser, true),
    );
    let account = account.unwrap();
    let registration = account.registration().clone();
    let mut plan = ChatGptStoredPlan::open(registration.clone(), Box::new(vault.clone())).unwrap();
    plan.install(account).unwrap();
    plan.approve_plan_use().unwrap();
    vault.phase_is("active");
    (registration, plan)
}

async fn accept_refresh(
    listener: &TcpListener,
    origin: &str,
    vault: &MemoryPlanVault,
) -> HttpRequest {
    let request = HttpRequest::accept(listener, &format!("GET {DISCOVERY}")).await;
    assert!(!request.headers.contains_key("authorization"));
    vault.phase_is("active");
    request.json(discovery(origin)).await;
    let exchange = HttpRequest::accept(listener, &format!("POST {TOKEN}")).await;
    vault.phase_is("refreshing");
    exchange.assert_form(&[
        ("grant_type", "refresh_token"),
        ("client_id", CLIENT_ID),
        ("refresh_token", REFRESH),
        ("resource", RESOURCE),
    ]);
    exchange
}

fn rotated_grant() -> Value {
    json!({
        "token_type": "Bearer",
        "access_token": ROTATED_ACCESS,
        "refresh_token": ROTATED_REFRESH,
        "expires_in": 3600,
    })
}

async fn assert_refresh_requires_new_sign_in(
    plan: &mut ChatGptStoredPlan,
    client: &ChatGptSubscriptionClient,
    listener: &TcpListener,
) {
    assert!(plan.account().is_none());
    tokio::select! {
        result = plan.refresh(client) => {
            assert!(matches!(result, Err(ChatGptPlanStateError::ReauthorizationRequired)));
        }
        result = listener.accept() => panic!("the fenced refresh was replayed: {result:?}"),
    }
}

#[tokio::test]
async fn stored_plan_rotation_updates_the_bearer_and_requires_new_catalog_proof() {
    within(async {
        let (listener, origin, client) = authority().await;
        let vault = MemoryPlanVault::default();
        let (registration, mut plan) = sign_in_to_vault(&listener, &origin, &client, &vault).await;
        let before = async {
            let account = plan.account().unwrap();
            client.models(account).await.unwrap();
            client
                .answer_provider(account, PLAN_SLUG, Arc::new(SharedRequestBudget::default()))
                .unwrap()
        };
        let ((), old_provider) = tokio::join!(serve_plan_catalog(&listener), before);

        let server = async {
            accept_refresh(&listener, &origin, &vault)
                .await
                .json(rotated_grant())
                .await;
        };
        let ((), result) = tokio::join!(server, plan.refresh(&client));
        result.unwrap();
        vault.phase_is("active");
        assert!(matches!(
            old_provider.stream(plan_request()).await,
            Err(LlmError::ChatGptPlan(ChatGptPlanError::Account(
                ChatGptAuthError::PlanApprovalRequired
            )))
        ));

        drop(plan);
        let plan = ChatGptStoredPlan::open(registration, Box::new(vault.clone())).unwrap();
        let account = plan.account().unwrap();
        assert_eq!(account.registration().subject(), SUBJECT);
        assert_eq!(account.registration().client_id(), CLIENT_ID);
        assert!(account.plan_permission_granted());
        let budget = Arc::new(SharedRequestBudget::default());
        assert!(matches!(
            client.answer_provider(account, PLAN_SLUG, budget.clone()),
            Err(ChatGptPlanError::ModelUnavailable)
        ));
        let server = async {
            let catalog = HttpRequest::accept(&listener, "GET /v1/models").await;
            assert_eq!(
                catalog.headers["authorization"],
                format!("Bearer {ROTATED_ACCESS}")
            );
            catalog
                .json(json!({"models": [
                    {"slug": PLAN_SLUG, "display_name": "Модель", "visibility": "list"},
                ]}))
                .await;
        };
        let ((), models) = tokio::join!(server, client.models(account));
        assert_eq!(models.unwrap()[0].slug.as_bytes(), PLAN_SLUG.as_bytes());
        assert!(client.answer_provider(account, PLAN_SLUG, budget).is_ok());
    })
    .await;
}

#[tokio::test]
async fn lost_refresh_response_keeps_the_rotating_token_fenced_after_reopen() {
    within(async {
        let (listener, origin, client) = authority().await;
        let vault = MemoryPlanVault::default();
        let (registration, mut plan) = sign_in_to_vault(&listener, &origin, &client, &vault).await;
        let server = async {
            let exchange = accept_refresh(&listener, &origin, &vault).await;
            // The server received the token, so the client cannot know whether it rotated.
            drop(exchange);
        };
        let ((), result) = tokio::join!(server, plan.refresh(&client));
        assert!(result.is_err());
        vault.phase_is("refreshing");
        assert_refresh_requires_new_sign_in(&mut plan, &client, &listener).await;
        drop(plan);

        let mut reopened = ChatGptStoredPlan::open(registration, Box::new(vault.clone())).unwrap();
        assert_refresh_requires_new_sign_in(&mut reopened, &client, &listener).await;
        vault.phase_is("refreshing");
    })
    .await;
}

#[tokio::test]
async fn failed_final_vault_replace_does_not_reactivate_the_consumed_refresh_token() {
    within(async {
        let (listener, origin, client) = authority().await;
        let vault = MemoryPlanVault::default();
        let (registration, mut plan) = sign_in_to_vault(&listener, &origin, &client, &vault).await;
        let server = async {
            let exchange = accept_refresh(&listener, &origin, &vault).await;
            vault.fail_next_replace();
            exchange.json(rotated_grant()).await;
        };
        let ((), result) = tokio::join!(server, plan.refresh(&client));
        assert!(matches!(result, Err(ChatGptPlanStateError::Vault)));
        vault.phase_is("refreshing");
        assert_refresh_requires_new_sign_in(&mut plan, &client, &listener).await;
        drop(plan);

        let mut reopened = ChatGptStoredPlan::open(registration, Box::new(vault.clone())).unwrap();
        assert_refresh_requires_new_sign_in(&mut reopened, &client, &listener).await;
    })
    .await;
}

async fn accept_stored_revocation(
    listener: &TcpListener,
    origin: &str,
    vault: &MemoryPlanVault,
) -> HttpRequest {
    let request = HttpRequest::accept(listener, &format!("GET {DISCOVERY}")).await;
    vault.phase_is("signing_out");
    request.json(discovery(origin)).await;
    let exchange = HttpRequest::accept(listener, &format!("POST {REVOCATION}")).await;
    vault.phase_is("signing_out");
    exchange.assert_form(&[
        ("token", REFRESH),
        ("token_type_hint", "refresh_token"),
        ("client_id", CLIENT_ID),
    ]);
    exchange
}

#[tokio::test]
async fn interrupted_sign_out_reopens_fenced_and_clears_tokens_even_if_revocation_fails() {
    within(async {
        let (listener, origin, client) = authority().await;
        let vault = MemoryPlanVault::default();
        let (registration, mut plan) = sign_in_to_vault(&listener, &origin, &client, &vault).await;
        let pending = {
            let sign_out = plan.sign_out(&client);
            tokio::pin!(sign_out);
            tokio::select! {
                exchange = accept_stored_revocation(&listener, &origin, &vault) => exchange,
                _ = &mut sign_out => panic!("revocation completed before the fixture replied"),
            }
        };
        // Drop the request only after the sign-out future has been cancelled.
        drop(pending);
        assert!(plan.account().is_none());
        vault.phase_is("signing_out");
        drop(plan);

        let mut reopened = ChatGptStoredPlan::open(registration, Box::new(vault.clone())).unwrap();
        assert!(reopened.account().is_none());
        assert!(matches!(
            reopened.refresh(&client).await,
            Err(ChatGptPlanStateError::SignOutPending)
        ));
        let server = async {
            for _ in 0..2 {
                accept_stored_revocation(&listener, &origin, &vault)
                    .await
                    .send("503 Service Unavailable", "application/json", b"")
                    .await;
            }
        };
        let ((), result) = tokio::join!(server, reopened.sign_out(&client));
        assert!(matches!(result, Ok(ChatGptPlanSignOut::LocalOnly)));
        vault.phase_is("signed_out");

        let persisted = String::from_utf8(vault.load().unwrap().unwrap()).unwrap();
        assert!(!persisted.contains(REFRESH) && !persisted.contains(ACCESS));
        assert!(reopened.account().is_none());
        assert!(matches!(
            reopened.sign_out(&client).await,
            Ok(ChatGptPlanSignOut::AlreadySignedOut)
        ));
    })
    .await;
}

#[tokio::test]
async fn failed_consent_write_disables_this_owner_until_a_durable_withdrawal() {
    within(async {
        let (listener, origin, client) = authority().await;
        let vault = MemoryPlanVault::default();
        let (registration, mut plan) = sign_in_to_vault(&listener, &origin, &client, &vault).await;
        vault.fail_next_replace();
        assert_eq!(
            plan.withdraw_plan_approval(),
            Err(ChatGptPlanStateError::Vault)
        );
        vault.phase_is("active");
        assert_refresh_requires_new_sign_in(&mut plan, &client, &listener).await;
        plan.withdraw_plan_approval().unwrap();
        drop(plan);

        let reopened = ChatGptStoredPlan::open(registration, Box::new(vault)).unwrap();
        let account = reopened.account().unwrap();
        assert_eq!(
            client.models(account).await,
            Err(ChatGptAuthError::PlanApprovalRequired),
        );
    })
    .await;
}
