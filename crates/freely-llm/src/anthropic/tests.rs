use super::{AnthropicConfiguration, AnthropicError, AnthropicMessagesProvider, AnthropicModel};
use crate::{
    InMemoryCredentialStore, LlmError, LlmEvent, LlmEventStream, LlmImage, LlmImageFormat,
    LlmProviding, LlmRequest, LlmUsage, SharedRequestBudget,
};
use serde_json::{json, Value};
use std::{collections::HashMap, future::Future, io::ErrorKind, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use url::Url;

const KEY: &str = "fixture-key";
const MODEL: &str = "Claude:FineTune:Cafe\u{301}:V1";
const INSTRUCTIONS: &str = "Keep the answer short.";
const CONTEXT: &str = "Контекст встречи";
const ANSWER: &str = "Короткий ответ";

async fn within(test: impl Future<Output = ()>) {
    tokio::time::timeout(Duration::from_secs(6), test)
        .await
        .expect("Anthropic loopback fixture timed out");
}

fn provider(listener: &TcpListener, key: Option<&str>) -> AnthropicMessagesProvider {
    AnthropicMessagesProvider::with_test_origin(
        Arc::new(InMemoryCredentialStore::new(key.map(str::to_owned))),
        AnthropicConfiguration::new(MODEL),
        Arc::new(SharedRequestBudget::default()),
        &format!("http://{}", listener.local_addr().unwrap()),
    )
}

async fn setup() -> (TcpListener, AnthropicMessagesProvider) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = provider(&listener, Some(KEY));
    (listener, provider)
}

fn request() -> LlmRequest {
    LlmRequest::new(INSTRUCTIONS, CONTEXT, 50, "fixture-session")
}

struct Exchange {
    socket: TcpStream,
    url: Url,
    body: Value,
}

impl Exchange {
    async fn accept(listener: &TcpListener, expected_method: &str, expected_path: &str) -> Self {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut buffer = [0; 1024];
        loop {
            let count = socket.read(&mut buffer).await.unwrap();
            assert!(count > 0 && request.len() + count <= 16_384);
            request.extend_from_slice(&buffer[..count]);
            let Some(end) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n") else {
                continue;
            };
            let mut lines = std::str::from_utf8(&request[..end]).unwrap().lines();
            let request_line: Vec<_> = lines.next().unwrap().split(' ').collect();
            assert_eq!(request_line.len(), 3);
            assert_eq!(request_line[0], expected_method);
            assert!(request_line[1].starts_with('/'));
            assert_eq!(request_line[2], "HTTP/1.1");
            let url = Url::parse(&format!("http://fixture.invalid{}", request_line[1])).unwrap();
            assert_eq!(url.path(), expected_path);
            let headers: HashMap<_, _> = lines
                .map(|line| {
                    let (key, value) = line.split_once(':').unwrap();
                    (key.to_ascii_lowercase(), value.trim())
                })
                .collect();
            assert_eq!(headers["authorization"], "Bearer fixture-key");
            assert!(!headers.contains_key("x-api-key"));
            assert_eq!(headers["anthropic-version"], "2026-10-21");
            let length = headers
                .get("content-length")
                .map_or(0, |value| value.parse::<usize>().unwrap());
            let start = end + 4;
            if request.len() >= start + length {
                let body = if length == 0 {
                    Value::Null
                } else {
                    assert_eq!(headers["content-type"], "application/json");
                    serde_json::from_slice(&request[start..start + length]).unwrap()
                };
                return Self { socket, url, body };
            }
        }
    }

    async fn stream(&mut self, body: &str, advertised: usize) {
        self.send(200, "Content-Type: text/event-stream\r\n", body, advertised)
            .await;
    }

    async fn json(mut self, data: Value) {
        let body = data.to_string();
        self.send(200, "Content-Type: application/json\r\n", &body, body.len())
            .await;
    }

    async fn send(&mut self, status: u16, headers: &str, body: &str, length: usize) {
        let head = format!(
            "HTTP/1.1 {status} fixture\r\n{headers}Content-Length: {length}\r\nConnection: close\r\n\r\n",
        );
        self.socket.write_all(head.as_bytes()).await.unwrap();
        self.socket.write_all(body.as_bytes()).await.unwrap();
    }
}

fn frame(data: Value) -> String {
    format!(
        "event: {}\r\ndata: {data}\r\n\r\n",
        data["type"].as_str().unwrap()
    )
}

fn prefix() -> String {
    [
        frame(json!({
            "type": "message_start",
            "message": {
                "id": "msg_fixture",
                "type": "message",
                "model": MODEL,
                "role": "assistant",
                "content": [],
                "stop_reason": null,
                "stop_sequence": null,
                "usage": {
                    "input_tokens": 18,
                    "output_tokens": 1,
                    "cache_creation_input_tokens": 4,
                    "cache_read_input_tokens": 9,
                },
            },
        })),
        frame(json!({
            "type": "content_block_start",
            "index": 0,
            "content_block": {"type": "text", "text": ""},
        })),
        frame(json!({"type": "ping"})),
        frame(json!({
            "type": "content_block_delta",
            "index": 0,
            "delta": {"type": "text_delta", "text": ANSWER},
        })),
    ]
    .concat()
}

