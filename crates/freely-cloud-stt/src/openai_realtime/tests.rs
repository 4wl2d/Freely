use super::{OpenAiRealtimeRecognizer, DEFAULT_MODEL_ID, ENDPOINT};
use crate::test_support::{within, Fixture};
use base64::{engine::general_purpose::STANDARD, Engine};
use freely_core::{
    AudioSource, DiscontinuityCause, SourceEpoch, TranscriptEvent, TranscriptFinality,
};
use freely_stt::CloudSpeechError;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::atomic::Ordering,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};
use tokio_tungstenite::{
    accept_hdr_async,
    tungstenite::{
        handshake::server::{Request, Response},
        http::header,
        Message,
    },
    WebSocketStream,
};
use url::Url;

const KEY: &str = "sk-synthetic-realtime-test-key";
const RATE: f64 = 24_000.0;
const FRAME_DURATION: f64 = 0.06;
const FRAME_SAMPLES: usize = 1440;
const CAPTURE_OFFSET: f64 = 0.15;
const CLOCK_TOLERANCE: f64 = 1e-6;
const STOP_DEADLINE: Duration = Duration::from_secs(2);
const SOURCE_EPOCH: SourceEpoch = SourceEpoch::new(11);

type ServerSocket = WebSocketStream<TcpStream>;

fn recognizer_at(addr: SocketAddr) -> OpenAiRealtimeRecognizer {
    let mut recognizer =
        OpenAiRealtimeRecognizer::new(DEFAULT_MODEL_ID.to_owned(), Some("ru".to_owned()), KEY)
            .unwrap();
    recognizer.endpoint_override =
        Some(Url::parse(&format!("ws://{addr}/v1/realtime?intent=transcription")).unwrap());
    recognizer
}

async fn accept_session(listener: &TcpListener) -> ServerSocket {
    let (tcp, _) = within(listener.accept()).await.unwrap();
    // The handshake callback's error type is fixed by Tungstenite.
    #[allow(clippy::result_large_err)]
    let socket = accept_hdr_async(tcp, |request: &Request, response: Response| {
        assert_eq!(request.uri().path(), "/v1/realtime");
        assert_eq!(request.uri().query(), Some("intent=transcription"));
        assert_eq!(
            request.headers()[header::AUTHORIZATION],
            format!("Bearer {KEY}")
        );
        Ok(response)
    });
    within(socket).await.unwrap()
}

async fn read_event(socket: &mut ServerSocket) -> Value {
    let Some(Ok(Message::Text(text))) = within(socket.next()).await else {
        panic!("expected a Realtime event");
    };
    serde_json::from_str(text.as_ref()).unwrap()
}

async fn send_event(socket: &mut ServerSocket, event: Value) {
    within(socket.send(Message::Text(event.to_string().into())))
        .await
        .unwrap();
}

async fn read_session_update(socket: &mut ServerSocket, session_id: &str) -> Value {
    send_event(
        socket,
        json!({
            "type": "session.created",
            "event_id": "event_created",
            "session": {"id": session_id, "type": "transcription"}
        }),
    )
    .await;
    let update = read_event(socket).await;
    assert_eq!(update["type"], "session.update");
    let session = &update["session"];
    assert_eq!(session["type"], "transcription");
    let input = &session["audio"]["input"];
    assert_eq!(input["format"], json!({"type":"audio/pcm","rate":24000}));
    assert_eq!(input["transcription"]["model"], DEFAULT_MODEL_ID);
    assert_eq!(input["transcription"]["languages"], json!(["ru"]));
    assert!(input["transcription"].get("language").is_none());
    assert_eq!(input.get("turn_detection"), Some(&Value::Null));
    let mut effective = session.clone();
    effective["id"] = json!(session_id);
    effective
}

async fn acknowledge_session(socket: &mut ServerSocket, effective: Value) {
    send_event(
        socket,
        json!({"type":"session.updated","event_id":"event_updated","session":effective}),
    )
    .await;
}

