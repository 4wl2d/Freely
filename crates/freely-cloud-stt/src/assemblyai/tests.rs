use super::{AssemblyAiRecognizer, AssemblyAiRegion};
use freely_audio::{monotonic_uptime_seconds, AudioIngress, SourcePipeline};
use freely_core::{
    AudioSource, DiscontinuityCause, SourceEpoch, TranscriptEvent, TranscriptFinality,
};
use freely_stt::CloudSpeechError;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    future::Future,
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::timeout,
};
use tokio_tungstenite::{
    accept_hdr_async,
    tungstenite::{
        handshake::server::{Request, Response},
        http::header,
        protocol::{frame::coding::CloseCode, CloseFrame},
        Message,
    },
    WebSocketStream,
};
use url::Url;

const KEY: &str = "synthetic-assemblyai-fixture-key";
const MODEL: &str = "assemblyai-stt-3-7-realtime";
const SAMPLE_RATE: f64 = 16_000.0;
const CAPTURE_FRAME_SAMPLES: usize = 320;
const CAPTURE_FRAME_SECONDS: f64 = 0.02;
const CAPTURE_OFFSET: f64 = 0.15;
const DECODED_START_MS: u64 = 10;
const DECODED_END_MS: u64 = 80;
const SOURCE_EPOCH: SourceEpoch = SourceEpoch::new(7);
const TEST_DEADLINE: Duration = Duration::from_secs(5);

type ServerSocket = WebSocketStream<TcpStream>;

struct Fixture {
    pipeline: Arc<SourcePipeline>,
    ingress: Arc<AudioIngress>,
    origin: f64,
    events: mpsc::UnboundedReceiver<TranscriptEvent>,
    worker: JoinHandle<()>,
}

impl Fixture {
    fn new(address: SocketAddr) -> Self {
        let ingress = Arc::new(AudioIngress::default());
        let origin = monotonic_uptime_seconds() - 0.5;
        let pipeline = Arc::new(SourcePipeline::new_streaming(
            AudioSource::SystemAudio,
            SOURCE_EPOCH,
            ingress.clone(),
            Arc::new(recognizer(address)),
            origin,
            None,
        ));
        let (send, events) = mpsc::unbounded_channel();
        let running = pipeline.clone();
        let worker = tokio::spawn(async move {
            running.run(|event| send.send(event).unwrap()).await;
        });
        Self {
            pipeline,
            ingress,
            origin,
            events,
            worker,
        }
    }

    fn offer(&self, start: f64, frames: [f32; 5]) {
        for (index, sample) in frames.into_iter().enumerate() {
            self.ingress.offer(
                &[sample; CAPTURE_FRAME_SAMPLES],
                SAMPLE_RATE,
                self.origin + start + index as f64 * CAPTURE_FRAME_SECONDS,
            );
        }
    }

    async fn stop(self) {
        self.pipeline.stop();
        within(self.worker).await.unwrap();
        assert!(!self.ingress.is_accepting());
        assert!(self.pipeline.snapshot().cloud_failure.is_none());
    }
}

fn recognizer(address: SocketAddr) -> AssemblyAiRecognizer {
    let mut recognizer = AssemblyAiRecognizer::new(
        AssemblyAiRegion::EuropeanUnion,
        MODEL.into(),
        vec!["ru".into()],
        KEY,
    )
    .unwrap();
    recognizer.endpoint_override = Some(Url::parse(&format!("ws://{address}/v3/ws")).unwrap());
    recognizer
}

async fn within<T>(operation: impl Future<Output = T>) -> T {
    timeout(TEST_DEADLINE, operation)
        .await
        .expect("local AssemblyAI WebSocket fixture stalled")
}

