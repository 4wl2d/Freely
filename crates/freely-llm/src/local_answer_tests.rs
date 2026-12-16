use crate::http::fixture::{accept_json as accept, listen, respond, send_json, send_sse};
use crate::{
    InMemoryCredentialStore, LlmError, LlmEvent, LlmEventStream, LlmImage, LlmImageFormat,
    LlmProviding, LlmRequest, LocalAnswerConfiguration, LocalAnswerConnection, LocalAnswerError,
    LocalAnswerProfile, LocalAnswerProvider, SharedRequestBudget,
};
use serde_json::json;
use std::{
    env, fs::OpenOptions, future::Future, io::ErrorKind, num::NonZeroU16, path::PathBuf, sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

const KEY: &str = "fixture-local-key";
const BEARER: &str = "Bearer fixture-local-key";
const MODEL: &str = "fine:Tune:Cafe\u{301}:V1";
const OTHER_MODEL: &str = "fine:Tune:Café:V1";
const INSTRUCTIONS: &str = "Keep the reply short.";
const CONTEXT: &str = "Текст встречи";
const DELTA: &str =
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Ответ\"},\"finish_reason\":null}]}\r\n\r\n";
const STOP: &str =
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
const DONE: &str = "data: [DONE]\n\n";
const USAGE: &str = "data: {\"choices\":[],\"usage\":{\"total_tokens\":1}}\n\n";

async fn within(test: impl Future<Output = ()>) {
    tokio::time::timeout(Duration::from_secs(5), test)
        .await
        .expect("local model HTTP fixture timed out");
}

fn connect(
    listener: &TcpListener,
    profile: LocalAnswerProfile,
    token: Option<&str>,
) -> LocalAnswerConnection {
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let credentials = token.map(|token| {
        Arc::new(InMemoryCredentialStore::new(Some(token.into())))
            as Arc<dyn crate::CredentialStoring>
    });
    LocalAnswerConnection::new(profile, &endpoint, credentials).expect("fixture endpoint is local")
}

fn provider(connection: &LocalAnswerConnection) -> LocalAnswerProvider {
    connection.provider(
        LocalAnswerConfiguration::new(MODEL),
        Arc::new(SharedRequestBudget::default()),
    )
}

fn request() -> LlmRequest {
    LlmRequest::new(INSTRUCTIONS, CONTEXT, 50, "fixture-session")
}

async fn send_complete(socket: &mut TcpStream) {
    let body = [DELTA, STOP, DONE].concat();
    send_sse(socket, &body, body.len()).await;
}

async fn assert_complete(mut stream: LlmEventStream) {
    assert_eq!(
        stream.recv().await,
        Some(Ok(LlmEvent::TextDelta("Ответ".into()))),
    );
    assert_eq!(stream.recv().await, Some(Ok(LlmEvent::Completed)));
    assert_eq!(stream.recv().await, None);
}

async fn assert_open_error(opened: Result<LlmEventStream, LlmError>, error: LocalAnswerError) {
    let actual = match opened {
        Err(error) => error,
        Ok(mut stream) => {
            let error = stream
                .recv()
                .await
                .expect("terminal provider error")
                .unwrap_err();
            assert_eq!(stream.recv().await, None);
            error
        }
    };
    assert_eq!(actual, LlmError::LocalAnswer(error));
}

#[tokio::test]
async fn local_chat_restricts_endpoints_and_rejects_unconfirmed_images() {
    within(async {
        for endpoint in [
            "https://example.com",
            "http://192.0.2.1:1234",
            "http://user:password@127.0.0.1:1234",
            "http://127.0.0.1:1234?query=value",
            "http://127.0.0.1:1234#fragment",
        ] {
            assert!(matches!(
                LocalAnswerConnection::new(LocalAnswerProfile::LmStudio, endpoint, None),
                Err(LocalAnswerError::InvalidEndpoint),
            ));
        }

        let listener = listen().await;
        let connection = connect(&listener, LocalAnswerProfile::LlamaServer, None);
        let provider = provider(&connection);
        let mut request = request();
        request.image = Some(LlmImage::new(
            vec![137, 80, 78, 71, 13, 10, 26, 10],
            LlmImageFormat::Png,
        ));
        tokio::select! {
            () = async {
                assert_open_error(provider.stream(request).await, LocalAnswerError::UnsupportedImage).await;
            } => {}
            result = listener.accept() => panic!("image request reached the local server: {result:?}"),
        }
    })
    .await;
}

#[tokio::test]
async fn loopback_selection_budget_matches_request_admission_for_both_answer_lengths() {
    let listener = listen().await;
    let server = connect(&listener, LocalAnswerProfile::LlamaServer, None);
    let provider = provider(&server);
    for (detailed, expected) in [(false, 6_912), (true, 6_144)] {
        let mut question = request();
        question.detailed = detailed;
        let limit = provider.input_token_limit(detailed);
        assert_eq!(limit, expected);
        question.estimated_input_tokens = limit + 1;
        assert_open_error(
            provider.stream(question).await,
            LocalAnswerError::ContextTooLarge,
        )
        .await;
    }
}

#[tokio::test]
async fn all_local_profiles_can_recover_from_denial_and_verify_before_meeting_use() {
    for profile in [
        LocalAnswerProfile::Ollama,
        LocalAnswerProfile::LmStudio,
        LocalAnswerProfile::LlamaServer,
    ] {
        within(async {
            let listener = listen().await;
            let connection = connect(&listener, profile, None);
            let server = tokio::spawn(async move {
                let (path, catalog) = if profile == LocalAnswerProfile::Ollama {
                    (
                        "GET /api/tags HTTP/1.1",
                        json!({"models": [{"model": MODEL}]}),
                    )
                } else {
                    ("GET /v1/models HTTP/1.1", json!({"data": [{"id": MODEL}]}))
                };
                let (mut first, _) = accept(&listener, path, None).await;
                respond(&mut first, 401, "", KEY, KEY.len()).await;
                let (mut retry, _) = accept(&listener, path, None).await;
                send_json(&mut retry, catalog).await;
                for sample in [true, false] {
                    if profile == LocalAnswerProfile::Ollama {
                        let (mut status, _) =
                            accept(&listener, "GET /api/status HTTP/1.1", None).await;
                        send_json(&mut status, json!({"cloud": {"disabled": true}})).await;
                    }
                    let (mut chat, body) =
                        accept(&listener, "POST /v1/chat/completions HTTP/1.1", None).await;
                    assert_eq!(body["model"], MODEL);
                    assert_eq!(
                        body["messages"][1]["content"],
                        if sample { "Say hello." } else { CONTEXT }
                    );
                    send_complete(&mut chat).await;
                }
            });
            assert_eq!(
                connection.models().await,
                Err(LocalAnswerError::Unauthorized { status: 401 })
            );
            assert_eq!(connection.models().await.unwrap(), [MODEL]);
            let adapter = provider(&connection);
            adapter.verify().await.unwrap();
            assert_complete(adapter.stream(request()).await.unwrap()).await;
            server.await.unwrap();
        })
        .await;
    }
}

#[tokio::test]
async fn lm_studio_and_llama_server_keep_catalog_and_chat_model_ids_byte_exact() {
    for (profile, key) in [
        (LocalAnswerProfile::LmStudio, Some(KEY)),
        (LocalAnswerProfile::LlamaServer, None),
    ] {
        within(async {
            let listener = listen().await;
            let connection = connect(&listener, profile, key);
            let authorization = key.map(|_| BEARER);
            let server = tokio::spawn(async move {
                let (mut catalog, body) =
                    accept(&listener, "GET /v1/models HTTP/1.1", authorization).await;
                assert!(body.is_null());
                send_json(
                    &mut catalog,
                    json!({"data": [{"id": MODEL}, {"id": OTHER_MODEL}]}),
                )
                .await;

                let (mut chat, body) = accept(
                    &listener,
                    "POST /v1/chat/completions HTTP/1.1",
                    authorization,
                )
                .await;
                assert_eq!(body["model"].as_str().unwrap().as_bytes(), MODEL.as_bytes());
                assert_eq!(
                    body,
                    json!({
                        "model": MODEL,
                        "messages": [
                            {"role": "system", "content": INSTRUCTIONS},
                            {"role": "user", "content": CONTEXT},
                        ],
                        "max_tokens": 256,
                        "stream": true,
                    }),
                );
                send_complete(&mut chat).await;
            });

            let models = connection.models().await.unwrap();
            assert_eq!(
                models.iter().map(|id| id.as_bytes()).collect::<Vec<_>>(),
                [MODEL.as_bytes(), OTHER_MODEL.as_bytes()],
            );
            let provider = provider(&connection);
            assert_complete(provider.stream(request()).await.unwrap()).await;
            server.await.unwrap();
        })
        .await;
    }
}

#[tokio::test]
#[ignore = "requires the disposable hosted LM Studio fixture"]
async fn hosted_lm_studio_stream() {
    let port: NonZeroU16 = env::var("FREELY_HOSTED_LM_STUDIO_PORT")
        .expect("set the fixture server port")
        .parse()
        .expect("the fixture server port must be a nonzero u16");
    let model = env::var("FREELY_HOSTED_LM_STUDIO_MODEL").expect("set the exact fixture model ID");
    let receipt = PathBuf::from(
        env::var_os("FREELY_HOSTED_LM_STUDIO_RECEIPT").expect("set the fixture receipt path"),
    );
    assert!(
        receipt.is_absolute(),
        "use an absolute fixture receipt path"
    );

    let text_delta_count = tokio::time::timeout(Duration::from_secs(80), async {
        let connection = LocalAnswerConnection::new(
            LocalAnswerProfile::LmStudio,
            &format!("http://127.0.0.1:{port}"),
            None,
        )
        .expect("create the unauthenticated LM Studio connection");
        let catalog = connection
            .models()
            .await
            .expect("read the LM Studio catalog");
        assert!(
            catalog.contains(&model),
            "exact fixture model missing from catalog"
        );

        let mut configuration = LocalAnswerConfiguration::new(model.clone());
        configuration.context_limit = 2_048;
        configuration.normal_output_tokens = 32;
        let provider = connection.provider(configuration, Arc::new(SharedRequestBudget::default()));
        let request = LlmRequest::new(
            "Answer the question with one word.",
            "What color is the sky on a clear day?",
            24,
            "hosted-lm-studio-fixture",
        );
        let mut stream = provider
            .stream(request)
            .await
            .expect("start the LM Studio stream");
        let mut text_delta_count = 0;
        loop {
            match stream
                .recv()
                .await
                .expect("LM Studio stream closed before completion")
            {
                Ok(LlmEvent::TextDelta(text)) => {
                    text_delta_count += usize::from(!text.trim().is_empty())
                }
                Ok(LlmEvent::Usage(_)) => {}
                Ok(LlmEvent::Completed) => break,
                Ok(_) => panic!("unexpected LM Studio event before completion"),
                Err(error) => panic!("LM Studio streaming failed: {error}"),
            }
        }
        assert!(text_delta_count > 0, "LM Studio returned no visible text");
        assert!(stream.recv().await.is_none(), "event followed completion");
        text_delta_count
    })
    .await
    .expect("hosted LM Studio fixture timed out");

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(receipt)
        .expect("create the fixture receipt");
    serde_json::to_writer(
        &mut file,
        &json!({
            "profile": "lm_studio",
            "modelId": model,
            "catalogContainsExactModel": true,
            "textDeltaCount": text_delta_count,
            "finished": true,
        }),
    )
    .expect("write the fixture receipt");
}

#[tokio::test]
async fn ollama_filters_hosted_tags_and_confirms_offline_status_before_chat_and_verify() {
    within(async {
        let listener = listen().await;
        let connection = connect(&listener, LocalAnswerProfile::Ollama, None);
        let server = tokio::spawn(async move {
            let (mut catalog, _) = accept(&listener, "GET /api/tags HTTP/1.1", None).await;
            send_json(
                &mut catalog,
                json!({
                    "models": [
                        {"model": MODEL},
                        {"model": "hosted-one", "remote_host": "https://example.com"},
                        {"model": "hosted-two", "remote_model": "hosted-backend"},
                        {"model": OTHER_MODEL},
                    ],
                }),
            )
            .await;

            for max_tokens in [256, 128] {
                let (mut status, _) = accept(&listener, "GET /api/status HTTP/1.1", None).await;
                send_json(&mut status, json!({"cloud": {"disabled": true}})).await;

                let (mut chat, body) =
                    accept(&listener, "POST /v1/chat/completions HTTP/1.1", None).await;
                assert_eq!(body["model"].as_str().unwrap().as_bytes(), MODEL.as_bytes());
                assert_eq!(body["max_tokens"], max_tokens);
                assert_eq!(body["stream"], true);
                if max_tokens == 128 {
                    let messages = body["messages"].to_string();
                    assert!(!messages.contains(CONTEXT));
                    assert!(!messages.contains(INSTRUCTIONS));
                }
                send_complete(&mut chat).await;
            }
        });

        assert_eq!(
            connection.models().await.unwrap(),
            [MODEL.to_string(), OTHER_MODEL.to_string()],
        );
        let provider = provider(&connection);
        assert_complete(provider.stream(request()).await.unwrap()).await;
        provider.verify().await.unwrap();
        server.await.unwrap();
    })
    .await;
}

async fn start_ollama_chat() -> (LlmEventStream, TcpStream) {
    tokio::time::timeout(Duration::from_secs(5), async {
        let listener = listen().await;
        let provider = provider(&connect(&listener, LocalAnswerProfile::Ollama, None));
        let stream = provider.stream(request()).await.unwrap();
        let (mut status, _) = accept(&listener, "GET /api/status HTTP/1.1", None).await;
        send_json(&mut status, json!({"cloud": {"disabled": true}})).await;
        let (chat, _) = accept(&listener, "POST /v1/chat/completions HTTP/1.1", None).await;
        (stream, chat)
    })
    .await
    .expect("local Ollama request did not reach the fixture")
}

async fn advance_clock(seconds: u64) {
    // Keep real time running whenever the in-process sockets are exchanging data.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(seconds)).await;
    tokio::time::resume();
}

#[tokio::test]
async fn ollama_waits_for_cold_headers_and_text_then_limits_stream_inactivity() {
    let (mut stream, mut chat) = start_ollama_chat().await;
    advance_clock(11).await;
    send_sse(&mut chat, USAGE, USAGE.len() + 2 * DELTA.len() + DONE.len()).await;
    assert!(matches!(stream.recv().await, Some(Ok(LlmEvent::Usage(_)))));

    advance_clock(16).await;
    chat.write_all(DELTA.as_bytes()).await.unwrap();
    assert_eq!(
        stream.recv().await,
        Some(Ok(LlmEvent::TextDelta("Ответ".into())))
    );

    advance_clock(12).await;
    chat.write_all(DELTA.as_bytes()).await.unwrap();
    assert_eq!(
        stream.recv().await,
        Some(Ok(LlmEvent::TextDelta("Ответ".into())))
    );

    advance_clock(16).await;
    assert_eq!(
        stream.recv().await,
        Some(Err(LocalAnswerError::TimedOut.into()))
    );
    assert_eq!(stream.recv().await, None);
}

#[tokio::test]
async fn ollama_metadata_does_not_extend_the_cold_start_window() {
    let (mut stream, mut chat) = start_ollama_chat().await;
    send_sse(&mut chat, USAGE, 2 * USAGE.len() + DELTA.len()).await;
    assert!(matches!(stream.recv().await, Some(Ok(LlmEvent::Usage(_)))));

    advance_clock(28).await;
    chat.write_all(USAGE.as_bytes()).await.unwrap();
    assert!(matches!(stream.recv().await, Some(Ok(LlmEvent::Usage(_)))));

    advance_clock(3).await;
    assert_eq!(
        stream.recv().await,
        Some(Err(LocalAnswerError::TimedOut.into()))
    );
    assert_eq!(stream.recv().await, None);
}

#[tokio::test]
async fn other_local_adapters_keep_the_standard_first_response_deadline() {
    for profile in [
        LocalAnswerProfile::LmStudio,
        LocalAnswerProfile::LlamaServer,
    ] {
        let listener = listen().await;
        let provider = provider(&connect(&listener, profile, None));
        let mut stream = provider.stream(request()).await.unwrap();
        let (_chat, _) = tokio::time::timeout(
            Duration::from_secs(5),
            accept(&listener, "POST /v1/chat/completions HTTP/1.1", None),
        )
        .await
        .expect("local chat request did not reach the fixture");
        advance_clock(11).await;
        assert_eq!(
            stream.recv().await,
            Some(Err(LocalAnswerError::TimedOut.into()))
        );
        assert_eq!(stream.recv().await, None);
    }
}

#[tokio::test]
async fn ollama_blocks_generation_when_cloud_is_enabled() {
    within(async {
        let listener = listen().await;
        let connection = connect(&listener, LocalAnswerProfile::Ollama, None);
        let server = tokio::spawn(async move {
            let (mut socket, _) = accept(&listener, "GET /api/status HTTP/1.1", None).await;
            send_json(&mut socket, json!({"cloud": {"disabled": false}})).await;
            listener
        });
        let provider = provider(&connection);
        assert_open_error(
            provider.stream(request()).await,
            LocalAnswerError::CloudEnabled,
        )
        .await;
        let listener = server.await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(100), listener.accept())
                .await
                .is_err()
        );
    })
    .await;
}

