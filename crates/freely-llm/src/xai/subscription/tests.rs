use super::*;
use serde_json::json;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
};

#[derive(Default)]
struct MemoryStore(parking_lot::Mutex<Option<Vec<u8>>>);

impl TokenStore for MemoryStore {
    fn load(&self) -> Result<Option<StoredTokens>, OAuthError> {
        self.0
            .lock()
            .as_ref()
            .map(|data| serde_json::from_slice(data).map_err(|_| OAuthError::MalformedResponse))
            .transpose()
    }

    fn save(&self, tokens: &StoredTokens) -> Result<(), OAuthError> {
        *self.0.lock() = Some(serde_json::to_vec(tokens).unwrap());
        Ok(())
    }

    fn delete(&self) -> Result<(), OAuthError> {
        *self.0.lock() = None;
        Ok(())
    }
}

fn fixture_client(listener: &TcpListener, store: Arc<dyn TokenStore>) -> OAuthTokenClient {
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let mut transport = Transport::new().unwrap();
    transport.discovery_endpoint = format!("{endpoint}/discovery");
    transport.token_endpoint = format!("{endpoint}/token");
    transport.revocation_endpoint = format!("{endpoint}/revoke");
    OAuthTokenClient::with_transport(
        SubscriptionClientConfiguration {
            client_id: "fixture-native-client".into(),
            ..Default::default()
        },
        transport,
        store,
    )
}

// Local fixtures accept no redirects or remote addresses. Read exactly the request body.
async fn read_request(stream: &mut TcpStream) -> String {
    let mut request = Vec::new();
    let mut chunk = [0_u8; 1_024];
    loop {
        let read = stream.read(&mut chunk).await.unwrap();
        assert!(read > 0 && request.len() + read < 16_384);
        request.extend_from_slice(&chunk[..read]);
        if let Some(index) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
            let headers = std::str::from_utf8(&request[..index]).unwrap();
            let length = headers
                .lines()
                .find_map(|line| {
                    let (key, value) = line.split_once(':')?;
                    key.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                })
                .unwrap_or(0);
            if request.len() >= index + 4 + length {
                return String::from_utf8(request).unwrap();
            }
        }
    }
}

async fn respond(stream: &mut TcpStream, data: serde_json::Value) {
    let body = serde_json::to_string(&data).unwrap();
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len(),
    );
    stream.write_all(response.as_bytes()).await.unwrap();
}

