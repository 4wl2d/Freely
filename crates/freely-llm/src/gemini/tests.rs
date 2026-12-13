use super::{GeminiConfiguration, GeminiError, GeminiModel, GeminiProvider};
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

const KEY: &str = "fixture-gemini-key";
const MODEL: &str = "gemini-fixture-2026";
const MODEL_NAME: &str = "models/gemini-fixture-2026";
const STREAM: &str = "/v1beta/models/gemini-fixture-2026:streamGenerateContent";
const CATALOG: &str = "/v1beta/models";
const INSTRUCTIONS: &str = "Use a short answer.";
const CONTEXT: &str = "Текст встречи";
const ANSWER: &str = "Ответ Gemini";

async fn within(test: impl Future<Output = ()>) {
    tokio::time::timeout(Duration::from_secs(6), test)
        .await
        .expect("Gemini loopback fixture timed out");
}

async fn listen() -> TcpListener {
    TcpListener::bind("127.0.0.1:0").await.unwrap()
}

fn provider(listener: &TcpListener, model: &str, key: Option<&str>) -> GeminiProvider {
    GeminiProvider::with_test_origin(
        Arc::new(InMemoryCredentialStore::new(key.map(str::to_owned))),
        GeminiConfiguration::new(model),
        Arc::new(SharedRequestBudget::default()),
        &format!("http://{}", listener.local_addr().unwrap()),
    )
}

fn request() -> LlmRequest {
    LlmRequest::new(INSTRUCTIONS, CONTEXT, 50, "fixture-session")
}

