use super::{CompatibleChatError, CompatibleChatProvider, NamedChatProfile};
use crate::http::fixture::{accept_json, listen, respond, send_json, send_sse};
use crate::{
    CustomAnswerBilling, CustomAnswerConnection, InMemoryCredentialStore, LlmError, LlmEvent,
    LlmEventStream, LlmIncompleteReason, LlmProviding, LlmRequest, LlmUsage, SharedRequestBudget,
};
use freely_storage::{
    ApiAnswerProvider, CustomAnswerAuth, CustomAnswerEndpoint, CustomAnswerSettings,
};
use serde_json::{json, Value};
use std::{future::Future, io::ErrorKind, sync::Arc, time::Duration};
use tokio::{
    io::AsyncReadExt,
    net::{TcpListener, TcpStream},
};

const KEY: &str = "fixture-api-token-do-not-show";
const BEARER: &str = "Bearer fixture-api-token-do-not-show";
const MODEL: &str = "Fixture/Exact:Cafe\u{301}:V1";
const OTHER_MODEL: &str = "Fixture/Exact:Café:V1";
const INSTRUCTIONS: &str = "Keep the reply short.";
const CONTEXT: &str = "Текст встречи";
const VISIBLE: &str = "Ответ";
const STOP: &str =
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
const DONE: &str = "data: [DONE]\n\n";

async fn within(fixture: impl Future<Output = ()>) {
    tokio::time::timeout(Duration::from_secs(5), fixture)
        .await
        .expect("compatible chat HTTP fixture timed out");
}

fn connect(listener: &TcpListener, profile: NamedChatProfile) -> CompatibleChatProvider {
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let credentials = Arc::new(InMemoryCredentialStore::new(Some(KEY.into())));
    CompatibleChatProvider::new(
        profile,
        credentials,
        MODEL,
        Arc::<SharedRequestBudget>::default(),
        Some(137),
    )
    .with_fixture_origin(&origin)
}

fn request() -> LlmRequest {
    LlmRequest::new(INSTRUCTIONS, CONTEXT, 40, "fixture-session")
}

async fn accept(listener: &TcpListener, method: &str, path: &str) -> (TcpStream, Value) {
    accept_auth(listener, method, path, Some(BEARER)).await
}

async fn accept_auth(
    listener: &TcpListener,
    method: &str,
    path: &str,
    expected_auth: Option<&str>,
) -> (TcpStream, Value) {
    accept_json(
        listener,
        &format!("{method} {path} HTTP/1.1"),
        expected_auth,
    )
    .await
}

fn frame(value: Value) -> String {
    format!("data: {value}\r\n\r\n")
}

fn delta(text: &str) -> String {
    frame(json!({"choices": [{"index": 0, "delta": {"content": text}, "finish_reason": null}]}))
}