async fn expect_pcm(socket: &mut ServerSocket, expected_sample: i16) {
    let expected_bytes = expected_sample.to_le_bytes().repeat(FRAME_SAMPLES);
    let mut offset = 0;
    within(async {
        while offset < expected_bytes.len() {
            let append = read_event(socket).await;
            assert_eq!(append["type"], "input_audio_buffer.append");
            let bytes = STANDARD.decode(append["audio"].as_str().unwrap()).unwrap();
            assert!(!bytes.is_empty());
            assert_eq!(bytes.len() % 2, 0, "PCM16 samples must stay aligned");
            assert!(offset + bytes.len() <= expected_bytes.len());
            assert_eq!(
                bytes.as_slice(),
                &expected_bytes[offset..offset + bytes.len()]
            );
            offset += bytes.len();
        }
    })
    .await;
}

async fn expect_disconnected(socket: &mut ServerSocket) {
    assert!(matches!(
        timeout(STOP_DEADLINE, socket.next()).await.unwrap(),
        None | Some(Err(_)) | Some(Ok(Message::Close(_)))
    ));
}

#[tokio::test]
async fn connection_probe_configures_transcription_and_closes_without_audio() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let recognizer = recognizer_at(listener.local_addr().unwrap());
    crate::test_support::deny_upgrade(&listener, recognizer.verify_connection()).await;
    let server = async {
        let mut socket = accept_session(&listener).await;
        let effective = read_session_update(&mut socket, "sess_probe").await;
        acknowledge_session(&mut socket, effective).await;
        expect_disconnected(&mut socket).await;
    };
    let (result, ()) = within(async { tokio::join!(recognizer.verify_connection(), server) }).await;
    assert_eq!(result, Ok(()));
}

#[tokio::test]
async fn connection_probe_rejects_an_unexpected_effective_model_without_audio() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let recognizer = recognizer_at(listener.local_addr().unwrap());
    let server = async {
        let mut socket = accept_session(&listener).await;
        let mut effective = read_session_update(&mut socket, "sess_probe_mismatch").await;
        effective["audio"]["input"]["transcription"]["model"] = json!("gpt-transcribe");
        acknowledge_session(&mut socket, effective).await;
        expect_disconnected(&mut socket).await;
    };
    let (result, ()) = within(async { tokio::join!(recognizer.verify_connection(), server) }).await;
    assert_eq!(result, Err(CloudSpeechError::Protocol));
}

async fn send_delta(socket: &mut ServerSocket, item_id: &str, delta: &str) {
    send_event(
        socket,
        json!({
            "type": "conversation.item.input_audio_transcription.delta",
            "event_id": format!("delta_{item_id}"),
            "item_id": item_id,
            "content_index": 0,
            "delta": delta
        }),
    )
    .await;
}

