use super::*;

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
async fn revoked_account_reconnects_with_the_same_identity_and_fresh_approval() {
    within(async {
        let (listener, origin, client) = authority().await;
        let vault = MemoryPlanVault::default();
        let (registration, mut plan) = sign_in_to_vault(&listener, &origin, &client, &vault).await;
        let ((), result) = tokio::join!(
            async {
                accept_stored_revocation(&listener, &origin, &vault)
                    .await
                    .send("200 OK", "application/json", b"")
                    .await;
            },
            plan.sign_out(&client)
        );
        assert_eq!(result.unwrap(), ChatGptPlanSignOut::Revoked);
        vault.phase_is("signed_out");
        drop(plan);

        let host = registration.host_id();
        let attempt = client.begin(host, Some(&registration)).await.unwrap();
        let browser = Browser::for_attempt(&attempt, &origin, host, true);
        let ((), account) = tokio::join!(
            serve_login(&listener, &origin, &browser, Some(SCOPES), SUBJECT),
            finish_login(&client, attempt, &browser, false),
        );
        let mut reopened = ChatGptStoredPlan::open(registration, Box::new(vault)).unwrap();
        reopened.install(account.unwrap()).unwrap();
        assert_eq!(
            client.models(reopened.account().unwrap()).await,
            Err(ChatGptAuthError::PlanApprovalRequired)
        );
        reopened.approve_plan_use().unwrap();
        let ((), models) = tokio::join!(
            serve_plan_catalog(&listener),
            client.models(reopened.account().unwrap())
        );
        assert_eq!(models.unwrap()[0].slug, PLAN_SLUG);
    })
    .await;
}

#[tokio::test]
async fn rejected_refresh_requires_browser_sign_in_without_a_token_replay() {
    within(async {
        let (listener, origin, client) = authority().await;
        let vault = MemoryPlanVault::default();
        let (_, mut plan) = sign_in_to_vault(&listener, &origin, &client, &vault).await;
        let ((), result) = tokio::join!(
            async {
                accept_refresh(&listener, &origin, &vault)
                    .await
                    .send(
                        "400 Bad Request",
                        "application/json",
                        br#"{"error":"invalid_grant"}"#,
                    )
                    .await;
            },
            plan.refresh(&client)
        );
        assert_eq!(result, Err(ChatGptPlanStateError::ReauthorizationRequired));
        assert_refresh_requires_new_sign_in(&mut plan, &client, &listener).await;
    })
    .await;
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
