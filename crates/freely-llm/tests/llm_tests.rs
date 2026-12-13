use chrono::{TimeZone, Utc};
use freely_llm::*;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[cfg(unix)]
use std::{fs, os::unix::fs::PermissionsExt};
#[cfg(unix)]
use tempfile::TempDir;

// =========================================================================
// SSEParserTests (all 9 tests)
// =========================================================================

#[test]
fn sse_all_byte_boundaries_preserve_unicode_and_multiple_events() {
    let input = b": heartbeat\r\nevent: response.output_text.delta\r\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"caf\xC3\xA9 \xF0\x9F\x91\x8B\"}\r\n\r\ndata: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n";
    for split in 0..=input.len() {
        let mut parser = SseParser::default();
        let mut decoder = ResponsesStreamDecoder::default();
        let mut events = parser.append_bytes(&input[..split]).unwrap();
        events.extend(parser.append_bytes(&input[split..]).unwrap());
        let mut out = Vec::new();
        for ev in &events {
            out.extend(decoder.decode(ev).unwrap());
        }
        assert_eq!(
            out,
            vec![LlmEvent::TextDelta("café 👋".into()), LlmEvent::Completed]
        );
        assert!(decoder.is_terminal());
    }
}

#[test]
fn sse_multiline_data_bom_and_bare_cr() {
    let mut parser = SseParser::default();
    let events = parser
        .append_bytes("\u{feff}: comment\rdata: {\rdata: \"type\":\"response.output_text.delta\",\rdata: \"delta\":\"yes\"}\r\r".as_bytes())
        .unwrap();
    let mut decoder = ResponsesStreamDecoder::default();
    let out: Vec<_> = events
        .iter()
        .flat_map(|e| decoder.decode(e).unwrap())
        .collect();
    assert_eq!(out, vec![LlmEvent::TextDelta("yes".into())]);
}

#[test]
fn sse_unknown_events_and_reasoning_are_never_answer_text() {
    let mut decoder = ResponsesStreamDecoder::default();
    for json in [
        r#"{"type":"response.reasoning_text.delta","delta":"private"}"#,
        r#"{"type":"response.future","delta":{"novel":true}}"#,
    ] {
        assert!(decoder
            .decode(&SseEvent {
                name: None,
                data: json.into()
            })
            .unwrap()
            .is_empty());
    }
}

#[test]
fn sse_incomplete_and_usage_remain_typed() {
    let mut decoder = ResponsesStreamDecoder::default();
    let json = r#"{"type":"response.incomplete","response":{"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"usage":{"input_tokens":10,"output_tokens":20,"total_tokens":30,"input_tokens_details":{"cached_tokens":4},"output_tokens_details":{"reasoning_tokens":7}}}}"#;
    let out = decoder
        .decode(&SseEvent {
            name: None,
            data: json.into(),
        })
        .unwrap();
    assert_eq!(
        out,
        vec![
            LlmEvent::Usage(LlmUsage {
                input_tokens: Some(10),
                output_tokens: Some(20),
                total_tokens: Some(30),
                cached_input_tokens: Some(4),
                reasoning_tokens: Some(7),
            }),
            LlmEvent::Incomplete(LlmIncompleteReason::OutputLimit),
        ]
    );
}

#[test]
fn sse_invalid_utf8_rejected_instead_of_replacement() {
    let mut parser = SseParser::default();
    assert_eq!(
        parser.append_bytes(&[100, 97, 116, 97, 58, 32, 0xC3, 0x28, 10]),
        Err(XaiError::MalformedStream)
    );
    let mut partial = SseParser::default();
    assert!(partial.append_bytes(&[0xF0, 0x9F]).unwrap().is_empty());
    assert_eq!(partial.finish(), Err(XaiError::MalformedStream));
}

#[test]
fn sse_bound_covers_long_lines_and_many_fields() {
    let mut long_line = SseParser::new(16);
    assert_eq!(
        long_line.append_bytes(&vec![b'x'; 17]),
        Err(XaiError::MalformedStream)
    );
    let mut many = SseParser::new(16);
    assert_eq!(
        many.append_bytes(b"data:\ndata:\ndata:\n"),
        Err(XaiError::MalformedStream)
    );
}

#[test]
fn sse_malformed_terminal_and_out_of_order_events_fail() {
    for json in [
        "not json",
        r#"{"type":"response.output_text.delta"}"#,
        r#"{"type":"response.completed","response":{"status":"incomplete"}}"#,
    ] {
        let mut decoder = ResponsesStreamDecoder::default();
        assert_eq!(
            decoder.decode(&SseEvent {
                name: None,
                data: json.into()
            }),
            Err(XaiError::MalformedStream)
        );
    }
    let mut decoder = ResponsesStreamDecoder::default();
    let ev = SseEvent {
        name: None,
        data: r#"{"type":"response.output_text.delta","delta":"a","sequence_number":1}"#.into(),
    };
    decoder.decode(&ev).unwrap();
    assert_eq!(decoder.decode(&ev), Err(XaiError::MalformedStream));
}