struct Exchange {
    socket: TcpStream,
    query: HashMap<String, String>,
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
            assert!(!request_line[1].contains(KEY));
            let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
            assert!(!query.contains_key("key"));
            let headers: HashMap<_, _> = lines
                .map(|line| {
                    let (key, value) = line.split_once(':').unwrap();
                    (key.to_ascii_lowercase(), value.trim())
                })
                .collect();
            assert_eq!(headers["x-goog-api-key"], KEY);
            assert!(!headers.contains_key("authorization"));
            assert!(!headers.contains_key("x-api-key"));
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
                return Self {
                    socket,
                    query,
                    body,
                };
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

fn sse(value: Value) -> String {
    format!("data: {value}\r\n\r\n")
}

fn text_frame() -> String {
    sse(json!({
        "candidates": [{
            "index": 0,
            "content": {
                "role": "model",
                "parts": [
                    {"thought": true, "text": "private fixture reasoning"},
                    {"text": ANSWER},
                ],
            },
        }],
        "usageMetadata": {"promptTokenCount": 22, "candidatesTokenCount": 2, "totalTokenCount": 24},
    }))
}

fn terminal_frame() -> String {
    sse(json!({
        "candidates": [{"index": 0, "finishReason": "STOP"}],
        "usageMetadata": {
            "promptTokenCount": 22,
            "candidatesTokenCount": 7,
            "cachedContentTokenCount": 3,
            "thoughtsTokenCount": 3,
            "totalTokenCount": 32,
        },
    }))
}

async fn expect_answer(mut stream: LlmEventStream) {
    assert_eq!(
        stream.recv().await,
        Some(Ok(LlmEvent::TextDelta(ANSWER.into()))),
    );
    assert!(matches!(
        stream.recv().await,
        Some(Ok(LlmEvent::Usage(LlmUsage {
            input_tokens: Some(22),
            output_tokens: Some(7),
            total_tokens: Some(32),
            ..
        }))),
    ));
    assert_eq!(stream.recv().await, Some(Ok(LlmEvent::Completed)));
    assert_eq!(stream.recv().await, None);
}

async fn first_error(opened: Result<LlmEventStream, LlmError>, expected: GeminiError) {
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
    assert_eq!(error, LlmError::Gemini(expected));
}

#[tokio::test]
async fn gemini_sends_exact_header_authenticated_stream_requests_and_cumulative_usage() {
    within(async {
        let listener = listen().await;
        let full = provider(&listener, MODEL_NAME, Some(KEY));
        let bare = provider(&listener, MODEL, Some(KEY));
        let server = async {
            for max_tokens in [1024, 4096] {
                let mut exchange = Exchange::accept(&listener, "POST", STREAM).await;
                assert_eq!(
                    exchange.query,
                    HashMap::from([("alt".into(), "sse".into())])
                );
                assert_eq!(
                    exchange.body,
                    json!({
                        "systemInstruction": {"parts": [{"text": INSTRUCTIONS}]},
                        "contents": [{"role": "user", "parts": [{"text": CONTEXT}]}],
                        "generationConfig": {"candidateCount": 1, "maxOutputTokens": max_tokens},
                    }),
                );
                let body = [text_frame(), terminal_frame()].concat();
                exchange.stream(&body, body.len()).await;
            }
        };
        let client = async {
            expect_answer(full.stream(request()).await.unwrap()).await;
            let mut detailed = request();
            detailed.detailed = true;
            expect_answer(bare.stream(detailed).await.unwrap()).await;
        };
        tokio::join!(server, client);
    })
    .await;
}

#[tokio::test]
async fn gemini_does_not_publish_reflected_credentials() {
    within(async {
        let listener = listen().await;
        let provider = provider(&listener, MODEL_NAME, Some(KEY));
        let server = tokio::spawn(async move {
            let mut exchange = Exchange::accept(&listener, "POST", STREAM).await;
            let body = [text_frame().replace(ANSWER, KEY), terminal_frame()].concat();
            exchange.stream(&body, body.len()).await;
        });
        first_error(
            provider.stream(request()).await,
            GeminiError::MalformedStream,
        )
        .await;
        server.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn gemini_rejects_invalid_model_paths_unconfirmed_images_and_missing_keys_without_dialling() {
    within(async {
        let listener = listen().await;
        let no_key = provider(&listener, MODEL_NAME, None);
        let mut image = request();
        image.image = Some(LlmImage::new(
            vec![137, 80, 78, 71, 13, 10, 26, 10],
            LlmImageFormat::Png,
        ));
        tokio::select! {
            () = async {
                for name in ["models/../other", "models/name%2Fother", "models/extra/name", ""] {
                    let invalid = provider(&listener, name, Some(KEY));
                    first_error(invalid.stream(request()).await, GeminiError::InvalidConfiguration).await;
                }
                first_error(no_key.stream(image).await, GeminiError::UnsupportedImage).await;
                first_error(no_key.stream(request()).await, GeminiError::MissingCredential).await;
            } => {}
            result = listener.accept() => panic!("invalid Gemini request reached the server: {result:?}"),
        }
    })
    .await;
}

#[tokio::test]
async fn gemini_preserves_partial_text_but_requires_a_single_finished_candidate() {
    let second_candidate = sse(json!({
        "candidates": [
            {"index": 0, "finishReason": "STOP"},
            {"index": 1, "finishReason": "STOP"},
        ],
    }));
    for (next, error) in [
        ("", GeminiError::Interrupted),
        (second_candidate.as_str(), GeminiError::MalformedStream),
    ] {
        let body = format!("{}{next}", text_frame());
        within(async {
            let listener = listen().await;
            let provider = provider(&listener, MODEL_NAME, Some(KEY));
            let server = async {
                let mut exchange = Exchange::accept(&listener, "POST", STREAM).await;
                exchange.stream(&body, body.len()).await;
            };
            let client = async {
                let mut stream = provider.stream(request()).await.unwrap();
                assert_eq!(
                    stream.recv().await,
                    Some(Ok(LlmEvent::TextDelta(ANSWER.into()))),
                );
                first_error(Ok(stream), error).await;
            };
            tokio::join!(server, client);
        })
        .await;
    }
}

#[tokio::test]
async fn gemini_http_errors_do_not_retry_or_follow_redirects() {
    within(async {
        let listener = listen().await;
        let redirected = listen().await;
        let location = format!(
            "Location: http://{}/elsewhere\r\n",
            redirected.local_addr().unwrap()
        );
        let provider = provider(&listener, MODEL_NAME, Some(KEY));
        let invalid_key = r#"{"error":{"message":"fixture raw message","details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","domain":"googleapis.com","reason":"API_KEY_INVALID"}]}}"#;
        let cases = [
            (
                400,
                "Content-Type: application/json\r\n",
                invalid_key,
                GeminiError::Unauthorized { status: 400 },
            ),
            (401, "", "", GeminiError::Unauthorized { status: 401 }),
            (
                307,
                location.as_str(),
                "",
                GeminiError::Rejected { status: 307 },
            ),
            (503, "", "", GeminiError::Unavailable { status: 503 }),
            (
                429,
                "Retry-After: 30\r\n",
                "",
                GeminiError::RateLimited {
                    retry_after: Some(30.0),
                },
            ),
        ];
        let server = async {
            for (status, headers, body, _) in &cases {
                let mut exchange = Exchange::accept(&listener, "POST", STREAM).await;
                exchange.send(*status, headers, body, body.len()).await;
            }
        };
        let client = async {
            for (_, _, _, error) in &cases {
                first_error(provider.stream(request()).await, error.clone()).await;
            }
        };
        tokio::select! {
            ((), ()) = async { tokio::join!(server, client) } => {}
            result = redirected.accept() => panic!("Gemini followed a redirect: {result:?}"),
        }
    })
    .await;
}

#[tokio::test]
async fn gemini_cancel_closes_the_stream_and_allows_reuse() {
    within(async {
        let listener = listen().await;
        let provider = provider(&listener, MODEL_NAME, Some(KEY));
        let server = async {
            let prefix = text_frame();
            let terminal = terminal_frame();
            let mut active = Exchange::accept(&listener, "POST", STREAM).await;
            active.stream(&prefix, prefix.len() + terminal.len()).await;
            match active.socket.read(&mut [0; 1]).await {
                Ok(0) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
                    ) => {}
                result => panic!("cancelled Gemini request retained its socket: {result:?}"),
            }

            let mut next = Exchange::accept(&listener, "POST", STREAM).await;
            let body = [prefix, terminal].concat();
            next.stream(&body, body.len()).await;
        };
        let client = async {
            let mut stream = provider.stream(request()).await.unwrap();
            assert_eq!(
                stream.recv().await,
                Some(Ok(LlmEvent::TextDelta(ANSWER.into()))),
            );
            provider.cancel_all().await;
            assert_eq!(stream.recv().await, Some(Err(LlmError::Cancelled)));
            assert_eq!(stream.recv().await, None);
            expect_answer(provider.stream(request()).await.unwrap()).await;
        };
        tokio::join!(server, client);
    })
    .await;
}

fn model(name: &str, display: &str, methods: &[&str]) -> Value {
    json!({
        "name": name,
        "displayName": display,
        "supportedGenerationMethods": methods,
    })
}

async fn page(listener: &TcpListener, token: Option<&str>, body: Value) {
    let exchange = Exchange::accept(listener, "GET", CATALOG).await;
    assert!(exchange.body.is_null());
    assert_eq!(exchange.query["pageSize"], "100");
    assert_eq!(exchange.query.get("pageToken").map(String::as_str), token);
    assert_eq!(exchange.query.len(), if token.is_some() { 2 } else { 1 });
    exchange.json(body).await;
}

#[tokio::test]
async fn gemini_catalog_preserves_full_names_and_filters_non_generation_models() {
    const TOKEN: &str = "opaque/fixture+=continuation";
    const SECOND: &str = "models/gemini-other-2026";
    within(async {
        let listener = listen().await;
        let provider = provider(&listener, MODEL_NAME, Some(KEY));
        let server = async {
            page(
                &listener,
                None,
                json!({
                    "models": [
                        model(MODEL_NAME, "Модель Gemini", &["generateContent", "countTokens"]),
                        model("models/embedding-fixture", "Embedding", &["embedContent"]),
                    ],
                    "nextPageToken": TOKEN,
                }),
            )
            .await;
            page(
                &listener,
                Some(TOKEN),
                json!({"models": [model(SECOND, "Other", &["generateContent"])]}),
            )
            .await;
        };
        let ((), items) = tokio::join!(server, provider.models());
        let items = items.unwrap();
        assert_eq!(
            items
                .iter()
                .map(|item| (item.id.as_str(), item.display_name.as_str()))
                .collect::<Vec<_>>(),
            [(MODEL_NAME, "Модель Gemini"), (SECOND, "Other")],
        );
    })
    .await;
}

#[tokio::test]
async fn gemini_catalog_rejects_a_repeated_page_token() {
    const TOKEN: &str = "fixture-repeat";
    within(async {
        let listener = listen().await;
        let provider = provider(&listener, MODEL_NAME, Some(KEY));
        let server = async {
            for (query, id) in [(None, MODEL_NAME), (Some(TOKEN), "models/gemini-new-id")] {
                page(
                    &listener,
                    query,
                    json!({"models": [model(id, "Model", &["generateContent"])], "nextPageToken": TOKEN}),
                )
                .await;
            }
        };
        let ((), items): ((), Result<Vec<GeminiModel>, GeminiError>) =
            tokio::join!(server, provider.models());
        assert!(matches!(items, Err(GeminiError::MalformedCatalog)));
    })
    .await;
}
