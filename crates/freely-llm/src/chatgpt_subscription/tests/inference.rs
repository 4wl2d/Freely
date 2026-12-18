use super::*;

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
async fn plan_checks_event_framing_when_the_stream_media_type_is_missing_or_incorrect() {
    within(async {
        let (listener, origin, client) = authority().await;
        let host_id = Uuid::new_v4();
        let attempt = client.begin(host_id, None).await.unwrap();
        let browser = Browser::for_attempt(&attempt, &origin, host_id, false);
        let server = async {
            serve_login(&listener, &origin, &browser, Some(SCOPES), SUBJECT).await;
            serve_plan_catalog(&listener).await;
            let body = [PLAN_DELTA, PLAN_COMPLETE].concat();
            let mut request = accept_plan_response_request(&listener).await;
            request
                .socket
                .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nev")
                .await
                .unwrap();
            request.socket.write_all(&body[2..]).await.unwrap();
            drop(request);
            accept_plan_response_request(&listener)
                .await
                .send("200 OK", "application/json", &body)
                .await;
            for invalid in [
                [b"<html>not a stream</html>\n".as_slice(), &body].concat(),
                b"{\"status\":\"completed\",\"output_text\":\"hello\"}\n".to_vec(),
            ] {
                accept_plan_response_request(&listener)
                    .await
                    .send("200 OK", "text/plain", &invalid)
                    .await;
            }
            accept_plan_response_request(&listener)
                .await
                .send("200 OK", "text/plain", PLAN_DELTA)
                .await;
        };
        let workflow = async {
            let mut account = finish_login(&client, attempt, &browser, true)
                .await
                .unwrap();
            account.approve_plan_use().unwrap();
            client.models(&account).await.unwrap();
            let provider = client
                .answer_provider(&account, PLAN_SLUG, Arc::default())
                .unwrap();
            for _ in 0..2 {
                expect_plan_answer(provider.stream(plan_request()).await.unwrap()).await;
            }
            for _ in 0..2 {
                let mut stream = provider.stream(plan_request()).await.unwrap();
                assert_eq!(
                    stream.recv().await,
                    Some(Err(LlmError::ChatGptPlan(
                        ChatGptPlanError::MalformedStream
                    )))
                );
            }
            let mut stream = provider.stream(plan_request()).await.unwrap();
            expect_plan_text(&mut stream).await;
            assert_eq!(
                stream.recv().await,
                Some(Err(LlmError::ChatGptPlan(ChatGptPlanError::Interrupted)))
            );
        };
        tokio::join!(server, workflow);
    })
    .await;
}

#[tokio::test]
async fn rejected_catalog_revokes_stale_model_proof_until_a_new_catalog_succeeds() {
    within(async {
        let (listener, origin, client) = authority().await;
        let host_id = Uuid::new_v4();
        let attempt = client.begin(host_id, None).await.unwrap();
        let browser = Browser::for_attempt(&attempt, &origin, host_id, false);
        let server = async {
            serve_login(&listener, &origin, &browser, Some(SCOPES), SUBJECT).await;
            serve_plan_catalog(&listener).await;
            for status in ["401 Unauthorized", "403 Forbidden"] {
                HttpRequest::accept(&listener, "GET /v1/models")
                    .await
                    .send(status, "application/json", b"{}")
                    .await;
                serve_plan_catalog(&listener).await;
            }
            serve_complete_plan_response(&listener).await;
        };
        let workflow = async {
            let mut account = finish_login(&client, attempt, &browser, true)
                .await
                .unwrap();
            account.approve_plan_use().unwrap();
            client.models(&account).await.unwrap();
            let provider = client
                .answer_provider(&account, PLAN_SLUG, Arc::default())
                .unwrap();
            for status in [401, 403] {
                assert_eq!(
                    client.models(&account).await,
                    Err(ChatGptAuthError::CatalogRejected { status })
                );
                assert!(matches!(
                    provider.stream(plan_request()).await,
                    Err(LlmError::ChatGptPlan(ChatGptPlanError::ModelUnavailable))
                ));
                client.models(&account).await.unwrap();
            }
            expect_plan_answer(provider.stream(plan_request()).await.unwrap()).await;
        };
        tokio::join!(server, workflow);
    })
    .await;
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