#[tokio::test]
async fn custom_verification_uses_the_exact_base_key_model_and_synthetic_text() {
    within(async {
        let listener = listen().await;
        let base = format!("http://{}/proxy/Tenant/v1", listener.local_addr().unwrap());
        let endpoint = CustomAnswerEndpoint::new(&base, CustomAnswerAuth::new_api_key()).unwrap();
        let connection = CustomAnswerConnection::with_api_key(&endpoint, KEY).unwrap();
        let disclosure = connection.disclosure();
        assert_eq!(disclosure.base_url, format!("{base}/"));
        assert!(disclosure.sends_api_key && disclosure.sends_meeting_text);
        assert_eq!(disclosure.billing, CustomAnswerBilling::EndpointManaged);
        let server = tokio::spawn(async move {
            let (mut socket, _) = accept(&listener, "GET", "/proxy/Tenant/v1/models").await;
            send_json(
                &mut socket,
                json!({"data": [{"id": MODEL}, {"id": OTHER_MODEL}]}),
            )
            .await;
            let (mut socket, request) =
                accept(&listener, "POST", "/proxy/Tenant/v1/chat/completions").await;
            assert_eq!(request["model"], MODEL);
            assert_eq!(request["messages"][1]["content"], "Say hello.");
            assert!(request.get("provider").is_none());
            let body = frame(json!({
                "model": MODEL,
                "choices": [{"index":0, "delta":{"content":"Hello"}, "finish_reason":"stop"}],
            })) + DONE;
            send_sse(&mut socket, &body, body.len()).await;
        });
        assert_eq!(
            connection.verify(MODEL).await.unwrap(),
            CustomAnswerSettings {
                endpoint,
                model: MODEL.into()
            }
        );
        server.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn custom_server_rejects_credentials_then_verifies_and_streams_on_the_selected_route() {
    for keyed in [true, false] {
        within(async {
            let listener = listen().await;
            let base = format!("http://{}/tenant/v1", listener.local_addr().unwrap());
            let new_connection = |key| {
                if keyed {
                    let endpoint = CustomAnswerEndpoint::new(&base, CustomAnswerAuth::new_api_key()).unwrap();
                    CustomAnswerConnection::with_api_key(&endpoint, key).unwrap()
                } else {
                    let endpoint = CustomAnswerEndpoint::new(&base, CustomAnswerAuth::None).unwrap();
                    CustomAnswerConnection::new(&endpoint, None).unwrap()
                }
            };
            let server = tokio::spawn(async move {
                let (mut denied, _) = accept_auth(&listener, "GET", "/tenant/v1/models", keyed.then_some("Bearer fixture-expired")).await;
                respond(&mut denied, 401, "", KEY, KEY.len()).await;
                let (mut catalog, _) = accept_auth(&listener, "GET", "/tenant/v1/models", keyed.then_some(BEARER)).await;
                send_json(&mut catalog, json!({"data": [{"id": MODEL}]})).await;
                for expected in ["Say hello.", CONTEXT] {
                    let (mut chat, body) = accept_auth(&listener, "POST", "/tenant/v1/chat/completions", keyed.then_some(BEARER)).await;
                    assert_eq!(body["model"], MODEL);
                    assert_eq!(body["messages"][1]["content"], expected);
                    let reply = frame(json!({"model": MODEL, "choices": [{"index":0,"delta":{"content":VISIBLE},"finish_reason":"stop"}]})) + DONE;
                    send_sse(&mut chat, &reply, reply.len()).await;
                }
            });
            let first = new_connection("fixture-expired");
            assert_eq!(first.verify(MODEL).await, Err(LlmError::CustomAnswer(CompatibleChatError::Unauthorized { status: 401 })));
            let selected = new_connection(KEY);
            let saved = selected.verify(MODEL).await.unwrap();
            assert_eq!(saved.endpoint.auth.credential_id().is_some(), keyed);
            if keyed {
                assert!(first.answer_provider(&saved, Arc::default()).is_err());
            }
            let adapter = selected.answer_provider(&saved, Arc::default()).unwrap();
            collect(adapter.stream(request()).await).await.assert_completed(VISIBLE);
            server.await.unwrap();
        }).await;
    }
}

#[tokio::test]
async fn custom_answer_caps_apply_per_request_without_raising_the_service_limit() {
    within(async {
        let listener = listen().await;
        let endpoint = CustomAnswerEndpoint::new(
            &format!("http://{}/v1", listener.local_addr().unwrap()),
            CustomAnswerAuth::None,
        )
        .unwrap();
        let connection = CustomAnswerConnection::new(&endpoint, None).unwrap();
        let saved = CustomAnswerSettings::new(endpoint, MODEL.into()).unwrap();
        let ai = freely_storage::AiPreferences {
            normal_output_tokens: 128,
            detailed_output_tokens: 2_048,
            ..Default::default()
        };
        let provider = connection
            .meeting_provider(&saved, Arc::default(), &ai)
            .unwrap();
        let server = tokio::spawn(async move {
            for expected in [128, 1_024] {
                let (mut socket, body) =
                    accept_auth(&listener, "POST", "/v1/chat/completions", None).await;
                assert_eq!(body["max_tokens"], expected);
                let reply = frame(json!({
                    "model": MODEL,
                    "choices": [{"index":0, "delta":{"content":VISIBLE}, "finish_reason":"stop"}],
                })) + DONE;
                send_sse(&mut socket, &reply, reply.len()).await;
            }
        });
        for detailed in [false, true] {
            let mut question = request();
            question.detailed = detailed;
            collect(provider.stream(question).await)
                .await
                .assert_completed(VISIBLE);
        }
        server.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn custom_no_auth_stream_rejects_a_different_model_before_emitting_its_text() {
    within(async {
        let listener = listen().await;
        let endpoint = CustomAnswerEndpoint::new(
            &format!("http://{}/proxy/v1", listener.local_addr().unwrap()),
            CustomAnswerAuth::None,
        )
        .unwrap();
        let connection = CustomAnswerConnection::new(&endpoint, None).unwrap();
        let saved = CustomAnswerSettings::new(endpoint, MODEL.into()).unwrap();
        let provider = connection.answer_provider(&saved, Arc::default()).unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, request) =
                accept_auth(&listener, "POST", "/proxy/v1/chat/completions", None).await;
            assert_eq!(request["model"], MODEL);
            let body = frame(json!({
                "model": OTHER_MODEL,
                "choices": [{"index":0, "delta":{"content":"fallback"}, "finish_reason":"stop"}],
            })) + DONE;
            send_sse(&mut socket, &body, body.len()).await;
        });
        let outcome = collect(provider.stream(request()).await).await;
        assert!(outcome.text.is_empty());
        assert_eq!(
            outcome.terminal,
            Some(Err(LlmError::CustomAnswer(
                CompatibleChatError::UnexpectedModel
            )))
        );
        server.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn custom_catalogue_and_generation_keep_the_key_and_context_on_the_selected_origin() {
    within(async {
        let listener = listen().await;
        let redirect_target = listen().await;
        let endpoint = CustomAnswerEndpoint::new(
            &format!("http://{}/origin/v1", listener.local_addr().unwrap()),
            CustomAnswerAuth::new_api_key(),
        ).unwrap();
        let connection = CustomAnswerConnection::with_api_key(&endpoint, KEY).unwrap();
        let saved = CustomAnswerSettings::new(endpoint, MODEL.into()).unwrap();
        let provider = connection.answer_provider(&saved, Arc::default()).unwrap();
        let location = format!("Location: http://{}/target\r\n", redirect_target.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = accept(&listener, "GET", "/origin/v1/models").await;
            respond(&mut socket, 307, &location, "", 0).await;
            let (mut socket, body) = accept(&listener, "POST", "/origin/v1/chat/completions").await;
            assert_eq!(body["model"], MODEL);
            assert_eq!(body["messages"][1]["content"], CONTEXT);
            respond(&mut socket, 307, &location, "", 0).await;
        });
        tokio::select! {
            biased;
            result = redirect_target.accept() => panic!("custom endpoint followed redirect: {result:?}"),
            () = async {
                let rejected = LlmError::CustomAnswer(CompatibleChatError::Rejected { status: 307 });
                assert_eq!(connection.models().await, Err(rejected.clone()));
                let outcome = collect(provider.stream(request()).await).await;
                assert!(outcome.text.is_empty());
                assert_eq!(outcome.terminal, Some(Err(rejected)));
            } => {}
        }
        server.await.unwrap();
    }).await;
}

#[derive(Debug, Default)]
struct Outcome {
    text: String,
    usage: Vec<LlmUsage>,
    terminal: Option<Result<Option<LlmIncompleteReason>, LlmError>>,
}

impl Outcome {
    fn assert_completed(&self, text: &str) {
        assert_eq!(self.text, text);
        assert_eq!(self.terminal, Some(Ok(None)));
    }

    fn assert_failed_without_key(&self) {
        let Some(Err(error)) = &self.terminal else {
            panic!("expected terminal provider failure");
        };
        assert!(!error.to_string().contains(KEY));
        assert!(!format!("{error:?}").contains(KEY));
    }
}

async fn collect(opened: Result<LlmEventStream, LlmError>) -> Outcome {
    let mut outcome = Outcome::default();
    let mut stream = match opened {
        Ok(stream) => stream,
        Err(error) => {
            outcome.terminal = Some(Err(error));
            return outcome;
        }
    };
    while let Some(event) = stream.recv().await {
        assert!(outcome.terminal.is_none(), "event after termination");
        match event {
            Ok(LlmEvent::TextDelta(text)) => outcome.text.push_str(&text),
            Ok(LlmEvent::Usage(usage)) => outcome.usage.push(usage),
            Ok(LlmEvent::Completed) => outcome.terminal = Some(Ok(None)),
            Ok(LlmEvent::Incomplete(reason)) => outcome.terminal = Some(Ok(Some(reason))),
            Ok(LlmEvent::ProviderPrivacy { .. }) => {}
            Ok(LlmEvent::RetryScheduled { .. }) => panic!("fixture request was retried"),
            Err(error) => outcome.terminal = Some(Err(error)),
        }
    }
    outcome
}

async fn chat_fixture(profile: NamedChatProfile, path: &'static str, body: String) -> Outcome {
    let listener = listen().await;
    let provider = connect(&listener, profile);
    let server = tokio::spawn(async move {
        let (mut socket, _) = accept(&listener, "POST", path).await;
        send_sse(&mut socket, &body, body.len()).await;
    });
    let outcome = collect(provider.stream(request()).await).await;
    server.await.unwrap();
    outcome
}

#[tokio::test]
async fn named_chat_reconnects_with_a_new_api_key_after_rejection() {
    for profile in [
        NamedChatProfile::DeepSeek,
        NamedChatProfile::Mistral,
        NamedChatProfile::Groq,
        NamedChatProfile::OpenRouter,
    ] {
        let listener = listen().await;
        crate::http::fixture::assert_catalog_denial(
            &listener,
            profile.models_path(),
            connect(&listener, profile).models(),
        )
        .await;
        let vault = Arc::new(InMemoryCredentialStore::default());
        let adapter =
            CompatibleChatProvider::new(profile, vault.clone(), MODEL, Arc::default(), None)
                .with_fixture_origin(&format!("http://{}", listener.local_addr().unwrap()));
        crate::http::fixture::verify_reconnection(
            &listener,
            &adapter,
            &vault,
            profile.chat_path(),
            "authorization",
            profile.failure(CompatibleChatError::Unauthorized { status: 401 }),
            [delta(VISIBLE).as_str(), STOP, DONE].concat().as_bytes(),
        )
        .await;
    }
}

#[tokio::test]
async fn named_profiles_use_exact_catalog_and_chat_paths_and_request_fields() {
    for (profile, models_path, chat_path, token_field, other_field) in [
        (
            NamedChatProfile::DeepSeek,
            "/models",
            "/chat/completions",
            "max_tokens",
            "max_completion_tokens",
        ),
        (
            NamedChatProfile::Mistral,
            "/v1/models",
            "/v1/chat/completions",
            "max_tokens",
            "max_completion_tokens",
        ),
        (
            NamedChatProfile::Groq,
            "/openai/v1/models",
            "/openai/v1/chat/completions",
            "max_completion_tokens",
            "max_tokens",
        ),
        (
            NamedChatProfile::OpenRouter,
            "/api/v1/models/user",
            "/api/v1/chat/completions",
            "max_completion_tokens",
            "max_tokens",
        ),
    ] {
        within(async {
            let listener = listen().await;
            let provider = connect(&listener, profile);
            let server = tokio::spawn(async move {
                let (mut catalog, body) = accept(&listener, "GET", models_path).await;
                assert!(body.is_null());
                let models = [MODEL, OTHER_MODEL].map(|id| {
                    json!({
                        "id": id,
                        "active": true,
                        "capabilities": {"completion_chat": true},
                        "architecture": {"output_modalities": ["text"]}
                    })
                });
                send_json(&mut catalog, json!({"object": "list", "data": models})).await;

                let (mut chat, body) = accept(&listener, "POST", chat_path).await;
                assert_eq!(body["model"].as_str().unwrap().as_bytes(), MODEL.as_bytes());
                assert_eq!(body[token_field], json!(137));
                assert!(body.get(other_field).is_none());
                if profile == NamedChatProfile::OpenRouter {
                    assert_eq!(body["provider"]["allow_fallbacks"], json!(false));
                } else {
                    assert!(body.get("provider").is_none());
                }
                assert_eq!(body["stream"], json!(true));
                assert_eq!(
                    body["messages"],
                    json!([
                        {"role": "system", "content": INSTRUCTIONS},
                        {"role": "user", "content": CONTEXT},
                    ])
                );
                let body = [delta(VISIBLE).as_str(), STOP, DONE].concat();
                send_sse(&mut chat, &body, body.len()).await;
            });

            let models = provider.models().await.unwrap();
            assert_eq!(
                models.iter().map(|id| id.as_bytes()).collect::<Vec<_>>(),
                [MODEL.as_bytes(), OTHER_MODEL.as_bytes()],
            );
            collect(provider.stream(request()).await)
                .await
                .assert_completed(VISIBLE);
            server.await.unwrap();
        })
        .await;
    }
}

#[tokio::test]
async fn named_route_rejects_a_blank_model_before_starting_the_request() {
    let listener = listen().await;
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let provider = CompatibleChatProvider::new(
        NamedChatProfile::DeepSeek,
        Arc::new(InMemoryCredentialStore::new(Some(KEY.into()))),
        "  ",
        Arc::default(),
        None,
    )
    .with_fixture_origin(&origin);
    assert!(matches!(
        provider.stream(request()).await,
        Err(LlmError::CompatibleChat {
            provider: ApiAnswerProvider::DeepSeek,
            error: CompatibleChatError::InvalidConfiguration,
        })
    ));
}

#[tokio::test]
async fn mistral_emits_only_visible_text_from_typed_deltas() {
    within(async {
        let typed = frame(json!({"choices": [{
            "index": 0,
            "delta": {"content": [
                {"type": "thinking", "thinking": [{"type": "text", "text": "private reasoning"}]},
                {"type": "text", "text": "Part one"},
                {"type": "text", "text": "."}
            ]},
            "finish_reason": null
        }]}));
        let body = [typed.as_str(), delta(" Part two.").as_str(), STOP, DONE].concat();
        chat_fixture(NamedChatProfile::Mistral, "/v1/chat/completions", body)
            .await
            .assert_completed("Part one. Part two.");
    })
    .await;
}

#[tokio::test]
async fn openrouter_accepts_a_content_free_repeat_of_the_final_reason_with_usage() {
    within(async {
        let finish = frame(json!({
            "choices": [{"index": 0, "delta": {}, "finish_reason": "stop",
                "native_finish_reason": "end_turn"}]
        }));
        let final_usage = frame(json!({
            "choices": [{"index": 0, "delta": {"content": ""}, "finish_reason": "stop",
                "native_finish_reason": "end_turn"}],
            "usage": {
                "prompt_tokens": 10,
                "completion_tokens": 6,
                "total_tokens": 16,
                "prompt_tokens_details": {"cached_tokens": 2},
                "completion_tokens_details": {"reasoning_tokens": 3}
            }
        }));
        let body = [
            ": OPENROUTER PROCESSING\r\n\r\n",
            delta(VISIBLE).as_str(),
            finish.as_str(),
            final_usage.as_str(),
            DONE,
        ]
        .concat();
        let outcome = chat_fixture(
            NamedChatProfile::OpenRouter,
            "/api/v1/chat/completions",
            body,
        )
        .await;
        outcome.assert_completed(VISIBLE);
        assert_eq!(
            outcome.usage,
            vec![LlmUsage {
                input_tokens: Some(10),
                output_tokens: Some(6),
                total_tokens: Some(16),
                cached_input_tokens: Some(2),
                reasoning_tokens: Some(3),
            }]
        );
    })
    .await;
}

#[tokio::test]
async fn openrouter_rejects_text_in_a_repeated_final_choice() {
    within(async {
        let second_finish = frame(json!({
            "choices": [{"index": 0, "delta": {"content": "unexpected text"},
                "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 10, "completion_tokens": 6}
        }));
        let body = [delta(VISIBLE).as_str(), STOP, second_finish.as_str(), DONE].concat();
        let outcome = chat_fixture(
            NamedChatProfile::OpenRouter,
            "/api/v1/chat/completions",
            body,
        )
        .await;
        assert_eq!(outcome.text, VISIBLE);
        outcome.assert_failed_without_key();
    })
    .await;
}

#[tokio::test]
async fn terminal_stream_errors_take_precedence_and_hide_upstream_error_text() {
    for (profile, path, error) in [
        (
            NamedChatProfile::Groq,
            "/openai/v1/chat/completions",
            json!({
                "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
                "x_groq": {"error": format!("Provider echoed {KEY}")}
            }),
        ),
        (
            NamedChatProfile::OpenRouter,
            "/api/v1/chat/completions",
            json!({
                "choices": [{"index": 0, "delta": {}, "finish_reason": "error"}],
                "error": {"code": 502, "message": format!("Provider echoed {KEY}")}
            }),
        ),
    ] {
        within(async {
            let failure = frame(error);
            let body = [delta(VISIBLE).as_str(), failure.as_str(), DONE].concat();
            let outcome = chat_fixture(profile, path, body).await;
            assert_eq!(outcome.text, VISIBLE);
            outcome.assert_failed_without_key();
        })
        .await;
    }
}

#[tokio::test]
async fn deepseek_ignores_reasoning_text_and_never_completes_interrupted_streams() {
    for reason in ["aborted", "insufficient_system_resource"] {
        within(async {
            let reasoning = frame(json!({"choices": [{
                "index": 0, "delta": {"reasoning_content": "private reasoning"}, "finish_reason": null
            }]}));
            let failure = frame(json!({"choices": [{
                "index": 0, "delta": {}, "finish_reason": reason
            }]}));
            let body = [reasoning.as_str(), delta(VISIBLE).as_str(), failure.as_str(), DONE].concat();
            let outcome = chat_fixture(NamedChatProfile::DeepSeek, "/chat/completions", body).await;
            assert_eq!(outcome.text, VISIBLE);
            outcome.assert_failed_without_key();
        }).await;
    }
}

#[tokio::test]
async fn reflected_key_in_catalogue_model_id_is_rejected_without_exposure() {
    within(async {
        let listener = listen().await;
        let provider = connect(&listener, NamedChatProfile::OpenRouter);
        let server = tokio::spawn(async move {
            let (mut socket, _) = accept(&listener, "GET", "/api/v1/models/user").await;
            send_json(
                &mut socket,
                json!({"data": [
                    {"id": MODEL},
                    {"id": format!("model/{KEY}")}
                ]}),
            )
            .await;
        });
        let error = provider.models().await.unwrap_err();
        assert!(matches!(
            &error,
            LlmError::CompatibleChat {
                provider: ApiAnswerProvider::OpenRouter,
                error: CompatibleChatError::ProtectedResponse,
            }
        ));
        assert!(error.to_string().starts_with("OpenRouter:"));
        assert!(!error.to_string().contains(KEY));
        assert!(!format!("{error:?}").contains(KEY));
        server.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn reflected_key_split_across_deltas_is_rejected_before_the_key_prefix_is_emitted() {
    within(async {
        let (prefix, suffix) = KEY.split_at("fixture-api-".len());
        let first = delta(&format!("Safe answer. {prefix}"));
        let second = delta(suffix);
        let body = [first.as_str(), second.as_str(), STOP, DONE].concat();
        let outcome = chat_fixture(NamedChatProfile::DeepSeek, "/chat/completions", body).await;
        outcome.assert_failed_without_key();
        assert!(matches!(
            outcome.terminal,
            Some(Err(LlmError::CompatibleChat {
                provider: ApiAnswerProvider::DeepSeek,
                error: CompatibleChatError::ProtectedResponse,
            }))
        ));
        assert!(!outcome.text.contains(prefix));
        assert!(!outcome.text.contains(suffix));
    })
    .await;
}

#[tokio::test]
async fn named_cancellation_releases_the_active_transport_and_keeps_the_provider_usable() {
    within(async {
        let listener = listen().await;
        let provider = connect(&listener, NamedChatProfile::Groq);
        let server = tokio::spawn(async move {
            let (mut socket, _) = accept(&listener, "POST", "/openai/v1/chat/completions").await;
            let pending = delta(VISIBLE);
            send_sse(
                &mut socket,
                &pending,
                pending.len() + STOP.len() + DONE.len(),
            )
            .await;
            match socket.read(&mut [0; 1]).await {
                Ok(0) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
                    ) => {}
                result => panic!("cancelled chat retained its connection: {result:?}"),
            }

            let (mut socket, _) = accept(&listener, "POST", "/openai/v1/chat/completions").await;
            let body = [delta(VISIBLE).as_str(), STOP, DONE].concat();
            send_sse(&mut socket, &body, body.len()).await;
        });

        let mut first = provider.stream(request()).await.unwrap();
        assert_eq!(
            first.recv().await,
            Some(Ok(LlmEvent::TextDelta(VISIBLE.into())))
        );
        provider.cancel_all().await;
        assert!(matches!(first.recv().await, Some(Err(LlmError::Cancelled))));
        assert_eq!(first.recv().await, None);
        collect(provider.stream(request()).await)
            .await
            .assert_completed(VISIBLE);
        server.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn named_catalog_and_chat_keep_the_bearer_on_the_selected_origin() {
    within(async {
        let listener = listen().await;
        let provider = connect(&listener, NamedChatProfile::Mistral);
        let redirect_target = listen().await;
        let location = format!("Location: http://{}/elsewhere\r\n", redirect_target.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for (method, path) in [("GET", "/v1/models"), ("POST", "/v1/chat/completions")] {
                let (mut socket, _) = accept(&listener, method, path).await;
                respond(&mut socket, 307, &location, "", 0).await;
            }
        });
        tokio::select! {
            biased;
            result = redirect_target.accept() => panic!("named provider followed redirect: {result:?}"),
            () = async {
                assert!(provider.models().await.is_err());
                let outcome = collect(provider.stream(request()).await).await;
                outcome.assert_failed_without_key();
            } => {}
        }
        server.await.unwrap();
    }).await;
}

#[tokio::test]
async fn named_payment_and_rate_limits_are_terminal_on_the_selected_route() {
    for (profile, api, path) in [
        (
            NamedChatProfile::DeepSeek,
            ApiAnswerProvider::DeepSeek,
            "/chat/completions",
        ),
        (
            NamedChatProfile::Mistral,
            ApiAnswerProvider::Mistral,
            "/v1/chat/completions",
        ),
        (
            NamedChatProfile::Groq,
            ApiAnswerProvider::Groq,
            "/openai/v1/chat/completions",
        ),
        (
            NamedChatProfile::OpenRouter,
            ApiAnswerProvider::OpenRouter,
            "/api/v1/chat/completions",
        ),
    ] {
        for (status, error) in [
            (402, CompatibleChatError::PaymentRequired),
            (429, CompatibleChatError::RateLimited),
        ] {
            within(async {
                let selected = listen().await;
                let alternate = listen().await;
                let provider = connect(&selected, profile);
                let headers = format!(
                    "Retry-After: 0\r\nLocation: http://{}/alternate\r\n",
                    alternate.local_addr().unwrap()
                );
                let server = async {
                    let (mut socket, body) = accept(&selected, "POST", path).await;
                    assert_eq!(body["model"], MODEL);
                    assert_eq!(body["messages"][1]["content"], CONTEXT);
                    if profile == NamedChatProfile::OpenRouter {
                        assert_eq!(body["provider"]["allow_fallbacks"], json!(false));
                    }
                    respond(&mut socket, status, &headers, "", 0).await;
                };
                let client = async { collect(provider.stream(request()).await).await };
                let ((), outcome) = tokio::join!(server, client);
                assert!(outcome.text.is_empty());
                assert!(outcome.usage.is_empty());
                assert_eq!(
                    outcome.terminal,
                    Some(Err(LlmError::CompatibleChat {
                        provider: api,
                        error,
                    }))
                );

                let extra_request = async {
                    tokio::select! {
                        _ = selected.accept() => "retried on the selected endpoint",
                        _ = alternate.accept() => "sent a request to the alternate endpoint",
                    }
                };
                if let Ok(action) =
                    tokio::time::timeout(Duration::from_millis(100), extra_request).await
                {
                    panic!("{api:?} {action} after HTTP {status}");
                }
            })
            .await;
        }
    }
}