#[tokio::test]
async fn verifies_configuration_before_streaming_pcm_and_fences_transcript_to_committed_audio() {
    assert_eq!(
        ENDPOINT,
        "wss://api.openai.com/v1/realtime?intent=transcription"
    );
    assert_eq!(DEFAULT_MODEL_ID, "gpt-live-transcribe");
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let mut socket = accept_session(&listener).await;
        assert!(
            timeout(Duration::from_millis(100), socket.next())
                .await
                .is_err(),
            "client must wait for session.created before configuring transcription"
        );
        let effective = read_session_update(&mut socket, "sess_local").await;
        assert!(
            timeout(Duration::from_millis(100), socket.next())
                .await
                .is_err(),
            "captured audio was already queued, but the session was not confirmed"
        );
        acknowledge_session(&mut socket, effective).await;

        expect_pcm(&mut socket, -16384).await;
        send_delta(&mut socket, "item_first", "Проверка").await;
        expect_pcm(&mut socket, 8192).await;
        assert_eq!(
            read_event(&mut socket).await["type"],
            "input_audio_buffer.commit"
        );
        send_event(
            &mut socket,
            json!({
                "type": "input_audio_buffer.committed",
                "event_id": "event_committed",
                "item_id": "item_first",
                "previous_item_id": null
            }),
        )
        .await;
        send_event(
            &mut socket,
            json!({
                "type": "conversation.item.input_audio_transcription.completed",
                "event_id": "event_completed",
                "item_id": "item_first",
                "content_index": 0,
                "transcript": "Проверка связи."
            }),
        )
        .await;
        expect_disconnected(&mut socket).await;
    });

    let Fixture {
        pipeline,
        audio,
        origin,
        mut events,
        worker,
    } = Fixture::start(recognizer_at(addr), SOURCE_EPOCH);
    audio.offer(&[-0.5; FRAME_SAMPLES], RATE, origin + CAPTURE_OFFSET);
    let Some(TranscriptEvent::Upsert(interim)) = within(events.recv()).await else {
        panic!("live delta must be available before another frame or commit");
    };
    assert_eq!(interim.text, "Проверка");
    assert_eq!(interim.finality, TranscriptFinality::Partial);
    assert_eq!(interim.source, AudioSource::SystemAudio);
    assert_eq!(interim.stream_epoch, SOURCE_EPOCH);
    assert!((interim.start_time - CAPTURE_OFFSET).abs() < CLOCK_TOLERANCE);
    assert!((interim.end_time - CAPTURE_OFFSET - FRAME_DURATION).abs() < CLOCK_TOLERANCE);

    audio.offer(
        &[0.25; FRAME_SAMPLES],
        RATE,
        origin + CAPTURE_OFFSET + FRAME_DURATION,
    );
    assert!(pipeline.finalize_utterance());
    let terminal = within(async {
        while let Some(event) = events.recv().await {
            match event {
                TranscriptEvent::Finalize(segment) => return segment,
                TranscriptEvent::Upsert(segment) => assert_eq!(segment.id, interim.id),
                _ => panic!("expected only updates to the current committed item"),
            }
        }
        panic!("stream closed without the committed transcript");
    })
    .await;
    assert_eq!(terminal.text, "Проверка связи.");
    assert_eq!(terminal.finality, TranscriptFinality::Final);
    assert_eq!(terminal.id, interim.id);
    assert_eq!(terminal.sequence, interim.sequence);
    assert!(terminal.revision > interim.revision);
    assert_eq!(terminal.source, AudioSource::SystemAudio);
    assert_eq!(terminal.stream_epoch, SOURCE_EPOCH);
    assert!((terminal.start_time - CAPTURE_OFFSET).abs() < CLOCK_TOLERANCE);
    assert!((terminal.end_time - CAPTURE_OFFSET - FRAME_DURATION * 2.0).abs() < CLOCK_TOLERANCE);

    pipeline.cancel_token().store(true, Ordering::Release);
    audio.offer(
        &[0.75; FRAME_SAMPLES],
        RATE,
        origin + CAPTURE_OFFSET + FRAME_DURATION * 2.0,
    );
    timeout(STOP_DEADLINE, worker).await.unwrap().unwrap();
    within(server).await.unwrap();
    assert!(pipeline.snapshot().cloud_failure.is_none());
    assert!(!audio.is_accepting());
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn effective_model_mismatch_refuses_to_send_audio() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let client = Fixture::start(recognizer_at(listener.local_addr().unwrap()), SOURCE_EPOCH);
    let server = tokio::spawn(async move {
        let mut socket = accept_session(&listener).await;
        let mut effective = read_session_update(&mut socket, "sess_mismatch").await;
        effective["audio"]["input"]["transcription"]["model"] = json!("gpt-transcribe");
        acknowledge_session(&mut socket, effective).await;
        expect_disconnected(&mut socket).await;
    });
    client
        .audio
        .offer(&[0.25; FRAME_SAMPLES], RATE, client.origin + CAPTURE_OFFSET);
    within(client.worker).await.unwrap();
    within(server).await.unwrap();
    assert_eq!(
        client.pipeline.snapshot().cloud_failure,
        Some(CloudSpeechError::Protocol)
    );
}