fn suffix() -> String {
    [
        frame(json!({"type": "content_block_stop", "index": 0})),
        frame(json!({
            "type": "message_delta",
            "delta": {"stop_reason": null, "stop_sequence": null},
            "usage": {"output_tokens": 4},
        })),
        frame(json!({
            "type": "message_delta",
            "delta": {"stop_reason": "end_turn", "stop_sequence": null},
            "usage": {"output_tokens": 7},
        })),
        frame(json!({"type": "message_stop"})),
    ]
    .concat()
}

async fn expect_answer(mut stream: LlmEventStream) {
    assert_eq!(
        stream.recv().await,
        Some(Ok(LlmEvent::TextDelta(ANSWER.into()))),
    );
    let usage = stream.recv().await;
    assert!(matches!(
        usage,
        Some(Ok(LlmEvent::Usage(LlmUsage {
            input_tokens: Some(31),
            output_tokens: Some(7),
            total_tokens: Some(38),
            ..
        }))),
    ));
    assert_eq!(stream.recv().await, Some(Ok(LlmEvent::Completed)));
    assert_eq!(stream.recv().await, None);
}

async fn first_error(opened: Result<LlmEventStream, LlmError>, expected: AnthropicError) {
    let error = match opened {
        Err(error) => error,
        Ok(mut stream) => {
            let error = stream
                .recv()
                .await
                .expect("terminal stream error")
                .unwrap_err();
            assert_eq!(stream.recv().await, None);
            error
        }
    };
    assert_eq!(error, LlmError::Anthropic(expected));
}