#[tokio::test]
async fn registered_callback_refresh_rotation_and_disconnect() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let store = Arc::new(MemoryStore::default());
    let client = fixture_client(&listener, store.clone());
    let server = tokio::spawn(async move {
        let (mut discovery, _) = listener.accept().await.unwrap();
        let request = read_request(&mut discovery).await;
        assert!(request.starts_with("GET /discovery "));
        respond(
            &mut discovery,
            json!({
                "issuer": OAUTH_ISSUER,
                "authorization_endpoint": AUTHORIZATION_ENDPOINT,
                "token_endpoint": TOKEN_ENDPOINT,
                "revocation_endpoint": REVOCATION_ENDPOINT,
                "scopes_supported": ["offline_access", "api:access"],
                "code_challenge_methods_supported": ["S256"],
                "token_endpoint_auth_methods_supported": ["none"],
                "grant_types_supported": ["authorization_code", "refresh_token"],
                "response_types_supported": ["code"],
            }),
        )
        .await;
        let (mut exchange, _) = listener.accept().await.unwrap();
        let request = read_request(&mut exchange).await;
        assert!(request.starts_with("POST /token "));
        assert!(request.contains("grant_type=authorization_code&code=synthetic-code"));
        assert!(request.contains("client_id=fixture-native-client"));
        assert!(request.contains("code_verifier="));
        respond(
            &mut exchange,
            json!({
                "access_token": "synthetic-access",
                "refresh_token": "synthetic-refresh",
                "token_type": "Bearer",
                "expires_in": 3_600.0,
            }),
        )
        .await;
        let (mut refresh, _) = listener.accept().await.unwrap();
        let request = read_request(&mut refresh).await;
        assert!(request.contains("grant_type=refresh_token&client_id=fixture-native-client&refresh_token=synthetic-refresh"));
        respond(
            &mut refresh,
            json!({
                "access_token": "synthetic-rotated",
                "refresh_token": "synthetic-rotated-refresh",
                "token_type": "bearer",
                "expires_in": 3_600.0,
            }),
        )
        .await;
        let (mut revocation, _) = listener.accept().await.unwrap();
        let request = read_request(&mut revocation).await;
        assert!(request.starts_with("POST /revoke "));
        assert!(request.contains("token=synthetic-rotated-refresh&client_id=fixture-native-client&token_type_hint=refresh_token"));
        respond(&mut revocation, json!({})).await;
    });
    tokio::time::timeout(Duration::from_secs(4), async {
        let attempt = client.begin_authorization().await.unwrap();
        assert_eq!(attempt.authorization_url().host_str(), Some("auth.x.ai"));
        let callback = format!(
            "freely://oauth/callback?code=synthetic-code&state={}",
            attempt.challenge.state,
        );
        client.exchange_callback(attempt, &callback).await.unwrap();
        assert_eq!(
            client.access_token().await.as_deref(),
            Ok("synthetic-access")
        );
        let mut stored = store.load().unwrap().unwrap();
        stored.refresh_after = Some(current_time() - 1.0);
        store.save(&stored).unwrap();

        let (first, second) = tokio::join!(client.access_token(), client.access_token());
        assert_eq!(first.as_deref(), Ok("synthetic-rotated"));
        assert_eq!(second.as_deref(), Ok("synthetic-rotated"));
        client.disconnect().await.unwrap();
        assert!(!client.has_session().await.unwrap());
        assert!(store.load().unwrap().is_none());
        assert_eq!(client.access_token().await, Err(OAuthError::Disconnected));
        server.await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn cancellation_drops_in_flight_refresh_and_preserves_vault() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let store = Arc::new(MemoryStore::default());
    store
        .save(&StoredTokens {
            access_token: "synthetic-old-access".into(),
            refresh_token: Some("synthetic-refresh".into()),
            client_id: "fixture-native-client".into(),
            expires_at: current_time() + 10.0,
            scope: SCOPES.into(),
            refresh_after: Some(current_time() - 1.0),
        })
        .unwrap();
    let client = Arc::new(fixture_client(&listener, store.clone()));
    let (started, ready) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (mut refresh, _) = listener.accept().await.unwrap();
        read_request(&mut refresh).await;
        started.send(()).unwrap();
        let mut buffer = [0_u8; 512];
        assert_eq!(refresh.read(&mut buffer).await.unwrap(), 0);
    });
    tokio::time::timeout(Duration::from_secs(4), async {
        let consumer = client.clone();
        let refreshing = tokio::spawn(async move { consumer.access_token().await });
        ready.await.unwrap();
        client.cancel_pending().await;
        assert_eq!(refreshing.await.unwrap(), Err(OAuthError::Cancelled));
        assert_eq!(
            store.load().unwrap().unwrap().access_token,
            "synthetic-old-access"
        );
        server.await.unwrap();
    })
    .await
    .unwrap();
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires an unlocked macOS user Keychain"]
fn isolated_subscription_keychain_rotates_native_token_set() {
    let service = format!("local.freely.oauth-test.{}", Uuid::new_v4());
    let store = Vault::with_subscription_service(&service);
    struct Cleanup<'a>(&'a Vault);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            let _ = TokenStore::delete(self.0);
        }
    }
    let _cleanup = Cleanup(&store);
    assert!(TokenStore::load(&store).unwrap().is_none());
    let mut tokens = StoredTokens {
        access_token: "synthetic-initial-access".to_owned(),
        refresh_token: Some("synthetic-initial-refresh".to_owned()),
        client_id: "freely-fixture".to_owned(),
        scope: SCOPES.to_owned(),
        expires_at: current_time() + 3_600.0,
        refresh_after: None,
    };
    TokenStore::save(&store, &tokens).unwrap();
    assert_eq!(
        TokenStore::load(&store).unwrap().unwrap().access_token,
        tokens.access_token
    );
    tokens.access_token = "synthetic-rotated-access".to_owned();
    tokens.refresh_token = Some("synthetic-rotated-refresh".to_owned());
    TokenStore::save(&store, &tokens).unwrap();
    let read = TokenStore::load(&store).unwrap().unwrap();
    assert_eq!(read.access_token, tokens.access_token);
    assert_eq!(read.refresh_token, tokens.refresh_token);
    TokenStore::delete(&store).unwrap();
    assert!(TokenStore::load(&store).unwrap().is_none());
}