async fn accept(listener: &TcpListener) -> ServerSocket {
    let (connection, _) = within(listener.accept()).await.unwrap();
    // Tungstenite fixes the callback's error type.
    #[allow(clippy::result_large_err)]
    let handshake = accept_hdr_async(connection, |request: &Request, response: Response| {
        assert_eq!(request.uri().path(), "/v3/ws");
        assert_eq!(request.headers()[header::AUTHORIZATION], KEY);
        assert_eq!(request.headers()["assemblyai-version"], "2025-05-12");
        let query = request.uri().query().unwrap();
        assert!(!query.contains(KEY));
        let fields: BTreeMap<_, _> = url::form_urlencoded::parse(query.as_bytes()).collect();
        for (field, expected) in [
            ("speech_model", MODEL),
            ("sample_rate", "16000"),
            ("encoding", "pcm_s16le"),
            ("language_codes", r#"["ru"]"#),
            ("inactivity_timeout", "30"),
        ] {
            assert_eq!(
                fields.get(field).map(|value| value.as_ref()),
                Some(expected)
            );
        }
        assert!(!fields.contains_key("token"));
        Ok(response)
    });
    within(handshake).await.unwrap()
}

async fn send(socket: &mut ServerSocket, message: Value) {
    within(socket.send(Message::Text(message.to_string().into())))
        .await
        .unwrap();
}

async fn begin(socket: &mut ServerSocket, model: &str) {
    let expires_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 60;
    send(
        socket,
        json!({
            "type": "Begin",
            "id": "0b98affd-a051-4c69-b0a1-45bf64538962",
            "expires_at": expires_at,
            "configuration": {"model": model}
        }),
    )
    .await;
}

async fn audio_packet(socket: &mut ServerSocket, samples: [i16; 5]) {
    let Message::Binary(bytes) = within(socket.next()).await.unwrap().unwrap() else {
        panic!("expected native binary PCM audio");
    };
    let expected: Vec<u8> = samples
        .into_iter()
        .flat_map(|sample| sample.to_le_bytes().repeat(CAPTURE_FRAME_SAMPLES))
        .collect();
    assert_eq!(bytes.as_ref(), expected.as_slice());
}

async fn expect_command(socket: &mut ServerSocket, expected: &str) {
    let Message::Text(command) = within(socket.next()).await.unwrap().unwrap() else {
        panic!("expected text control message");
    };
    assert_eq!(
        serde_json::from_str::<Value>(command.as_ref()).unwrap(),
        json!({"type": expected})
    );
}

async fn send_turn(socket: &mut ServerSocket, transcript: &str, final_turn: bool, formatted: bool) {
    send(
        socket,
        json!({
            "type": "Turn",
            "turn_order": 0,
            "transcript": transcript,
            "utterance": if final_turn { transcript } else { "" },
            "end_of_turn": final_turn,
            "turn_is_formatted": formatted,
            "end_of_turn_confidence": if final_turn { 1.0 } else { 0.1 },
            "words": [{
                "start": DECODED_START_MS,
                "end": DECODED_END_MS,
                "text": transcript,
                "confidence": 0.95,
                "word_is_final": final_turn,
            }]
        }),
    )
    .await;
}

async fn finish(socket: &mut ServerSocket, audio_duration_seconds: f64) {
    send(
        socket,
        json!({
            "type": "Termination",
            "audio_duration_seconds": audio_duration_seconds,
            "session_duration_seconds": 0.5
        }),
    )
    .await;
}

async fn closed(socket: &mut ServerSocket) {
    assert!(matches!(
        within(socket.next()).await,
        None | Some(Err(_)) | Some(Ok(Message::Close(_)))
    ));
}

#[tokio::test]
async fn stream_batches_real_pcm_and_revises_the_same_timed_turn() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let (observed_unformatted, wait_unformatted) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let mut socket = accept(&listener).await;
        begin(&mut socket, MODEL).await;
        audio_packet(&mut socket, [8192, -16384, 0, 4096, -4096]).await;
        send(
            &mut socket,
            json!({
                "type": "SpeechStarted",
                "timestamp": DECODED_START_MS,
                "confidence": 0.95
            }),
        )
        .await;
        send_turn(&mut socket, "проверка", false, true).await;
        expect_command(&mut socket, "ForceEndpoint").await;
        send_turn(&mut socket, "проверка текста", true, false).await;
        within(wait_unformatted).await.unwrap();
        send_turn(&mut socket, "Проверка текста.", true, true).await;
        closed(&mut socket).await;
    });

    let mut fixture = Fixture::new(address);
    fixture.offer(CAPTURE_OFFSET, [0.25, -0.5, 0.0, 0.125, -0.125]);
    let TranscriptEvent::Upsert(partial) = within(fixture.events.recv()).await.unwrap() else {
        panic!("expected a partial turn");
    };
    assert_eq!(partial.text, "проверка");
    assert_eq!(partial.finality, TranscriptFinality::Partial);
    assert_eq!(partial.source, AudioSource::SystemAudio);
    assert_eq!(partial.stream_epoch, SOURCE_EPOCH);
    assert!((partial.start_time - CAPTURE_OFFSET - DECODED_START_MS as f64 / 1_000.0).abs() < 1e-6);
    assert!((partial.end_time - CAPTURE_OFFSET - DECODED_END_MS as f64 / 1_000.0).abs() < 1e-6);
    assert!(fixture.pipeline.finalize_utterance());
    let TranscriptEvent::Upsert(unformatted) = within(fixture.events.recv()).await.unwrap() else {
        panic!("expected the pending unformatted turn");
    };
    assert_eq!(unformatted.id, partial.id);
    assert_eq!(unformatted.finality, TranscriptFinality::Partial);
    assert!(unformatted.revision > partial.revision);
    observed_unformatted.send(()).unwrap();
    let TranscriptEvent::Finalize(final_turn) = within(fixture.events.recv()).await.unwrap() else {
        panic!("expected a completed turn");
    };
    assert_eq!(final_turn.text, "Проверка текста.");
    assert_eq!(final_turn.finality, TranscriptFinality::Final);
    assert_eq!(final_turn.id, partial.id);
    assert_eq!(final_turn.sequence, partial.sequence);
    assert_eq!(final_turn.start_time, partial.start_time);
    assert_eq!(final_turn.end_time, partial.end_time);
    assert!(final_turn.revision > unformatted.revision);

    fixture.stop().await;
    within(server).await.unwrap();
}

