use crate::image_probe;
use crate::{
    CredentialStoreError, CredentialStoring, DesktopApiAnswerConnection, InMemoryCredentialStore,
    LlmError, LlmEvent, LlmEventStream, LlmImage, LlmImageFormat, LlmProviding, LlmRequest,
    LlmUsage, OpenAiConfiguration, OpenAiError, OpenAiResponsesProvider, SharedRequestBudget,
    XaiError, XaiResponsesProvider,
};
use base64::Engine as _;
use freely_storage::{ApiAnswerProvider, ApiAnswerSettings};
use serde_json::{json, Value};
use std::future::Future;
use std::io::ErrorKind;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

const API_KEY: &str = "fixture-openai-key";
const MODEL: &str = "fine:Tune:Cafe\u{301}:V1";
const INSTRUCTIONS: &str = "Use a short answer.";
const CONTEXT: &str = "Вопрос о встрече";
const DELTA: &[u8] = "event: response.output_text.delta\r\ndata: {\"type\":\"response.output_text.delta\",\"sequence_number\":1,\"delta\":\"Ответ\"}\r\n\r\n".as_bytes();
const COMPLETED: &[u8] = b"event: response.completed\ndata: {\"type\":\"response.completed\",\"sequence_number\":2,\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":18,\"output_tokens\":3,\"total_tokens\":21}}}\n\n";

async fn within(fixture: impl Future<Output = ()>) {
    tokio::time::timeout(Duration::from_secs(5), fixture)
        .await
        .expect("OpenAI local transport fixture timed out");
}

async fn listen() -> TcpListener {
    TcpListener::bind("127.0.0.1:0").await.unwrap()
}

fn provider(listener: &TcpListener) -> OpenAiResponsesProvider {
    OpenAiResponsesProvider::with_test_endpoint(
        Arc::new(InMemoryCredentialStore::new(Some(API_KEY.into()))),
        OpenAiConfiguration::new(MODEL),
        Arc::new(SharedRequestBudget::default()),
        format!("http://{}/v1/responses", listener.local_addr().unwrap()),
    )
}

fn request() -> LlmRequest {
    LlmRequest::new(INSTRUCTIONS, CONTEXT, 50, "fixture-session")
}

async fn stream(provider: &OpenAiResponsesProvider) -> LlmEventStream {
    provider.stream(request()).await.unwrap()
}

async fn accept_request(listener: &TcpListener) -> (TcpStream, Value) {
    let (mut socket, _) = listener.accept().await.unwrap();
    let mut request = Vec::new();
    let mut buffer = [0; 1024];
    loop {
        let count = socket.read(&mut buffer).await.unwrap();
        assert!(count > 0 && request.len() + count <= 8_192);
        request.extend_from_slice(&buffer[..count]);
        let Some(end) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n") else {
            continue;
        };
        let headers = std::str::from_utf8(&request[..end]).unwrap();
        assert_eq!(headers.lines().next(), Some("POST /v1/responses HTTP/1.1"));
        let header = |name: &str| {
            headers.lines().find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case(name).then(|| value.trim())
            })
        };
        assert_eq!(header("authorization"), Some("Bearer fixture-openai-key"));
        let body_start = end + 4;
        let body_length = header("content-length").unwrap().parse::<usize>().unwrap();
        if request.len() >= body_start + body_length {
            let body = serde_json::from_slice(&request[body_start..body_start + body_length])
                .expect("OpenAI request body is JSON");
            return (socket, body);
        }
    }
}

async fn respond(socket: &mut TcpStream, status: u16, extra: &str, body: &[u8], length: usize) {
    let head = format!(
        "HTTP/1.1 {status} fixture\r\n{extra}Content-Length: {length}\r\nConnection: close\r\n\r\n",
    );
    socket.write_all(head.as_bytes()).await.unwrap();
    socket.write_all(body).await.unwrap();
}

async fn respond_sse(socket: &mut TcpStream, body: &[u8], length: usize) {
    respond(
        socket,
        200,
        "Content-Type: text/event-stream\r\n",
        body,
        length,
    )
    .await;
}