#[test]
fn sse_provider_failure_legacy_done_and_eof() {
    let mut failed = ResponsesStreamDecoder::default();
    assert_eq!(
        failed.decode(&SseEvent {
            name: None,
            data: r#"{"type":"response.failed","response":{"status":"failed"}}"#.into()
        }),
        Err(XaiError::ProviderFailure)
    );
    let mut done = ResponsesStreamDecoder::default();
    assert_eq!(
        done.decode(&SseEvent {
            name: None,
            data: "[DONE]".into()
        }),
        Err(XaiError::EarlyEof)
    );
    let mut parser = SseParser::default();
    assert!(parser
        .append_bytes(br#"data: {"type":"response.completed","response":{"status":"completed"}}"#)
        .unwrap()
        .is_empty());
    parser.finish().unwrap();
}

// =========================================================================
// ResponsesRequestTests
// =========================================================================

#[test]
fn responses_request_privacy_fields_and_budgets() {
    let req = LlmRequest::new(
        "Trusted instructions",
        "Only selected meeting text",
        100,
        "opaque-session",
    );
    let built = ResponsesRequest::build(&req, &XaiConfiguration::default()).unwrap();
    let val = serde_json::to_value(&built).unwrap();
    assert_eq!(val["store"], serde_json::json!(false));
    assert_eq!(val["stream"], serde_json::json!(true));
    assert_eq!(val["model"], serde_json::json!("grok-4.6"));
    assert_eq!(val["max_output_tokens"], serde_json::json!(4096));
    assert_eq!(val["reasoning"]["effort"], serde_json::json!("low"));
    assert_eq!(val["prompt_cache_key"], serde_json::json!("opaque-session"));
    for absent in [
        "tools",
        "tool_choice",
        "previous_response_id",
        "include",
        "metadata",
    ] {
        assert!(val.get(absent).is_none());
    }

    let mut png_req = req.clone();
    png_req.estimated_input_tokens = 16_000;
    png_req.image = Some(LlmImage::new(
        vec![137, 80, 78, 71, 13, 10, 26, 10],
        LlmImageFormat::Png,
    ));
    let json = serde_json::to_string(
        &ResponsesRequest::build(&png_req, &XaiConfiguration::default()).unwrap(),
    )
    .unwrap();
    assert!(json.contains("input_image") && json.contains("base64,") && !json.contains("https:"));

    png_req.estimated_input_tokens = 16_001;
    assert_eq!(
        ResponsesRequest::build(&png_req, &XaiConfiguration::default()).unwrap_err(),
        XaiError::ContextTooLarge
    );

    let mut bad_img = req;
    bad_img.image = Some(LlmImage::new(b"secret text".to_vec(), LlmImageFormat::Png));
    assert_eq!(
        ResponsesRequest::build(&bad_img, &XaiConfiguration::default()).unwrap_err(),
        XaiError::InvalidImage
    );

    // Retry & HTTP-date parsing
    let epoch = Utc.timestamp_opt(0, 0).unwrap();
    assert_eq!(
        XaiResponsesProvider::http_error(401, None, epoch),
        XaiError::Unauthorized { status: 401 }
    );
    assert_eq!(
        XaiResponsesProvider::parse_retry_after(Some("3"), epoch),
        Some(3.0)
    );
    assert_eq!(
        XaiResponsesProvider::parse_retry_after(Some("nan"), epoch),
        None
    );
    assert_eq!(
        XaiResponsesProvider::parse_retry_after(Some("Thu, 01 Jan 1970 00:00:09 GMT"), epoch),
        Some(9.0)
    );
    assert_eq!(
        XaiResponsesProvider::retry_delay(
            &XaiError::RateLimited {
                retry_after: Some(9.0)
            },
            0,
            0.8
        ),
        9.0
    );
}

// =========================================================================
// Live local HTTP/SSE transport integration test (XaiResponsesProvider)
// =========================================================================

#[tokio::test]
async fn xai_provider_streams_local_sse_and_respects_cancel() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 4096];
        let _ = sock.read(&mut buf).await;
        let body = concat!(
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hello \",\"sequence_number\":1}\n\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Rust\",\"sequence_number\":2}\n\n",
            "data: {\"type\":\"response.completed\",\"sequence_number\":3,\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":50,\"output_tokens\":10}}}\n\n",
        );
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nx-zero-data-retention: true\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = sock.write_all(resp.as_bytes()).await;
    });

    let creds = Arc::new(InMemoryCredentialStore::new(Some("test-key-123".into())));
    let mut cfg = XaiConfiguration::default();
    cfg.endpoint_url = format!("http://{addr}/v1/responses");
    let provider = XaiResponsesProvider::new(creds, cfg, Arc::new(SharedRequestBudget::default()));
    let mut rx = provider
        .stream(LlmRequest::new("Inst", "Context", 50, "sess-1"))
        .await
        .unwrap();

    let mut events = Vec::new();
    while let Some(item) = rx.recv().await {
        events.push(item.unwrap());
    }
    assert!(events.contains(&LlmEvent::ProviderPrivacy {
        zero_data_retention: Some(true)
    }));
    // A possible key prefix at the end of a delta stays buffered until the
    // next delta or completion. The displayed answer must remain byte exact.
    let text: String = events
        .iter()
        .filter_map(|event| match event {
            LlmEvent::TextDelta(delta) => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "Hello Rust");
    assert_eq!(events.last(), Some(&LlmEvent::Completed));
    provider.cancel_all().await;
}