#[tokio::test]
async fn previously_revoked_consent_prevents_a_connection_even_with_queued_audio() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let client = Fixture::start_prepared(
        recognizer_at(listener.local_addr().unwrap()),
        SOURCE_EPOCH,
        |pipeline, audio, origin| {
            audio.offer(&[0.25; FRAME_SAMPLES], RATE, origin + CAPTURE_OFFSET);
            pipeline.cancel_token().store(true, Ordering::Release);
        },
    );
    within(async {
        tokio::select! {
            biased;
            _ = listener.accept() => panic!("connected after consent was revoked"),
            finished = client.worker => finished.unwrap(),
        }
    })
    .await;
    assert!(client.pipeline.snapshot().cloud_failure.is_none());
    assert!(!client.audio.is_accepting());
}

async fn reject_upgrade(listener: TcpListener, response: String) {
    let (mut tcp, _) = within(listener.accept()).await.unwrap();
    within(async {
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            assert!(request.len() < 4096, "oversized fixture handshake");
            request.push(tcp.read_u8().await.unwrap());
        }
        tcp.write_all(response.as_bytes()).await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn capture_gap_retracts_old_partial_and_rebases_new_audio_before_typed_server_failure() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let Fixture {
        pipeline,
        audio,
        origin,
        mut events,
        worker,
    } = Fixture::start(recognizer_at(listener.local_addr().unwrap()), SOURCE_EPOCH);
    let (fresh_seen, report_failure) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let mut first = accept_session(&listener).await;
        let config = read_session_update(&mut first, "sess_before_gap").await;
        acknowledge_session(&mut first, config).await;
        expect_pcm(&mut first, 8192).await;
        send_delta(&mut first, "item_before_gap", "Earlier partial.").await;

        // No commit or audio from after the gap may be written on this socket.
        expect_disconnected(&mut first).await;
        let mut second = accept_session(&listener).await;
        let config = read_session_update(&mut second, "sess_after_gap").await;
        acknowledge_session(&mut second, config).await;
        expect_pcm(&mut second, -16384).await;
        send_delta(&mut second, "item_after_gap", "После разрыва.").await;
        within(report_failure).await.unwrap();
        send_event(
            &mut second,
            json!({
                "type": "error",
                "event_id": "event_rejected",
                "error": {
                    "type": "rate_limit_error",
                    "code": "rate_limit_exceeded",
                    "message": "Fixture-private provider details"
                }
            }),
        )
        .await;
        expect_disconnected(&mut second).await;
    });

    audio.offer(&[0.25; FRAME_SAMPLES], RATE, origin + CAPTURE_OFFSET);
    let Some(TranscriptEvent::Upsert(old)) = within(events.recv()).await else {
        panic!("expected a provisional transcript before the capture gap");
    };
    assert_eq!(old.text, "Earlier partial.");

    let after_gap = CAPTURE_OFFSET + 0.3;
    audio.offer(&[-0.5; FRAME_SAMPLES], RATE, origin + after_gap);
    let fresh = within(async {
        let mut saw_gap = false;
        let mut retracted_old = false;
        while let Some(event) = events.recv().await {
            match event {
                TranscriptEvent::Gap(gap) => {
                    assert_eq!(gap.cause, DiscontinuityCause::DeviceChanged);
                    saw_gap = true;
                }
                TranscriptEvent::Retract { id, .. } => {
                    assert_eq!(id, old.id);
                    retracted_old = true;
                }
                TranscriptEvent::Upsert(segment) => {
                    assert!(saw_gap && retracted_old);
                    return segment;
                }
                _ => panic!("unexpected final from the old connection"),
            }
        }
        panic!("the fresh connection did not publish a partial");
    })
    .await;
    assert_ne!(fresh.id, old.id);
    assert!(fresh.sequence > old.sequence);
    assert_eq!(fresh.source, old.source);
    assert_eq!(fresh.stream_epoch, old.stream_epoch);
    assert!((fresh.start_time - after_gap).abs() < CLOCK_TOLERANCE);
    assert!((fresh.end_time - after_gap - FRAME_DURATION).abs() < CLOCK_TOLERANCE);
    fresh_seen.send(()).unwrap();

    within(worker).await.unwrap();
    within(server).await.unwrap();
    let snapshot = pipeline.snapshot();
    assert_eq!(snapshot.cloud_failure, Some(CloudSpeechError::RateLimited));
    assert!(!format!("{snapshot:?}").contains("Fixture-private provider details"));
}