#[tokio::test]
async fn capture_gap_reopens_with_only_new_audio_and_a_fresh_clock_origin() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let mut first = accept(&listener).await;
        begin(&mut first, MODEL).await;
        audio_packet(&mut first, [8192; 5]).await;
        send_turn(&mut first, "раньше", false, true).await;
        expect_command(&mut first, "Terminate").await;
        finish(&mut first, 0.1).await;

        let mut second = accept(&listener).await;
        begin(&mut second, MODEL).await;
        audio_packet(&mut second, [-16384; 5]).await;
        send_turn(&mut second, "Дальше.", true, true).await;
        closed(&mut second).await;
    });

    let mut fixture = Fixture::new(address);
    fixture.offer(CAPTURE_OFFSET, [0.25; 5]);
    let TranscriptEvent::Upsert(old) = within(fixture.events.recv()).await.unwrap() else {
        panic!("expected the previous connection's partial turn");
    };
    let after_gap = CAPTURE_OFFSET + 0.4;
    fixture.offer(after_gap, [-0.5; 5]);
    let mut gap_seen = false;
    let mut previous_retracted = false;
    let new = loop {
        match within(fixture.events.recv()).await.unwrap() {
            TranscriptEvent::Gap(gap) => {
                assert_eq!(gap.cause, DiscontinuityCause::DeviceChanged);
                gap_seen = true;
            }
            TranscriptEvent::Retract { id, revision, .. } => {
                assert_eq!(id, old.id);
                assert!(revision > old.revision);
                previous_retracted = true;
            }
            TranscriptEvent::Finalize(turn) => break turn,
            _ => panic!("unexpected event after resetting the capture clock"),
        }
    };
    assert!(gap_seen);
    assert!(previous_retracted);
    assert_eq!(new.text, "Дальше.");
    assert_ne!(new.id, old.id);
    assert!(new.sequence > old.sequence);
    assert!((new.start_time - after_gap - DECODED_START_MS as f64 / 1_000.0).abs() < 1e-6);
    fixture.stop().await;
    within(server).await.unwrap();
}