#[tokio::test]
async fn catalog_rejects_a_whitespace_only_model_id_without_returning_partial_results() {
    within(async {
        for (profile, path, body) in [
            (
                LocalAnswerProfile::LmStudio,
                "GET /v1/models HTTP/1.1",
                json!({"data": [{"id":MODEL}, {"id":"  "}]}),
            ),
            (
                LocalAnswerProfile::Ollama,
                "GET /api/tags HTTP/1.1",
                json!({"models": [{"model":MODEL}, {"model":"\u{2003}"}]}),
            ),
        ] {
            let listener = listen().await;
            let connection = connect(&listener, profile, None);
            let serve = async {
                let (mut socket, _) = accept(&listener, path, None).await;
                send_json(&mut socket, body).await;
            };
            let ((), models) = tokio::join!(serve, connection.models());
            assert_eq!(models, Err(LocalAnswerError::MalformedResponse));
        }
    })
    .await;
}

#[tokio::test]
async fn keyed_loopback_rejects_reflected_key_before_model_selection() {
    within(async {
        let listener = listen().await;
        let connection = connect(&listener, LocalAnswerProfile::LmStudio, Some(KEY));
        let server = tokio::spawn(async move {
            let (mut socket, _) = accept(&listener, "GET /v1/models HTTP/1.1", Some(BEARER)).await;
            send_json(
                &mut socket,
                json!({"data": [{"id": MODEL}, {"id": format!("model-{KEY}")}]}),
            )
            .await;
        });
        assert_eq!(
            connection.models().await,
            Err(LocalAnswerError::MalformedResponse)
        );
        server.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn keyed_loopback_rejects_reflected_key_across_answer_deltas() {
    within(async {
        let listener = listen().await;
        let connection = connect(&listener, LocalAnswerProfile::LlamaServer, Some(KEY));
        let server = tokio::spawn(async move {
            let (mut socket, _) = accept(
                &listener,
                "POST /v1/chat/completions HTTP/1.1",
                Some(BEARER),
            )
            .await;
            let (prefix, suffix) = KEY.split_at(8);
            let first = DELTA.replace("Ответ", &format!("Ответ {prefix}"));
            let second = DELTA.replace("Ответ", suffix);
            let body = [first.as_str(), second.as_str(), STOP, DONE].concat();
            send_sse(&mut socket, &body, body.len()).await;
        });
        let mut stream = provider(&connection).stream(request()).await.unwrap();
        assert_eq!(
            stream.recv().await,
            Some(Ok(LlmEvent::TextDelta("Ответ ".into())))
        );
        assert_open_error(Ok(stream), LocalAnswerError::MalformedStream).await;
        server.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn local_chat_and_catalog_do_not_follow_redirects() {
    within(async {
        let listener = listen().await;
        let redirected = listen().await;
        let location = format!(
            "Location: http://{}/other\r\n",
            redirected.local_addr().unwrap()
        );
        let connection = connect(&listener, LocalAnswerProfile::LmStudio, Some(KEY));
        let server = tokio::spawn(async move {
            for path in [
                "GET /v1/models HTTP/1.1",
                "POST /v1/chat/completions HTTP/1.1",
            ] {
                let (mut socket, _) = accept(&listener, path, Some(BEARER)).await;
                respond(&mut socket, 307, &location, "", 0).await;
            }
        });

        tokio::select! {
            result = connection.models() => {
                assert_eq!(result, Err(LocalAnswerError::Rejected { status: 307 }));
            }
            result = redirected.accept() => panic!("catalog followed a redirect: {result:?}"),
        }

        let provider = provider(&connection);
        tokio::select! {
            () = async {
                assert_open_error(
                    provider.stream(request()).await,
                    LocalAnswerError::Rejected { status: 307 },
                ).await;
            } => {}
            result = redirected.accept() => panic!("chat followed a redirect: {result:?}"),
        }
        server.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn local_chat_requires_stop_and_done_and_refuses_tool_calls() {
    let tool_call = "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"tool\"}}]},\"finish_reason\":null}]}\n\n";
    for (last_frame, error) in [
        (DONE, LocalAnswerError::Interrupted),
        (STOP, LocalAnswerError::Interrupted),
        (tool_call, LocalAnswerError::MalformedStream),
    ] {
        within(async {
            let listener = listen().await;
            let connection = connect(&listener, LocalAnswerProfile::LlamaServer, None);
            let server = tokio::spawn(async move {
                let (mut chat, _) =
                    accept(&listener, "POST /v1/chat/completions HTTP/1.1", None).await;
                let body = [DELTA, last_frame].concat();
                send_sse(&mut chat, &body, body.len()).await;
            });

            let provider = provider(&connection);
            let mut stream = provider.stream(request()).await.unwrap();
            assert_eq!(
                stream.recv().await,
                Some(Ok(LlmEvent::TextDelta("Ответ".into()))),
            );
            assert_open_error(Ok(stream), error).await;
            server.await.unwrap();
        })
        .await;
    }
}

#[tokio::test]
async fn local_chat_cancel_releases_active_transport_and_allows_a_new_request() {
    within(async {
        let listener = listen().await;
        let connection = connect(&listener, LocalAnswerProfile::LlamaServer, None);
        let server = tokio::spawn(async move {
            let (mut socket, _) =
                accept(&listener, "POST /v1/chat/completions HTTP/1.1", None).await;
            send_sse(&mut socket, DELTA, DELTA.len() + STOP.len() + DONE.len()).await;
            match socket.read(&mut [0; 1]).await {
                Ok(0) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
                    ) => {}
                result => panic!("cancelled local request retained its connection: {result:?}"),
            }

            let (mut socket, _) =
                accept(&listener, "POST /v1/chat/completions HTTP/1.1", None).await;
            send_complete(&mut socket).await;
        });

        let provider = provider(&connection);
        let mut first = provider.stream(request()).await.unwrap();
        assert_eq!(
            first.recv().await,
            Some(Ok(LlmEvent::TextDelta("Ответ".into()))),
        );
        provider.cancel_all().await;
        assert_eq!(first.recv().await, Some(Err(LlmError::Cancelled)));
        assert_eq!(first.recv().await, None);
        assert_complete(provider.stream(request()).await.unwrap()).await;
        server.await.unwrap();
    })
    .await;
}