#[tokio::test]
async fn openai_catalog_uses_the_selected_api_key_and_keeps_order_and_exact_ids() {
    within(async {
        let data = [
            (
                json!({"object": "list", "data": [{"id": MODEL}, {"id": "gpt-example"}]}),
                Ok(vec![MODEL.to_owned(), "gpt-example".into()]),
            ),
            (
                json!({"object": "list", "data": [{"id": MODEL}, {"id": MODEL}]}),
                Err(OpenAiError::MalformedCatalog),
            ),
            (
                json!({"object": "list", "data": [{"id": format!("reflected-{API_KEY}")}]}),
                Err(OpenAiError::MalformedCatalog),
            ),
        ];
        for (body, result) in data {
            let listener = listen().await;
            let provider = provider(&listener);
            let wire = serde_json::to_vec(&body).unwrap();
            let server = tokio::spawn(async move {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let mut line = String::new();
                socket.read_line(&mut line).await.unwrap();
                assert_eq!(line, "GET /v1/models HTTP/1.1\r\n");
                let mut authenticated = false;
                loop {
                    line.clear();
                    assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':') {
                        if name.eq_ignore_ascii_case("authorization") {
                            assert_eq!(value.trim(), format!("Bearer {API_KEY}"));
                            authenticated = true;
                        }
                    }
                }
                assert!(authenticated);
                respond(
                    socket.get_mut(),
                    200,
                    "Content-Type: application/json; charset=utf-8\r\n",
                    &wire,
                    wire.len(),
                )
                .await;
            });
            assert_eq!(provider.models().await, result);
            server.await.unwrap();
        }
    })
    .await;
}