#[tokio::test]
async fn anthropic_sends_an_exact_model_id_and_api_key_request_and_streams_usage() {
    within(async {
        let (listener, provider) = setup().await;
        let server = tokio::spawn(async move {
            for max_tokens in [1024, 4096] {
                let mut exchange = Exchange::accept(&listener, "POST", "/v1/messages").await;
                assert!(exchange.url.query().is_none());
                assert_eq!(
                    exchange.body["model"].as_str().unwrap().as_bytes(),
                    MODEL.as_bytes()
                );
                assert_eq!(
                    exchange.body,
                    json!({
                        "model": MODEL,
                        "system": INSTRUCTIONS,
                        "messages": [{"role": "user", "content": CONTEXT}],
                        "max_tokens": max_tokens,
                        "stream": true,
                    }),
                );
                let complete = [prefix(), suffix()].concat();
                exchange.stream(&complete, complete.len()).await;
            }
        });

        for detailed in [false, true] {
            let mut request = request();
            request.detailed = detailed;
            expect_answer(provider.stream(request).await.unwrap()).await;
        }
        server.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn anthropic_does_not_publish_reflected_credentials() {
    within(async {
        let (listener, provider) = setup().await;
        let server = tokio::spawn(async move {
            let mut exchange = Exchange::accept(&listener, "POST", "/v1/messages").await;
            let body = [prefix().replace(ANSWER, KEY), suffix()].concat();
            exchange.stream(&body, body.len()).await;
        });
        first_error(
            provider.stream(request()).await,
            AnthropicError::MalformedStream,
        )
        .await;
        server.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn anthropic_rejects_unconfirmed_images_and_missing_keys_before_dialling() {
    within(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let provider = provider(&listener, None);
        let mut image_request = request();
        image_request.image = Some(LlmImage::new(
            vec![137, 80, 78, 71, 13, 10, 26, 10],
            LlmImageFormat::Png,
        ));
        tokio::select! {
            () = async {
                first_error(provider.stream(image_request).await, AnthropicError::UnsupportedImage).await;
                first_error(provider.stream(request()).await, AnthropicError::MissingCredential).await;
            } => {}
            result = listener.accept() => panic!("unapproved Anthropic request reached the server: {result:?}"),
        }
    })
    .await;
}

#[tokio::test]
async fn anthropic_keeps_partial_text_when_eof_or_invalid_lifecycle_interrupts() {
    let premature_stop = frame(json!({"type": "message_stop"}));
    for (following, error) in [
        ("", AnthropicError::Interrupted),
        (premature_stop.as_str(), AnthropicError::MalformedStream),
    ] {
        let body = format!("{}{following}", prefix());
        within(async {
            let (listener, provider) = setup().await;
            let server = tokio::spawn(async move {
                let mut exchange = Exchange::accept(&listener, "POST", "/v1/messages").await;
                exchange.stream(&body, body.len()).await;
                listener
            });
            let mut stream = provider.stream(request()).await.unwrap();
            assert_eq!(
                stream.recv().await,
                Some(Ok(LlmEvent::TextDelta(ANSWER.into()))),
            );
            first_error(Ok(stream), error).await;
            let _listener = server.await.unwrap();
        })
        .await;
    }
}

#[tokio::test]
async fn anthropic_reports_http_failures_without_retrying_generation() {
    within(async {
        let (listener, provider) = setup().await;
        let cases = [
            (401, "", AnthropicError::Unauthorized { status: 401 }),
            (503, "", AnthropicError::Unavailable { status: 503 }),
            (
                429,
                "Retry-After: 30\r\n",
                AnthropicError::RateLimited {
                    retry_after: Some(30.0),
                },
            ),
        ];
        let server = async {
            for (status, headers, _) in &cases {
                let mut exchange = Exchange::accept(&listener, "POST", "/v1/messages").await;
                exchange.send(*status, headers, "", 0).await;
            }
        };
        let requests = async {
            for (_, _, error) in &cases {
                first_error(provider.stream(request()).await, error.clone()).await;
            }
        };
        tokio::join!(server, requests);
    })
    .await;
}

#[tokio::test]
async fn anthropic_cancellation_closes_active_transport_and_allows_a_fresh_request() {
    within(async {
        let (listener, provider) = setup().await;
        let server = tokio::spawn(async move {
            let prefix = prefix();
            let suffix = suffix();
            let mut active = Exchange::accept(&listener, "POST", "/v1/messages").await;
            active.stream(&prefix, prefix.len() + suffix.len()).await;
            match active.socket.read(&mut [0; 1]).await {
                Ok(0) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
                    ) => {}
                result => panic!("cancelled Anthropic request retained its socket: {result:?}"),
            }
            let mut next = Exchange::accept(&listener, "POST", "/v1/messages").await;
            let full = [prefix, suffix].concat();
            next.stream(&full, full.len()).await;
        });

        let mut stream = provider.stream(request()).await.unwrap();
        assert_eq!(
            stream.recv().await,
            Some(Ok(LlmEvent::TextDelta(ANSWER.into()))),
        );
        provider.cancel_all().await;
        assert_eq!(stream.recv().await, Some(Err(LlmError::Cancelled)));
        assert_eq!(stream.recv().await, None);
        expect_answer(provider.stream(request()).await.unwrap()).await;
        server.await.unwrap();
    })
    .await;
}

fn catalog(data: &[(&str, &str)], has_more: bool, last_id: Option<&str>) -> Value {
    json!({
        "data": data.iter().map(|(id, display_name)| {
            json!({"id": id, "display_name": display_name, "type": "model"})
        }).collect::<Vec<_>>(),
        "has_more": has_more,
        "first_id": data.first().map(|(id, _)| id),
        "last_id": last_id,
    })
}

async fn page(listener: &TcpListener, after: Option<&str>, body: Value) {
    let exchange = Exchange::accept(listener, "GET", "/v1/models").await;
    assert!(exchange.body.is_null());
    let query: HashMap<_, _> = exchange.url.query_pairs().into_owned().collect();
    assert_eq!(query["limit"], "100");
    assert_eq!(query.get("after_id").map(String::as_str), after);
    assert_eq!(query.len(), if after.is_some() { 2 } else { 1 });
    exchange.json(body).await;
}

#[tokio::test]
async fn anthropic_catalog_preserves_wire_order_and_exact_model_ids_across_pages() {
    const BEFORE: &str = "Claude:FineTune:Café:V1";
    const AFTER: &str = "claude-latest-fixture";
    within(async {
        let (listener, provider) = setup().await;
        let server = async {
            page(
                &listener,
                None,
                catalog(
                    &[(BEFORE, "First"), (MODEL, "Вторая модель")],
                    true,
                    Some(MODEL),
                ),
            )
            .await;
            page(
                &listener,
                Some(MODEL),
                catalog(&[(AFTER, "Third")], false, Some(AFTER)),
            )
            .await;
        };
        let ((), models) = tokio::join!(server, provider.models());
        let models = models.unwrap();
        assert_eq!(
            models,
            [
                AnthropicModel {
                    id: BEFORE.into(),
                    display_name: "First".into()
                },
                AnthropicModel {
                    id: MODEL.into(),
                    display_name: "Вторая модель".into()
                },
                AnthropicModel {
                    id: AFTER.into(),
                    display_name: "Third".into()
                },
            ],
        );
    })
    .await;
}

#[tokio::test]
async fn anthropic_catalog_rejects_non_progressing_and_inconsistent_cursors() {
    within(async {
        let (listener, provider) = setup().await;
        let server = async {
            page(
                &listener,
                None,
                catalog(&[(MODEL, "First")], true, Some(MODEL)),
            )
            .await;
            page(
                &listener,
                Some(MODEL),
                catalog(&[(MODEL, "Repeat")], true, Some(MODEL)),
            )
            .await;
            page(
                &listener,
                None,
                catalog(&[(MODEL, "First")], true, Some("other-model")),
            )
            .await;
        };
        let requests = async {
            for _ in 0..2 {
                assert_eq!(
                    provider.models().await,
                    Err(AnthropicError::MalformedCatalog)
                );
            }
        };
        tokio::join!(server, requests);
    })
    .await;
}
