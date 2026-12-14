//! Loopback HTTP tests for retry policy, deadlines and cancellation.

use freely_llm::*;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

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
    let cfg = XaiConfiguration {
        endpoint_url: format!("http://{addr}/v1/responses"),
        ..XaiConfiguration::default()
    };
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