#[tokio::test]
async fn xai_keeps_partial_answer_when_later_sse_is_invalid() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let mut socket = accept_responses_request(&listener).await;
        let first = b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n";
        let later = b"data: \xff\n\n";
        let headers = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            first.len() + later.len()
        );
        let bytes = [headers.as_bytes(), first, later].concat();
        socket.write_all(&bytes).await.unwrap();
    });
    let config = XaiConfiguration {
        endpoint_url: format!("http://{addr}/v1/responses"),
        ..XaiConfiguration::default()
    };
    let provider = XaiResponsesProvider::new(
        Arc::new(InMemoryCredentialStore::new(Some("fixture".into()))),
        config,
        Arc::new(SharedRequestBudget::default()),
    );

    let mut stream = provider
        .stream(LlmRequest::new("Instruction", "Context", 50, "session"))
        .await
        .unwrap();
    assert_eq!(
        stream.recv().await.unwrap().unwrap(),
        LlmEvent::ProviderPrivacy {
            zero_data_retention: None
        }
    );
    assert_eq!(
        stream.recv().await.unwrap().unwrap(),
        LlmEvent::TextDelta("partial".into())
    );
    assert_eq!(
        stream.recv().await.unwrap(),
        Err(LlmError::Xai(XaiError::MalformedStream))
    );
    assert!(stream.recv().await.is_none());
    server.await.unwrap();
}

#[tokio::test]
async fn xai_rejects_request_invalidated_during_credential_load() {
    use std::sync::mpsc;
    use tokio::sync::oneshot;

    struct DelayedCredential {
        started: parking_lot::Mutex<Option<oneshot::Sender<()>>>,
        resume: parking_lot::Mutex<mpsc::Receiver<()>>,
    }

    impl CredentialStoring for DelayedCredential {
        fn load(&self) -> Result<Option<String>, CredentialStoreError> {
            self.started.lock().take().unwrap().send(()).unwrap();
            self.resume
                .lock()
                .recv()
                .map_err(|_| CredentialStoreError::InvalidCredential)?;
            Ok(Some("synthetic-fixture".into()))
        }

        fn save(&self, _: &str) -> Result<(), CredentialStoreError> {
            unreachable!()
        }
        fn delete(&self) -> Result<(), CredentialStoreError> {
            unreachable!()
        }
    }

    let (started, started_recv) = oneshot::channel();
    let (resume, resume_recv) = mpsc::channel();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = Arc::new(XaiResponsesProvider::new(
        Arc::new(DelayedCredential {
            started: parking_lot::Mutex::new(Some(started)),
            resume: parking_lot::Mutex::new(resume_recv),
        }),
        XaiConfiguration {
            endpoint_url: format!("http://{}/v1/responses", listener.local_addr().unwrap()),
            ..XaiConfiguration::default()
        },
        Arc::new(SharedRequestBudget::default()),
    ));
    let request_provider = provider.clone();
    let request = tokio::spawn(async move {
        request_provider
            .stream(LlmRequest::new("Instruction", "Context", 50, "session"))
            .await
    });
    started_recv.await.unwrap();
    provider.cancel_all().await;
    resume.send(()).unwrap();

    assert!(matches!(request.await.unwrap(), Err(LlmError::Cancelled)));
}

const DELTA: &str = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Answer\"}\n\n";

fn local_provider(
    listener: &TcpListener,
    mut config: XaiConfiguration,
    budget: Arc<SharedRequestBudget>,
) -> XaiResponsesProvider {
    config.endpoint_url = format!("http://{}/v1/responses", listener.local_addr().unwrap());
    XaiResponsesProvider::new(
        Arc::new(InMemoryCredentialStore::new(Some(
            "synthetic-credential".into(),
        ))),
        config,
        budget,
    )
}

async fn local_stream(provider: &XaiResponsesProvider) -> LlmEventStream {
    provider
        .stream(LlmRequest::new(
            "Instruction",
            "Context",
            50,
            "fixture-session",
        ))
        .await
        .unwrap()
}

async fn accept_responses_request(listener: &TcpListener) -> TcpStream {
    let (mut socket, _) = listener.accept().await.unwrap();
    let mut request = Vec::new();
    let mut buffer = [0u8; 1024];
    loop {
        let count = socket.read(&mut buffer).await.unwrap();
        assert!(count > 0 && request.len() + count < 8_192);
        request.extend_from_slice(&buffer[..count]);
        if let Some(end) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
            let headers = std::str::from_utf8(&request[..end]).unwrap();
            assert!(headers.starts_with("POST /v1/responses HTTP/1.1"));
            let length = headers
                .lines()
                .find_map(|line| {
                    let (key, value) = line.split_once(':')?;
                    key.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                })
                .unwrap();
            if request.len() >= end + 4 + length {
                return socket;
            }
        }
    }
}

async fn write_http(socket: &mut TcpStream, status: u16, extra: &str, body: &str, length: usize) {
    let response = format!(
        "HTTP/1.1 {status} fixture\r\n{extra}Content-Length: {length}\r\nConnection: close\r\n\r\n{body}",
    );
    socket.write_all(response.as_bytes()).await.unwrap();
}

