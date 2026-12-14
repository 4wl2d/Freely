use super::*;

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