async fn two_commits_with_only_the_second_complete() -> (Fixture, ServerSocket) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let client = Fixture::start(recognizer_at(listener.local_addr().unwrap()), SOURCE_EPOCH);
    let start = client.origin + CAPTURE_OFFSET;
    let offer = |index: i32| {
        client.audio.offer(
            &[0.25; FRAME_SAMPLES],
            RATE,
            start + f64::from(index) * FRAME_DURATION,
        );
    };
    offer(0);
    let mut socket = accept_session(&listener).await;
    let config = read_session_update(&mut socket, "sess_delayed").await;
    acknowledge_session(&mut socket, config).await;
    for (index, id, previous) in [(0, "a", None), (2, "b", Some("a"))] {
        if index > 0 {
            offer(index);
        }
        expect_pcm(&mut socket, 8192).await;
        offer(index + 1);
        expect_pcm(&mut socket, 8192).await;
        assert!(client.pipeline.finalize_utterance());
        assert_eq!(
            read_event(&mut socket).await["type"],
            "input_audio_buffer.commit"
        );
        send_event(
            &mut socket,
            json!({
                "type": "input_audio_buffer.committed",
                "item_id": id,
                "previous_item_id": previous
            }),
        )
        .await;
    }
    send_event(
        &mut socket,
        json!({
            "type": "conversation.item.input_audio_transcription.completed",
            "item_id": "b",
            "content_index": 0,
            "transcript": "Second turn."
        }),
    )
    .await;
    (client, socket)
}

async fn assert_retired_turns(client: &mut Fixture) {
    let Some(TranscriptEvent::Gap(gap)) = within(client.events.recv()).await else {
        panic!("expected a gap for the unfinished first turn");
    };
    assert!((gap.start_time - CAPTURE_OFFSET).abs() < CLOCK_TOLERANCE);
    assert!((gap.end_time - CAPTURE_OFFSET - 2.0 * FRAME_DURATION).abs() < CLOCK_TOLERANCE);
    let Some(TranscriptEvent::Finalize(done)) = within(client.events.recv()).await else {
        panic!("expected the acknowledged second turn to survive connection teardown");
    };
    assert_eq!(done.text, "Second turn.");
    assert_eq!(done.start_time, gap.end_time);
    assert!((done.end_time - CAPTURE_OFFSET - 4.0 * FRAME_DURATION).abs() < CLOCK_TOLERANCE);
}

#[tokio::test]
async fn expiry_retires_incomplete_commits_before_publishing_later_completed_items() {
    let (mut client, mut socket) = two_commits_with_only_the_second_complete().await;
    send_event(
        &mut socket,
        json!({
            "type": "error", "error": {"code": "session_expired"}
        }),
    )
    .await;
    expect_disconnected(&mut socket).await;
    assert_retired_turns(&mut client).await;
    client.pipeline.stop();
    within(client.worker).await.unwrap();
}

#[tokio::test]
async fn a_provider_failure_keeps_earlier_acknowledged_finals_in_audio_order() {
    let (mut client, mut socket) = two_commits_with_only_the_second_complete().await;
    send_event(
        &mut socket,
        json!({"type": "error", "error": {"code": "rate_limit_exceeded"}}),
    )
    .await;
    expect_disconnected(&mut socket).await;
    within(&mut client.worker).await.unwrap();
    assert_eq!(
        client.pipeline.snapshot().cloud_failure,
        Some(CloudSpeechError::RateLimited)
    );
    assert_retired_turns(&mut client).await;
    // The source supervisor reports the connection failure after draining finals.
    assert!(matches!(
        client.events.try_recv(),
        Ok(TranscriptEvent::Gap(_))
    ));
    assert!(client.events.try_recv().is_err());
}