#[tokio::test]
async fn xai_transport_retries_temporaries_twice_and_rejects_unauthorized_immediately() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = local_provider(
        &listener,
        XaiConfiguration::default(),
        Arc::new(SharedRequestBudget::default()),
    );
    let server = tokio::spawn(async move {
        for status in [503, 503, 503, 401] {
            let mut socket = accept_responses_request(&listener).await;
            write_http(&mut socket, status, "", "", 0).await;
        }
    });
    tokio::time::timeout(Duration::from_secs(6), async {
        let mut stream = local_stream(&provider).await;
        for attempt in 1..=2 {
            assert!(matches!(stream.recv().await, Some(Ok(LlmEvent::RetryScheduled { attempt: observed, .. })) if observed == attempt));
        }
        assert_eq!(stream.recv().await, Some(Err(LlmError::Xai(XaiError::Server { status: 503 }))));
        assert!(stream.recv().await.is_none());
        let mut unauthorized = local_stream(&provider).await;
        assert_eq!(unauthorized.recv().await, Some(Err(LlmError::Xai(XaiError::Unauthorized { status: 401 }))));
        assert!(unauthorized.recv().await.is_none());
        server.await.unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn xai_does_not_retry_a_post_with_a_screen_frame() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = local_provider(
        &listener,
        XaiConfiguration::default(),
        Arc::new(SharedRequestBudget::default()),
    );
    let server = tokio::spawn(async move {
        let mut socket = accept_responses_request(&listener).await;
        write_http(&mut socket, 503, "", "", 0).await;
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut request = LlmRequest::new("Instruction", "Context", 50, "fixture-session");
        request.image = Some(LlmImage::new(
            vec![137, 80, 78, 71, 13, 10, 26, 10],
            LlmImageFormat::Png,
        ));
        let mut stream = provider.stream(request).await.unwrap();
        assert_eq!(
            stream.recv().await,
            Some(Err(LlmError::Xai(XaiError::Server { status: 503 })))
        );
        assert_eq!(stream.recv().await, None);
        server.await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn xai_cancel_all_stops_retry_backoff_and_active_response() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = local_provider(
        &listener,
        XaiConfiguration::default(),
        Arc::new(SharedRequestBudget::default()),
    );
    let server = tokio::spawn(async move {
        let mut retry = accept_responses_request(&listener).await;
        write_http(&mut retry, 503, "", "", 0).await;
        let mut response = accept_responses_request(&listener).await;
        write_http(
            &mut response,
            200,
            "Content-Type: text/event-stream\r\n",
            DELTA,
            DELTA.len() + 1,
        )
        .await;
        assert_eq!(response.read(&mut [0u8; 1]).await.unwrap(), 0);
    });
    tokio::time::timeout(Duration::from_secs(4), async {
        let mut first = local_stream(&provider).await;
        assert!(matches!(
            first.recv().await,
            Some(Ok(LlmEvent::RetryScheduled { attempt: 1, .. }))
        ));
        provider.cancel_all().await;
        assert_eq!(first.recv().await, Some(Err(LlmError::Cancelled)));
        assert!(first.recv().await.is_none());
        let mut second = local_stream(&provider).await;
        assert!(matches!(
            second.recv().await,
            Some(Ok(LlmEvent::ProviderPrivacy { .. }))
        ));
        assert_eq!(
            second.recv().await,
            Some(Ok(LlmEvent::TextDelta("Answer".into())))
        );
        // Dropping the consumer must terminate the in-flight HTTP connection promptly.
        drop(second);
        server.await.unwrap();
        provider.cancel_all().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn xai_uses_first_output_inactivity_and_total_deadline_watchdogs() {
    for (expected, send_delta) in [
        (XaiError::FirstOutputTimeout, false),
        (XaiError::InactivityTimeout, true),
        (XaiError::DeadlineExceeded, true),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = XaiConfiguration {
            first_output_timeout: if send_delta {
                Duration::from_secs(2)
            } else {
                Duration::from_millis(120)
            },
            inactivity_timeout: if expected == XaiError::InactivityTimeout {
                Duration::from_millis(120)
            } else {
                Duration::from_secs(2)
            },
            normal_deadline: if expected == XaiError::DeadlineExceeded {
                Duration::from_millis(150)
            } else {
                Duration::from_secs(3)
            },
            max_retries: 0,
            ..Default::default()
        };
        let provider = local_provider(&listener, config, Arc::new(SharedRequestBudget::default()));
        let server = tokio::spawn(async move {
            let mut socket = accept_responses_request(&listener).await;
            if send_delta {
                write_http(
                    &mut socket,
                    200,
                    "Content-Type: text/event-stream\r\n",
                    DELTA,
                    DELTA.len() + 1,
                )
                .await;
            }
            assert_eq!(socket.read(&mut [0u8; 1]).await.unwrap(), 0);
        });
        tokio::time::timeout(Duration::from_secs(4), async {
            let mut stream = local_stream(&provider).await;
            if send_delta {
                assert!(matches!(
                    stream.recv().await,
                    Some(Ok(LlmEvent::ProviderPrivacy { .. }))
                ));
                assert!(matches!(
                    stream.recv().await,
                    Some(Ok(LlmEvent::TextDelta(_)))
                ));
            }
            assert_eq!(stream.recv().await, Some(Err(LlmError::Xai(expected))));
            assert!(stream.recv().await.is_none());
            server.await.unwrap();
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn xai_reports_early_eof_and_does_not_retry_after_text() {
    for (advertise_extra_byte, expected) in [(false, XaiError::EarlyEof), (true, XaiError::Network)]
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let provider = local_provider(
            &listener,
            XaiConfiguration::default(),
            Arc::new(SharedRequestBudget::default()),
        );
        let (delivered, allow_disconnect) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let mut socket = accept_responses_request(&listener).await;
            write_http(
                &mut socket,
                200,
                "Content-Type: text/event-stream\r\n",
                DELTA,
                DELTA.len() + usize::from(advertise_extra_byte),
            )
            .await;
            allow_disconnect.await.unwrap();
        });
        tokio::time::timeout(Duration::from_secs(4), async {
            let mut stream = local_stream(&provider).await;
            assert!(matches!(
                stream.recv().await,
                Some(Ok(LlmEvent::ProviderPrivacy { .. }))
            ));
            assert_eq!(
                stream.recv().await,
                Some(Ok(LlmEvent::TextDelta("Answer".into())))
            );
            delivered.send(()).unwrap();
            assert_eq!(stream.recv().await, Some(Err(LlmError::Xai(expected))));
            assert!(stream.recv().await.is_none());
            server.await.unwrap();
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn xai_retry_after_past_deadline_is_shared_across_provider_instances() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = XaiConfiguration {
        normal_deadline: Duration::from_secs(3),
        ..Default::default()
    };
    let budget = Arc::new(SharedRequestBudget::default());
    let first = local_provider(&listener, config.clone(), budget.clone());
    let second = local_provider(&listener, config, budget);
    let server = tokio::spawn(async move {
        let mut socket = accept_responses_request(&listener).await;
        write_http(&mut socket, 429, "Retry-After: 60\r\n", "", 0).await;
    });
    tokio::time::timeout(Duration::from_secs(4), async {
        let mut first = local_stream(&first).await;
        assert_eq!(first.recv().await, Some(Err(LlmError::Xai(XaiError::RateLimited { retry_after: Some(60.0) }))));
        let mut second = local_stream(&second).await;
        assert!(matches!(second.recv().await, Some(Err(LlmError::Xai(XaiError::RateLimited { retry_after: Some(delay) }))) if delay > 50.0));
        server.await.unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn xai_rejects_redirect_to_other_http_origin() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redirect = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let location = format!(
        "Location: http://{}/unrelated\r\n",
        redirect.local_addr().unwrap()
    );
    let provider = local_provider(
        &listener,
        XaiConfiguration::default(),
        Arc::new(SharedRequestBudget::default()),
    );
    let server = tokio::spawn(async move {
        let mut socket = accept_responses_request(&listener).await;
        write_http(&mut socket, 302, &location, "", 0).await;
    });
    let mut stream = local_stream(&provider).await;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), stream.recv())
            .await
            .unwrap(),
        Some(Err(LlmError::Xai(XaiError::Rejected { status: 302 }))),
    );
    assert!(stream.recv().await.is_none());
    server.await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(50), redirect.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn xai_bounds_total_answer_text_even_when_the_consumer_keeps_up() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = local_provider(&listener, XaiConfiguration::default(), Arc::default());
    let server = tokio::spawn(async move {
        let mut socket = accept_responses_request(&listener).await;
        let body = DELTA.replace("Answer", &"x".repeat(64 * 1024)).repeat(3);
        write_http(
            &mut socket,
            200,
            "Content-Type: text/event-stream\r\n",
            &body,
            body.len(),
        )
        .await;
    });
    let mut stream = local_stream(&provider).await;
    let mut bytes = 0;
    while let Some(event) = stream.recv().await {
        match event {
            Ok(LlmEvent::ProviderPrivacy { .. }) => (),
            Ok(LlmEvent::TextDelta(delta)) => bytes += delta.len(),
            Err(LlmError::Xai(XaiError::OutputBufferOverflow)) => {
                assert_eq!(bytes, 128 * 1024);
                assert!(stream.recv().await.is_none());
                server.await.unwrap();
                return;
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }
    panic!("oversize answer lacked a terminal error");
}

#[tokio::test]
async fn xai_slow_consumer_keeps_queued_events_and_receives_typed_overflow() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = local_provider(
        &listener,
        XaiConfiguration::default(),
        Arc::new(SharedRequestBudget::default()),
    );
    let server = tokio::spawn(async move {
        let mut socket = accept_responses_request(&listener).await;
        let body = DELTA.repeat(300);
        write_http(
            &mut socket,
            200,
            "Content-Type: text/event-stream\r\n",
            &body,
            body.len(),
        )
        .await;
    });
    let mut stream = local_stream(&provider).await;
    tokio::time::timeout(Duration::from_secs(4), async {
        while stream.len() < 257 {
            tokio::task::yield_now().await;
        }
        for _ in 0..256 {
            assert!(matches!(stream.recv().await, Some(Ok(_))));
        }
        assert_eq!(
            stream.recv().await,
            Some(Err(LlmError::Xai(XaiError::OutputBufferOverflow)))
        );
        assert!(stream.recv().await.is_none());
        server.await.unwrap();
    })
    .await
    .unwrap();
}

// =========================================================================
// GrokBuild Stream, Environment, Process & Cache Tests
// =========================================================================

#[test]
fn grok_build_stream_parser_enforces_empty_tools_and_strict_framing() {
    let ready = br#"{"type":"system","subtype":"init","tools":[],"mcp_servers":[]}"#;
    let delta = br#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Ready"}}}"#;
    let result = br#"{"type":"result","is_error":false,"stop_reason":"end_turn","result":"Ready","usage":{"input_tokens":80,"output_tokens":2}}"#;

    let mut parser = GrokBuildStreamParser::default();
    assert_eq!(
        parser.consume(ready).unwrap(),
        vec![LlmEvent::ProviderPrivacy {
            zero_data_retention: None
        }]
    );
    assert!(parser
        .consume(br#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"private"}}}"#)
        .unwrap()
        .is_empty());
    assert_eq!(
        parser.consume(delta).unwrap(),
        vec![LlmEvent::TextDelta("Ready".into())]
    );
    assert_eq!(parser.finish(), Err(GrokBuildError::InvalidResponse));
    assert!(parser.consume(result).unwrap().is_empty());
    assert_eq!(parser.finish().unwrap().last(), Some(&LlmEvent::Completed));

    // Rejects non-empty tools/mcp or missing inventory
    for bad in [
        r#"{"type":"system","subtype":"init","tools":["bash"],"mcp_servers":[]}"#,
        r#"{"type":"system","subtype":"init","tools":[],"mcp_servers":[{}]}"#,
        r#"{"type":"system","subtype":"init"}"#,
    ] {
        let mut p = GrokBuildStreamParser::default();
        assert_eq!(
            p.consume(bad.as_bytes()),
            Err(GrokBuildError::IncompatibleRuntime)
        );
    }

    // Account parsing rejects API-key login
    let acc = GrokBuildAccount::parse(
        "You are logged in with grok.com.\nAvailable models:\n * grok-4.6 (default)\n - grok-4.5",
    )
    .unwrap();
    assert_eq!(acc.models, vec!["grok-4.6", "grok-4.5"]);
    assert_eq!(
        GrokBuildAccount::parse("You are logged in with an API key.\n * grok-4.6"),
        Err(GrokBuildError::SignInRequired)
    );

    // Child environment isolation
    let inherited = HashMap::from([
        ("HOME".into(), "/user".into()),
        ("PATH".into(), "/untrusted/bin".into()),
        ("XAI_API_KEY".into(), "private".into()),
        ("GROK_CONFIG".into(), "private".into()),
        ("GROK_STORAGE_MODE".into(), "writeback".into()),
    ]);
    let env = GrokBuildRuntime::sanitized_environment(
        &PathBuf::from("/tmp/home"),
        &PathBuf::from("/user/.grok/auth.json"),
        &inherited,
    );
    assert_eq!(env.get("HOME").map(String::as_str), Some("/user"));
    assert!(env.get("XAI_API_KEY").is_none());
    assert!(env.get("GROK_CONFIG").is_none());
    assert_eq!(
        env.get("GROK_STORAGE_MODE").map(String::as_str),
        Some("local")
    );
    assert_eq!(
        env.get("GROK_CLAUDE_HOOKS_ENABLED").map(String::as_str),
        Some("0")
    );
    assert_eq!(
        env.get("GROK_MANAGED_MCPS_ENABLED").map(String::as_str),
        Some("0")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn grok_build_runtime_caches_models_and_cleans_workspace_and_enforces_timeout() {
    let dir = TempDir::new().unwrap();
    let count_file = dir.path().join("calls.txt");
    let script = dir.path().join("grok");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\necho x >> '{}'\nif [ \"$1\" = \"models\" ]; then\n  printf 'You are logged in with grok.com.\\n * grok-4.6\\n'\n  exit 0\nfi\nif [ \"$1\" = \"sleep\" ]; then\n  exec /bin/sleep 60\nfi\nprintf 'first\\nlast'\n",
            count_file.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();

    let runtime = GrokBuildRuntime::new(
        script,
        dir.path().join("auth.json"),
        dir.path().join("runs"),
    );

    // 1. Session-scoped models cache: two calls invoke subprocess only ONCE!
    let a1 = runtime.account(false).await.unwrap();
    let a2 = runtime.account(false).await.unwrap();
    assert_eq!(a1, a2);
    let calls = fs::read_to_string(&count_file).unwrap().lines().count();
    assert_eq!(calls, 1, "models preflight must be cached per session");

    // 2. Output drain & workspace cleanup
    let mut lines = Vec::new();
    let code = runtime
        .run_process(&[], Duration::from_secs(5), |l| {
            lines.push(String::from_utf8_lossy(l).to_string());
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(code, 0);
    assert_eq!(lines, vec!["first", "last"]);
    assert!(fs::read_dir(&runtime.temporary_root)
        .unwrap()
        .next()
        .is_none());

    // 3. Timeout kills child and cleans workspace
    let err = runtime
        .run_process(&["sleep".into()], Duration::from_millis(120), |_| Ok(()))
        .await
        .unwrap_err();
    assert_eq!(err, GrokBuildError::TimedOut);
    assert!(fs::read_dir(&runtime.temporary_root)
        .unwrap()
        .next()
        .is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn grok_wait_deadline_covers_child_that_closed_stdout() {
    let dir = TempDir::new().unwrap();
    let script = dir.path().join("grok");
    fs::write(&script, "#!/bin/sh\nexec 1>&-\nexec /bin/sleep 60\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let runtime = GrokBuildRuntime::new(
        script,
        dir.path().join("auth.json"),
        dir.path().join("runs"),
    );

    let result = tokio::time::timeout(
        Duration::from_secs(3),
        runtime.run_process(&[], Duration::from_millis(150), |_| Ok(())),
    )
    .await
    .expect("runtime wait must have its own deadline");
    assert_eq!(result, Err(GrokBuildError::TimedOut));
    assert_eq!(fs::read_dir(&runtime.temporary_root).unwrap().count(), 0);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn grok_retires_descendant_after_the_leader_exits_successfully() {
    let dir = TempDir::new().unwrap();
    let script = dir.path().join("grok");
    fs::write(
        &script,
        "#!/bin/sh\n/bin/sleep 10 <../home/config.toml >/dev/null 2>&1 &\nprintf '%s\\n' \"$$\"\n",
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let runtime = GrokBuildRuntime::new(
        script,
        dir.path().join("auth.json"),
        dir.path().join("runs"),
    );
    let mut group = None;
    let status = runtime
        .run_process(&[], Duration::from_secs(5), |line| {
            group = Some(
                std::str::from_utf8(line)
                    .unwrap()
                    .parse::<libc::pid_t>()
                    .unwrap(),
            );
            Ok(())
        })
        .await
        .unwrap();
    let group = group.unwrap();
    assert_eq!(status, 0);
    assert_eq!(fs::read_dir(&runtime.temporary_root).unwrap().count(), 0);
    // Probe the fixture's process group without delivering a signal.
    assert_eq!(unsafe { libc::kill(-group, 0) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn grok_discards_staged_request_when_the_cli_cannot_start() {
    for retire_launcher in ["/bin/rm -f", "/bin/chmod 600"] {
        let dir = TempDir::new().unwrap();
        let script = dir.path().join("grok");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\n{retire_launcher} \"$0\" || exit 1\nprintf 'You are logged in with grok.com.\\n * grok-4.6\\n'\n",
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        let runtime = GrokBuildRuntime::new(
            script,
            dir.path().join("auth.json"),
            dir.path().join("runs"),
        );
        let result = runtime
            .generate(
                &LlmRequest::new("Synthetic instruction", "Synthetic context", 50, "session"),
                &XaiConfiguration::default(),
                |_| Ok(()),
            )
            .await;
        assert_eq!(
            result,
            Err(LlmError::GrokBuild(GrokBuildError::NotInstalled))
        );
        assert_eq!(fs::read_dir(&runtime.temporary_root).unwrap().count(), 0);
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn grok_aborted_owner_reaps_the_child_and_retains_the_unconfirmed_workspace() {
    let dir = TempDir::new().unwrap();
    let script = dir.path().join("grok");
    fs::write(
        &script,
        "#!/bin/sh\nprintf '%s\\n' \"$$\"\nexec /bin/sleep 20\n",
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let runs = dir.path().join("runs");
    let runtime = GrokBuildRuntime::new(script, dir.path().join("auth.json"), runs.clone());
    let (started, ready) = tokio::sync::oneshot::channel();
    let request = tokio::spawn(async move {
        let mut started = Some(started);
        runtime
            .run_process(&[], Duration::from_secs(10), |line| {
                let pid = std::str::from_utf8(line)
                    .unwrap()
                    .parse::<libc::pid_t>()
                    .unwrap();
                started.take().unwrap().send(pid).unwrap();
                Ok(())
            })
            .await
    });
    let pid = tokio::time::timeout(Duration::from_secs(5), ready)
        .await
        .unwrap()
        .unwrap();
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let mut status = std::mem::MaybeUninit::uninit();
            // WNOWAIT observes exit but leaves reaping to the production owner.
            let result = unsafe {
                libc::waitid(
                    libc::P_PID,
                    pid as libc::id_t,
                    status.as_mut_ptr(),
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            };
            if result == -1 {
                assert_eq!(
                    std::io::Error::last_os_error().raw_os_error(),
                    Some(libc::ECHILD)
                );
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the aborted request's child was not reaped");
    assert_eq!(fs::read_dir(runs).unwrap().count(), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn grok_cancel_all_waits_for_subprocess_and_removes_private_workspace() {
    let dir = TempDir::new().unwrap();
    let script = dir.path().join("grok");
    fs::write(
        &script,
        concat!(
            "#!/bin/sh\n",
            "if [ \"$1\" = models ]; then\n",
            "  printf 'You are logged in with grok.com.\\n * grok-4.6\\n'\n",
            "  exit 0\n",
            "fi\n",
            "trap '' TERM\n",
            "printf '%s\\n' '{\"type\":\"system\",\"subtype\":\"init\",\"tools\":[],\"mcp_servers\":[]}'\n",
            "while :; do /bin/sleep 20; done\n",
        ),
    ).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let runs = dir.path().join("runs");
    let provider = GrokBuildProvider::new(
        GrokBuildRuntime::new(script, dir.path().join("auth.json"), runs.clone()),
        XaiConfiguration::default(),
        Arc::new(SharedRequestBudget::default()),
    );
    let mut stream = provider
        .stream(LlmRequest::new("Instruction", "Context", 50, "session"))
        .await
        .unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), stream.recv())
            .await
            .unwrap()
            .unwrap(),
        Ok(LlmEvent::ProviderPrivacy {
            zero_data_retention: None
        })
    );
    let run = fs::read_dir(&runs).unwrap().next().unwrap().unwrap().path();
    for (path, expected) in [(run.clone(), 0o700), (run.join("prompt.json"), 0o600)] {
        assert_eq!(
            path.metadata().unwrap().permissions().mode() & 0o777,
            expected
        );
    }

    let started_cancelling = std::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(4), async {
        tokio::join!(provider.cancel_all(), provider.cancel_all());
    })
    .await
    .unwrap();
    assert!(started_cancelling.elapsed() >= Duration::from_secs(1));
    assert_eq!(fs::read_dir(runs).unwrap().count(), 0);
    assert_eq!(stream.recv().await, Some(Err(LlmError::Cancelled)));
    assert!(stream.recv().await.is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn grok_models_cache_is_scoped_to_session_and_failed_exit_cannot_complete() {
    let dir = TempDir::new().unwrap();
    let count = dir.path().join("model-lookups");
    let script = dir.path().join("grok");
    let fixture = format!(
        concat!(
            "#!/bin/sh\n",
            "if [ \"$1\" = models ]; then\n",
            "  printf '.\\n' >> '{}'\n",
            "  printf 'You are logged in with grok.com.\\n * grok-4.6\\n'\n",
            "  exit 0\n",
            "fi\n",
            "printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"tools\":[],\"mcp_servers\":[]}}'\n",
            "printf '%s\\n' '{{\"type\":\"result\",\"is_error\":false,\"result\":\"Fixture\",\"stop_reason\":\"end_turn\"}}'\n",
            "if [ -f '{}' ]; then exit 1; fi\n",
        ),
        count.display(),
        dir.path().join("bad-exit").display(),
    );
    fs::write(&script, fixture).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let runtime = GrokBuildRuntime::new(
        script,
        dir.path().join("auth.json"),
        dir.path().join("runs"),
    );
    let config = XaiConfiguration::default();
    for session in ["first", "first", "second"] {
        let mut events = Vec::new();
        runtime
            .generate(
                &LlmRequest::new("Instruction", "Context", 50, session),
                &config,
                |event| {
                    events.push(event);
                    Ok(())
                },
            )
            .await
            .unwrap();
        assert_eq!(events.last(), Some(&LlmEvent::Completed));
    }
    assert_eq!(fs::read_to_string(&count).unwrap().lines().count(), 2);
    fs::write(dir.path().join("bad-exit"), []).unwrap();
    for _ in 0..2 {
        let mut events = Vec::new();
        let result = runtime
            .generate(
                &LlmRequest::new("Instruction", "Context", 50, "second"),
                &config,
                |event| {
                    events.push(event);
                    Ok(())
                },
            )
            .await;
        assert_eq!(
            result,
            Err(LlmError::GrokBuild(GrokBuildError::RequestFailed))
        );
        assert!(events.contains(&LlmEvent::TextDelta("Fixture".into())));
        assert!(!events.contains(&LlmEvent::Completed));
    }
    assert_eq!(fs::read_to_string(count).unwrap().lines().count(), 3);
    assert_eq!(fs::read_dir(runtime.temporary_root).unwrap().count(), 0);
}

// =========================================================================
// OAuth PKCE & Credential Store Tests
// =========================================================================

#[test]
fn oauth_pkce_generates_s256_and_validates_callback_state() {
    let mut cfg = SubscriptionClientConfiguration::default();
    assert_eq!(cfg.validate(), Err(OAuthError::RegistrationRequired));
    cfg.client_id = "freely-test-client".into();
    cfg.validate().unwrap();

    let pkce = PkceChallenge::generate();
    let auth_url = pkce
        .build_authorize_url("https://auth.x.ai/oauth2/authorize", &cfg)
        .unwrap();
    assert!(auth_url.as_str().contains("code_challenge_method=S256"));
    assert_eq!(
        pkce.validate_callback(&format!(
            "freely://oauth/callback?code=abc123&state={}",
            pkce.state
        )),
        Ok("abc123".into())
    );
    assert_eq!(
        pkce.validate_callback("freely://oauth/callback?code=abc123&state=wrong"),
        Err(OAuthError::InvalidCallback)
    );
    assert_eq!(
        pkce.validate_callback(&format!(
            "freely://oauth/callback?error=access_denied&state={}",
            pkce.state
        )),
        Err(OAuthError::Denied)
    );
    for query in [
        "code=one&code=two",
        "code=one&error=access_denied",
        "code=one&iss=https://issuer.invalid",
        "code=%0Abad",
    ] {
        let callback = format!("freely://oauth/callback?{query}&state={}", pkce.state);
        assert_eq!(
            pkce.validate_callback(&callback),
            Err(OAuthError::InvalidCallback)
        );
    }
    let callback = format!(
        "freely://oauth/callback?code=one&state={0}&state={0}",
        pkce.state
    );
    assert_eq!(
        pkce.validate_callback(&callback),
        Err(OAuthError::InvalidCallback)
    );
}

#[test]
fn credential_store_validates_and_roundtrips() {
    let mem = InMemoryCredentialStore::default();
    assert_eq!(mem.load().unwrap(), None);
    assert_eq!(
        mem.save("bad key with spaces"),
        Err(CredentialStoreError::InvalidCredential)
    );
    mem.save("xai-valid-key-0123").unwrap();
    assert_eq!(mem.load().unwrap().as_deref(), Some("xai-valid-key-0123"));
    mem.delete().unwrap();
    assert_eq!(mem.load().unwrap(), None);
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
#[test]
#[ignore = "writes one UUID-scoped synthetic item to the current user vault"]
fn isolated_native_api_key_vault_roundtrip() {
    let scope = uuid::Uuid::new_v4();
    #[cfg(target_os = "macos")]
    let store = macos_keychain::KeychainCredentialStore::new(
        format!("com.freely.roundtrip-test.{scope}"),
        "default",
    );
    #[cfg(target_os = "windows")]
    let store =
        windows_credman::WindowsCredentialStore::new(format!("Freely/roundtrip-test/{scope}"));
    struct Cleanup<'a>(&'a dyn CredentialStoring);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            let _ = self.0.delete();
        }
    }

    let _cleanup = Cleanup(&store);
    assert_eq!(store.load().unwrap(), None);
    store.save("synthetic-roundtrip-only").unwrap();
    assert_eq!(
        store.load().unwrap().as_deref(),
        Some("synthetic-roundtrip-only")
    );
    store.save("synthetic-updated").unwrap();
    assert_eq!(store.load().unwrap().as_deref(), Some("synthetic-updated"));
    store.delete().unwrap();
    assert_eq!(store.load().unwrap(), None);
    store.delete().unwrap();
}