#[tokio::test]
async fn openai_sends_the_exact_model_id_and_api_key_payload_and_streams_text() {
    within(async {
        let listener = listen().await;
        let provider = provider(&listener);
        let server = tokio::spawn(async move {
            let (mut socket, body) = accept_request(&listener).await;
            assert_eq!(body["model"].as_str().unwrap().as_bytes(), MODEL.as_bytes());
            assert_eq!(
                body,
                json!({
                    "model": MODEL,
                    "instructions": INSTRUCTIONS,
                    "input": [{
                        "role": "user",
                        "content": [{"type": "input_text", "text": CONTEXT}],
                    }],
                    "max_output_tokens": 1024,
                    "store": false,
                    "stream": true,
                }),
            );
            let events = [DELTA, COMPLETED].concat();
            respond_sse(&mut socket, &events, events.len()).await;
        });

        let mut stream = stream(&provider).await;
        assert_eq!(
            stream.recv().await,
            Some(Ok(LlmEvent::TextDelta("Ответ".into())))
        );
        assert_eq!(
            stream.recv().await,
            Some(Ok(LlmEvent::Usage(LlmUsage {
                input_tokens: Some(18),
                output_tokens: Some(3),
                total_tokens: Some(21),
                ..LlmUsage::default()
            }))),
        );
        assert_eq!(stream.recv().await, Some(Ok(LlmEvent::Completed)));
        assert_eq!(stream.recv().await, None);
        server.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn responses_do_not_publish_reflected_credentials_across_deltas() {
    within(async {
        let listener = listen().await;
        let provider = provider(&listener);
        let server = tokio::spawn(async move {
            let (mut socket, _) = accept_request(&listener).await;
            let (prefix, suffix) = API_KEY.split_at(10);
            let body = [prefix, suffix]
                .map(|delta| {
                    let frame = json!({"type": "response.output_text.delta", "delta": delta});
                    format!("data: {frame}\n\n")
                })
                .concat();
            respond_sse(&mut socket, body.as_bytes(), body.len()).await;
        });
        let mut events = stream(&provider).await;
        assert_eq!(
            events.recv().await,
            Some(Err(LlmError::OpenAi(OpenAiError::MalformedStream)))
        );
        assert!(events.recv().await.is_none());
        server.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn openai_accepts_a_valid_reply_after_its_image_upload_deadline() {
    within(async {
        let listener = listen().await;
        let mut configuration = OpenAiConfiguration::new(MODEL);
        configuration.vision_supported = true;
        let provider = OpenAiResponsesProvider::with_test_endpoint(
            Arc::new(InMemoryCredentialStore::new(Some(API_KEY.into()))),
            configuration,
            Arc::new(SharedRequestBudget::default()),
            format!("http://{}/v1/responses", listener.local_addr().unwrap()),
        );
        let upload_allowed = Arc::new(AtomicBool::new(true));
        let server_gate = Arc::clone(&upload_allowed);
        let server = tokio::spawn(async move {
            let (mut socket, body) = accept_request(&listener).await;
            assert_eq!(body["input"][0]["content"][1]["type"], "input_image");
            // The whole image has already been received at this point.
            server_gate.store(false, Ordering::Release);
            let events = [DELTA, COMPLETED].concat();
            respond_sse(&mut socket, &events, events.len()).await;
        });
        let png = image_probe::challenge_png([0, 7, 5, 8, 2, 4, 3, 1]).unwrap();
        let mut image_request = request();
        image_request.image = Some(
            LlmImage::new(png, LlmImageFormat::Png)
                .with_admission(Arc::new(move || upload_allowed.load(Ordering::Acquire))),
        );
        let mut stream = provider.stream(image_request).await.unwrap();
        assert_eq!(
            stream.recv().await,
            Some(Ok(LlmEvent::TextDelta("Ответ".into())))
        );
        assert!(matches!(stream.recv().await, Some(Ok(LlmEvent::Usage(_)))));
        assert_eq!(stream.recv().await, Some(Ok(LlmEvent::Completed)));
        server.await.unwrap();
    })
    .await;
}

#[derive(Default)]
struct CountingEmptyStore(AtomicUsize);

impl CredentialStoring for CountingEmptyStore {
    fn load(&self) -> Result<Option<String>, CredentialStoreError> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(None)
    }

    fn save(&self, _credential: &str) -> Result<(), CredentialStoreError> {
        unreachable!()
    }

    fn delete(&self) -> Result<(), CredentialStoreError> {
        unreachable!()
    }
}

#[tokio::test]
async fn openai_requires_vision_before_reading_credentials_and_needs_an_api_key() {
    within(async {
        let store = Arc::new(CountingEmptyStore::default());
        let provider = OpenAiResponsesProvider::new(
            store.clone(),
            OpenAiConfiguration::new(MODEL),
            Arc::new(SharedRequestBudget::default()),
        );
        let mut image_request = request();
        image_request.image = Some(LlmImage::new(
            vec![137, 80, 78, 71, 13, 10, 26, 10],
            LlmImageFormat::Png,
        ));

        assert!(matches!(
            provider.stream(image_request).await,
            Err(LlmError::OpenAi(OpenAiError::UnconfirmedVision)),
        ));
        assert_eq!(store.0.load(Ordering::Relaxed), 0);
        assert!(matches!(
            provider.stream(request()).await,
            Err(LlmError::OpenAi(OpenAiError::MissingCredential)),
        ));
        assert_eq!(store.0.load(Ordering::Relaxed), 1);
    })
    .await;
}

#[tokio::test]
async fn xai_image_probe_sends_a_synthetic_png_and_rejects_wrong_codes_and_refusals() {
    const DIGITS: [u8; image_probe::DIGIT_COUNT] = [0, 7, 5, 8, 2, 4, 3, 1];
    within(async {
        for (kind, answer, expected) in [
            ("response.output_text.delta", "07582431", Ok(())),
            (
                "response.output_text.delta",
                "07582430",
                Err(LlmError::AnswerVerificationFailed),
            ),
            (
                "response.refusal.delta",
                "07582431",
                Err(LlmError::Xai(XaiError::ProviderFailure)),
            ),
        ] {
            let listener = listen().await;
            let endpoint = format!("http://{}/v1/responses", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                let (mut socket, body) = accept_request(&listener).await;
                assert_eq!(body["model"], MODEL);
                assert_eq!(body["store"], false);
                assert_eq!(body["stream"], true);
                assert_eq!(body["max_output_tokens"], 128);
                assert_eq!(body["input"][0]["role"], "system");
                assert_eq!(body["input"][1]["role"], "user");
                let image = &body["input"][1]["content"][1];
                assert_eq!(image["type"], "input_image");
                assert_eq!(image["detail"], "high");
                let encoded = image["image_url"]
                    .as_str()
                    .unwrap()
                    .strip_prefix("data:image/png;base64,")
                    .unwrap();
                let png = base64::engine::general_purpose::STANDARD
                    .decode(encoded)
                    .unwrap();
                assert_eq!(png, image_probe::challenge_png(DIGITS).unwrap());
                let delta = json!({"type": kind, "sequence_number": 1, "delta": answer});
                let mut events = format!("event: {kind}\ndata: {delta}\n\n").into_bytes();
                events.extend_from_slice(COMPLETED);
                respond_sse(&mut socket, &events, events.len()).await;
            });
            let credentials = Arc::new(InMemoryCredentialStore::new(Some(API_KEY.into())));
            assert_eq!(
                XaiResponsesProvider::verify_image_at(credentials, MODEL, &endpoint, DIGITS).await,
                expected
            );
            server.await.unwrap();
        }
    })
    .await;
}

#[tokio::test]
async fn desktop_xai_only_accepts_images_for_the_verified_credential_and_exact_model() {
    let store = Arc::new(CountingEmptyStore::default());
    let mut settings = ApiAnswerSettings::new(ApiAnswerProvider::Xai, MODEL.into());
    let mut image_request = request();
    image_request.image = Some(LlmImage::new(
        image_probe::challenge_png([7; image_probe::DIGIT_COUNT]).unwrap(),
        LlmImageFormat::Png,
    ));
    let provider = |settings: &ApiAnswerSettings, model: &str| {
        DesktopApiAnswerConnection::for_saved(settings, store.clone())
            .answer_provider(model, Arc::default())
    };
    assert!(matches!(
        provider(&settings, MODEL)
            .stream(image_request.clone())
            .await,
        Err(LlmError::Xai(XaiError::InvalidImage))
    ));
    assert!(settings.record_image_input_verification());
    assert!(matches!(
        provider(&settings, "different-model")
            .stream(image_request.clone())
            .await,
        Err(LlmError::Xai(XaiError::InvalidImage))
    ));
    let mut replaced_key = settings.clone();
    replaced_key.credential_id = uuid::Uuid::new_v4();
    assert!(matches!(
        provider(&replaced_key, MODEL)
            .stream(image_request.clone())
            .await,
        Err(LlmError::Xai(XaiError::InvalidImage))
    ));
    assert_eq!(store.0.load(Ordering::Relaxed), 0);
    assert!(matches!(
        provider(&settings, MODEL).stream(image_request).await,
        Err(LlmError::Xai(XaiError::MissingCredential))
    ));
    assert_eq!(store.0.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn openai_image_check_requires_the_pixel_code_and_a_completed_response() {
    const DIGITS: [u8; image_probe::DIGIT_COUNT] = [0, 7, 5, 8, 2, 4, 3, 1];
    const INCOMPLETE: &[u8] = b"event: response.incomplete\ndata: {\"type\":\"response.incomplete\",\"sequence_number\":2,\"response\":{\"status\":\"incomplete\",\"incomplete_details\":{\"reason\":\"max_output_tokens\"}}}\n\n";
    within(async {
        let cases = [
            ("response.output_text.delta", "  07582431\n", COMPLETED, Ok(())),
            ("response.output_text.delta", "07582430", COMPLETED, Err(LlmError::AnswerVerificationFailed)),
            ("response.output_text.delta", "07582431", INCOMPLETE, Err(LlmError::AnswerVerificationFailed)),
            ("response.output_text.delta", "07582431", b"data: [DONE]\n\n" as &[u8], Err(LlmError::OpenAi(OpenAiError::Interrupted))),
            ("response.refusal.delta", "07582431", COMPLETED, Err(LlmError::OpenAi(OpenAiError::ProviderFailure))),
        ];
        for (kind, answer, terminal, expected) in cases {
            let listener = listen().await;
            let endpoint = format!("http://{}/v1/responses", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                let (mut socket, body) = accept_request(&listener).await;
                assert_eq!(body["model"].as_str().unwrap().as_bytes(), MODEL.as_bytes());
                assert_eq!(body["instructions"], "Reply with the eight ASCII digits in the image, including any leading zeros. Return only those digits.");
                assert_eq!(body["store"], false);
                assert_eq!(body["stream"], true);
                assert_eq!(body["max_output_tokens"], 128);
                let messages = body["input"].as_array().unwrap();
                assert_eq!(messages.len(), 1);
                assert_eq!(messages[0]["role"], "user");
                let parts = messages[0]["content"].as_array().unwrap();
                assert_eq!(parts.len(), 2);
                assert_eq!(parts[0], json!({"type": "input_text", "text": "Read the code in the attached synthetic image."}));
                assert_eq!(parts[1]["type"], "input_image");
                assert_eq!(parts[1]["detail"], "auto");
                let encoded = parts[1]["image_url"].as_str().unwrap().strip_prefix("data:image/png;base64,").unwrap();
                let png = base64::engine::general_purpose::STANDARD.decode(encoded).unwrap();
                assert_eq!(png, image_probe::challenge_png(DIGITS).unwrap());

                let delta = json!({"type": kind, "sequence_number": 1, "delta": answer});
                let mut events = format!("event: {kind}\ndata: {delta}\n\n").into_bytes();
                events.extend_from_slice(terminal);
                respond_sse(&mut socket, &events, events.len()).await;
            });
            let credentials = Arc::new(InMemoryCredentialStore::new(Some(API_KEY.into())));
            assert_eq!(OpenAiResponsesProvider::verify_image_at(credentials, MODEL, &endpoint, DIGITS).await, expected);
            server.await.unwrap();
        }
    }).await;
}

#[test]
fn ordinary_responses_still_surface_refusal_text() {
    use crate::sse::{ResponsesStreamDecoder, SseEvent};
    let event = SseEvent {
        name: Some("response.refusal.delta".into()),
        data: json!({"type": "response.refusal.delta", "sequence_number": 1, "delta": "Fixture refusal"}).to_string(),
    };
    assert_eq!(
        ResponsesStreamDecoder::default().decode(&event).unwrap(),
        vec![LlmEvent::TextDelta("Fixture refusal".into())],
    );
}

#[tokio::test]
async fn openai_preserves_partial_text_on_early_eof_without_retrying() {
    within(async {
        let listener = Arc::new(listen().await);
        let provider = provider(&listener);
        let server = tokio::spawn({
            let listener = listener.clone();
            async move {
                let (mut socket, _) = accept_request(&listener).await;
                respond_sse(&mut socket, DELTA, DELTA.len()).await;
            }
        });
        let mut stream = stream(&provider).await;
        assert_eq!(
            stream.recv().await,
            Some(Ok(LlmEvent::TextDelta("Ответ".into())))
        );
        assert_eq!(
            stream.recv().await,
            Some(Err(LlmError::OpenAi(OpenAiError::Interrupted))),
        );
        assert_eq!(stream.recv().await, None);
        server.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn openai_bounds_malformed_sse_frames() {
    within(async {
        let listener = listen().await;
        let provider = provider(&listener);
        let server = tokio::spawn(async move {
            let (mut socket, _) = accept_request(&listener).await;
            let oversized_line = vec![b'a'; 256 * 1024 + 1];
            respond_sse(&mut socket, &oversized_line, oversized_line.len()).await;
        });
        let mut stream = stream(&provider).await;
        assert_eq!(
            stream.recv().await,
            Some(Err(LlmError::OpenAi(OpenAiError::MalformedStream))),
        );
        assert_eq!(stream.recv().await, None);
        server.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn openai_cancellation_closes_in_flight_transport_and_allows_a_fresh_request() {
    within(async {
        let listener = listen().await;
        let provider = provider(&listener);
        let server = tokio::spawn(async move {
            let (mut socket, _) = accept_request(&listener).await;
            respond_sse(&mut socket, DELTA, DELTA.len() + COMPLETED.len()).await;
            match socket.read(&mut [0; 1]).await {
                Ok(0) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
                    ) => {}
                result => {
                    panic!("cancelled OpenAI response still owned its connection: {result:?}")
                }
            }

            let (mut socket, _) = accept_request(&listener).await;
            let events = [DELTA, COMPLETED].concat();
            respond_sse(&mut socket, &events, events.len()).await;
        });

        let mut first = stream(&provider).await;
        assert_eq!(
            first.recv().await,
            Some(Ok(LlmEvent::TextDelta("Ответ".into())))
        );
        provider.cancel_all().await;
        assert_eq!(first.recv().await, Some(Err(LlmError::Cancelled)));
        assert_eq!(first.recv().await, None);

        let mut next = stream(&provider).await;
        assert_eq!(
            next.recv().await,
            Some(Ok(LlmEvent::TextDelta("Ответ".into())))
        );
        assert!(matches!(next.recv().await, Some(Ok(LlmEvent::Usage(_)))));
        assert_eq!(next.recv().await, Some(Ok(LlmEvent::Completed)));
        assert_eq!(next.recv().await, None);
        server.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn openai_rejects_redirects_and_does_not_retry_billable_requests() {
    within(async {
        let listener = listen().await;
        let redirected = listen().await;
        let location = format!(
            "Location: http://{}/other\r\n",
            redirected.local_addr().unwrap()
        );
        let provider = provider(&listener);
        let server = tokio::spawn(async move {
            for (status, extra) in [(401, ""), (307, location.as_str()), (503, "")] {
                let (mut socket, _) = accept_request(&listener).await;
                respond(&mut socket, status, extra, b"", 0).await;
            }
            listener
        });

        let mut unauthorized = stream(&provider).await;
        assert_eq!(
            unauthorized.recv().await,
            Some(Err(LlmError::OpenAi(OpenAiError::Unauthorized {
                status: 401
            }))),
        );
        assert_eq!(unauthorized.recv().await, None);

        let mut redirect = stream(&provider).await;
        tokio::select! {
            result = redirect.recv() => {
                assert!(matches!(result, Some(Err(LlmError::OpenAi(_)))));
            }
            result = redirected.accept() => panic!("OpenAI followed a redirect: {result:?}"),
        }
        assert_eq!(redirect.recv().await, None);

        let mut unavailable = stream(&provider).await;
        assert_eq!(
            unavailable.recv().await,
            Some(Err(LlmError::OpenAi(OpenAiError::Unavailable {
                status: 503
            }))),
        );
        assert_eq!(unavailable.recv().await, None);
        let _listener = server.await.unwrap();
    })
    .await;
}