#[tokio::test]
async fn expired_session_recovers_only_on_new_authorized_audio_and_limits_redials() {
    for revoke in [false, true] {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let Fixture {
            pipeline,
            audio,
            origin,
            mut events,
            worker,
        } = Fixture::start(recognizer_at(listener.local_addr().unwrap()), SOURCE_EPOCH);
        let expired = json!({
            "type": "error",
            "error": {"type": "invalid_request_error", "code": "session_expired"}
        });
        audio.offer(&[0.25; FRAME_SAMPLES], RATE, origin + CAPTURE_OFFSET);
        let mut first = accept_session(&listener).await;
        let config = read_session_update(&mut first, "sess_first").await;
        acknowledge_session(&mut first, config).await;
        expect_pcm(&mut first, 8192).await;
        send_delta(&mut first, "item_old", "First").await;
        let Some(TranscriptEvent::Upsert(old)) = within(events.recv()).await else {
            panic!("expected a provisional transcript before expiry");
        };
        send_event(&mut first, expired.clone()).await;
        expect_disconnected(&mut first).await;
        assert!(matches!(
            within(events.recv()).await,
            Some(TranscriptEvent::Retract { id, revision, .. })
                if id == old.id && revision > old.revision
        ));
        let Some(TranscriptEvent::Gap(gap)) = within(events.recv()).await else {
            panic!("expected unfinished audio to be marked as lost");
        };
        assert_eq!(gap.cause, DiscontinuityCause::DecodingFailure);
        assert!((gap.start_time - CAPTURE_OFFSET).abs() < CLOCK_TOLERANCE);
        let next_time = CAPTURE_OFFSET + FRAME_DURATION;
        assert!((gap.end_time - next_time).abs() < CLOCK_TOLERANCE);
        assert!(audio.is_accepting());
        if revoke {
            pipeline.cancel_token().store(true, Ordering::Release);
        }
        audio.offer(&[-0.5; FRAME_SAMPLES], RATE, origin + next_time);
        if !revoke {
            let mut second = accept_session(&listener).await;
            let config = read_session_update(&mut second, "sess_second").await;
            acknowledge_session(&mut second, config).await;
            expect_pcm(&mut second, -16384).await;
            send_delta(&mut second, "item_new", "Second").await;
            let Some(TranscriptEvent::Upsert(new)) = within(events.recv()).await else {
                panic!("expected a new interim transcript after expiry");
            };
            assert_eq!(new.text, "Second");
            assert_ne!(new.id, old.id);
            assert!(new.sequence > old.sequence);
            assert!((new.start_time - next_time).abs() < CLOCK_TOLERANCE);
            send_event(&mut second, expired).await;
            expect_disconnected(&mut second).await;
        }
        within(worker).await.unwrap();
        assert!(!audio.is_accepting());
        assert_eq!(
            pipeline.snapshot().cloud_failure,
            (!revoke).then_some(CloudSpeechError::Disconnected)
        );
        tokio::select! {
            biased;
            _ = listener.accept() => panic!("unexpected additional session"),
            () = std::future::ready(()) => {}
        }
    }
}

#[tokio::test]
async fn upgrade_redirect_cannot_reach_another_recipient() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let redirect = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let client = Fixture::start(recognizer_at(listener.local_addr().unwrap()), SOURCE_EPOCH);
    let addr = redirect.local_addr().unwrap();
    let server = tokio::spawn(reject_upgrade(
        listener,
        format!(
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: ws://{addr}/other\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ),
    ));
    client
        .audio
        .offer(&[0.25; FRAME_SAMPLES], RATE, client.origin + CAPTURE_OFFSET);
    within(async {
        tokio::select! {
            biased;
            _ = redirect.accept() => panic!("attempted to follow the redirect"),
            finished = client.worker => finished.unwrap(),
        }
    })
    .await;
    within(server).await.unwrap();
    assert_eq!(
        client.pipeline.snapshot().cloud_failure,
        Some(CloudSpeechError::RedirectDenied)
    );
}