#[tokio::test]
async fn expired_provider_session_reopens_only_on_fresh_authorized_audio() {
    for text_error in [true, false] {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let (expire, expire_requested) = oneshot::channel();
        let (old_retired, ready_for_audio) = oneshot::channel();
        let server = tokio::spawn(async move {
            let mut first = accept(&listener).await;
            begin(&mut first, MODEL).await;
            audio_packet(&mut first, [8192; 5]).await;
            send_turn(&mut first, "до истечения", false, true).await;
            within(expire_requested).await.unwrap();
            if text_error {
                send(
                    &mut first,
                    json!({"type": "Error", "error_code": 3008, "error": "fixture private detail"}),
                )
                .await;
            } else {
                within(first.send(Message::Close(Some(CloseFrame {
                    code: CloseCode::from(3008),
                    reason: "fixture private detail".into(),
                }))))
                .await
                .unwrap();
            }
            closed(&mut first).await;
            tokio::select! {
                biased;
                _ = listener.accept() => panic!("adapter reconnected without new audio"),
                () = std::future::ready(()) => {}
            }
            old_retired.send(()).unwrap();
            let mut second = accept(&listener).await;
            begin(&mut second, MODEL).await;
            audio_packet(&mut second, [-16384; 5]).await;
            send_turn(&mut second, "После переподключения.", true, true).await;
            closed(&mut second).await;
        });

        let mut fixture = Fixture::new(address);
        fixture.offer(CAPTURE_OFFSET, [0.25; 5]);
        let Some(TranscriptEvent::Upsert(old)) = within(fixture.events.recv()).await else {
            panic!("expected a visible partial before expiry");
        };
        expire.send(()).unwrap();
        assert!(matches!(
            within(fixture.events.recv()).await,
            Some(TranscriptEvent::Retract { id, revision, .. })
                if id == old.id && revision > old.revision
        ));
        within(ready_for_audio).await.unwrap();
        let last_write = CAPTURE_OFFSET + 5.0 * CAPTURE_FRAME_SECONDS;
        let after_expiry = last_write
            + if text_error {
                CAPTURE_FRAME_SECONDS
            } else {
                0.0
            };
        fixture.offer(after_expiry, [-0.5; 5]);
        let Some(TranscriptEvent::Gap(gap)) = within(fixture.events.recv()).await else {
            panic!("expected an expiry boundary");
        };
        assert_eq!(gap.source, AudioSource::SystemAudio);
        assert_eq!(gap.stream_epoch, SOURCE_EPOCH);
        assert_eq!(gap.cause, DiscontinuityCause::DecodingFailure);
        assert!((gap.start_time - last_write).abs() < 1e-6);
        assert!((gap.end_time - after_expiry).abs() < 1e-6);
        assert_eq!(gap.lost_duration, None);
        let Some(TranscriptEvent::Finalize(new)) = within(fixture.events.recv()).await else {
            panic!("expected a final from the renewed connection");
        };
        assert_eq!(new.text, "После переподключения.");
        assert_ne!(new.id, old.id);
        assert!(new.sequence > old.sequence);
        assert!((new.start_time - after_expiry - DECODED_START_MS as f64 / 1_000.0).abs() < 1e-6);
        fixture.stop().await;
        within(server).await.unwrap();
    }
}

#[tokio::test]
async fn connection_probe_checks_begin_and_terminates_without_audio() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let mut socket = accept(&listener).await;
        begin(&mut socket, MODEL).await;
        expect_command(&mut socket, "Terminate").await;
        finish(&mut socket, 0.0).await;
        closed(&mut socket).await;
    });
    within(recognizer(address).verify_connection())
        .await
        .unwrap();
    within(server).await.unwrap();
}

#[tokio::test]
async fn only_the_documented_policy_violation_is_a_session_rate_limit() {
    const RATE_REASON: &str = "Unauthorized Connection: Too many concurrent sessions";
    let error_frame = |reason: Value| {
        Message::Text(
            json!({"type": "Error", "error_code": 1008, "error": reason})
                .to_string()
                .into(),
        )
    };
    let close_frame = |reason: &'static str| {
        Message::Close(Some(CloseFrame {
            code: CloseCode::Policy,
            reason: reason.into(),
        }))
    };
    for (message, after_begin, expected) in [
        (
            error_frame(json!(RATE_REASON)),
            false,
            CloudSpeechError::RateLimited,
        ),
        (
            error_frame(json!(RATE_REASON)),
            true,
            CloudSpeechError::RateLimited,
        ),
        (
            close_frame(RATE_REASON),
            false,
            CloudSpeechError::RateLimited,
        ),
        (
            close_frame("See Error message for details"),
            false,
            CloudSpeechError::Authentication,
        ),
        (
            error_frame(json!("Unauthorized Connection: Invalid API key")),
            false,
            CloudSpeechError::Authentication,
        ),
        (
            error_frame(json!(format!("{RATE_REASON}: private fixture detail"))),
            false,
            CloudSpeechError::Authentication,
        ),
        (
            error_frame(json!({"private": "fixture detail"})),
            false,
            CloudSpeechError::Authentication,
        ),
    ] {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut socket = accept(&listener).await;
            if after_begin {
                begin(&mut socket, MODEL).await;
                audio_packet(&mut socket, [8192; 5]).await;
            }
            within(socket.send(message)).await.unwrap();
            closed(&mut socket).await;
            listener
        });

        let fixture = Fixture::new(address);
        fixture.offer(CAPTURE_OFFSET, [0.25; 5]);
        within(fixture.worker).await.unwrap();
        let snapshot = fixture.pipeline.snapshot();
        assert_eq!(snapshot.cloud_failure, Some(expected));
        assert_eq!(snapshot.failure, Some(expected.to_string()));
        assert!(!fixture.ingress.is_accepting());
        let listener = within(server).await.unwrap();
        tokio::select! {
            biased;
            _ = listener.accept() => panic!("adapter retried a rejected session"),
            () = std::future::ready(()) => {}
        }
    }
}

#[tokio::test]
async fn an_unexpected_effective_model_receives_no_audio() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let mut socket = accept(&listener).await;
        begin(&mut socket, "universal-3-6-pro").await;
        match within(socket.next()).await {
            None | Some(Err(_) | Ok(Message::Close(_))) => {}
            Some(Ok(Message::Text(command))) => {
                assert_eq!(
                    serde_json::from_str::<Value>(command.as_ref()).unwrap(),
                    json!({"type": "Terminate"})
                );
                finish(&mut socket, 0.0).await;
                closed(&mut socket).await;
            }
            _ => panic!("the unexpected model must not receive capture audio"),
        }
    });

    let mut fixture = Fixture::new(address);
    fixture.offer(CAPTURE_OFFSET, [0.25; 5]);
    within(fixture.worker).await.unwrap();
    assert!(fixture.pipeline.snapshot().cloud_failure.is_some());
    let TranscriptEvent::Gap(gap) = fixture.events.try_recv().unwrap() else {
        panic!("expected a decoding gap after the rejected connection");
    };
    assert_eq!(gap.cause, DiscontinuityCause::DecodingFailure);
    assert!(fixture.events.try_recv().is_err());
    within(server).await.unwrap();
}
