use super::{ElevenLabsRecognizer, ElevenLabsRegion};
use base64::{engine::general_purpose::STANDARD, Engine};
use freely_audio::{monotonic_uptime_seconds, AudioIngress, SourcePipeline};
use freely_core::{
    AudioSource, DiscontinuityCause, SourceEpoch, TranscriptEvent, TranscriptFinality,
};
use freely_stt::CloudSpeechError;
use futures_util::{FutureExt, SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    future::Future,
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::mpsc,
    task::JoinHandle,
    time::timeout,
};
use tokio_tungstenite::{
    accept_hdr_async,
    tungstenite::{
        handshake::server::{Request, Response},
        Message,
    },
    WebSocketStream,
};
use url::Url;

const PATH: &str = "/v1/speech-to-text/realtime";
const KEY: &str = "synthetic-scribe-fixture-key";
const MODEL: &str = "scribe_v2_realtime";
const RATE: f64 = 16_000.0;
const FRAME_SAMPLES: usize = 1_600;
const FRAME_DURATION: f64 = 0.1;
const OFFSET: f64 = 0.25;
const SOURCE_EPOCH: SourceEpoch = SourceEpoch::new(13);
const DEADLINE: Duration = Duration::from_secs(5);

type ServerSocket = WebSocketStream<TcpStream>;

struct Client {
    pipeline: Arc<SourcePipeline>,
    audio: Arc<AudioIngress>,
    origin: f64,
    events: mpsc::UnboundedReceiver<TranscriptEvent>,
    worker: JoinHandle<()>,
}

impl Client {
    fn start(address: SocketAddr) -> Self {
        let audio = Arc::new(AudioIngress::default());
        let origin = monotonic_uptime_seconds() - 0.5;
        let pipeline = Arc::new(SourcePipeline::new_streaming(
            AudioSource::SystemAudio,
            SOURCE_EPOCH,
            audio.clone(),
            Arc::new(recognizer_at(address)),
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
            audio,
            origin,
            events,
            worker,
        }
    }

    fn offer(&self, sample: f32, offset: f64) {
        self.audio
            .offer(&[sample; FRAME_SAMPLES], RATE, self.origin + offset);
    }
}

fn recognizer_at(address: SocketAddr) -> ElevenLabsRecognizer {
    ElevenLabsRecognizer::new(
        ElevenLabsRegion::Global,
        MODEL.into(),
        Some("ru".into()),
        KEY,
    )
    .unwrap()
    .with_endpoint(Url::parse(&format!("ws://{address}{PATH}")).unwrap())
}

async fn within<T>(future: impl Future<Output = T>) -> T {
    timeout(DEADLINE, future)
        .await
        .expect("Scribe loopback fixture stalled")
}

async fn accept_scribe(listener: &TcpListener) -> ServerSocket {
    let (tcp, _) = within(listener.accept()).await.unwrap();
    // Tungstenite fixes the handshake callback's error type.
    #[allow(clippy::result_large_err)]
    let handshake = accept_hdr_async(tcp, |request: &Request, response: Response| {
        assert_eq!(request.uri().path(), PATH);
        assert_eq!(request.headers()["xi-api-key"], KEY);
        let query = request.uri().query().unwrap();
        assert!(!query.contains(KEY));
        let fields: HashMap<_, _> = url::form_urlencoded::parse(query.as_bytes()).collect();
        for (key, value) in [
            ("model_id", MODEL),
            ("language_code", "ru"),
            ("audio_format", "pcm_16000"),
            ("commit_strategy", "vad"),
            ("include_timestamps", "true"),
        ] {
            assert_eq!(fields.get(key).map(|value| value.as_ref()), Some(value));
        }
        assert!(!fields.contains_key("token"));
        Ok(response)
    });
    within(handshake).await.unwrap()
}

async fn next_data(socket: &mut ServerSocket) -> Option<Message> {
    while let Some(result) = socket.next().await {
        match result {
            Ok(Message::Ping(_) | Message::Pong(_)) => continue,
            Ok(message) => return Some(message),
            Err(_) => return None,
        }
    }
    None
}

async fn send_event(socket: &mut ServerSocket, event: Value) {
    within(socket.send(Message::Text(event.to_string().into())))
        .await
        .unwrap();
}

async fn start_session(socket: &mut ServerSocket, model: &str) {
    send_event(
        socket,
        json!({
            "message_type": "session_started",
            "session_id": "sess_synthetic",
            "config": {
                "model_id": model,
                "audio_format": "pcm_16000",
                "sample_rate": 16000,
                "language_code": "ru",
            },
        }),
    )
    .await;
}

async fn expect_pcm(socket: &mut ServerSocket, sample: i16) {
    let Some(Message::Text(text)) = within(next_data(socket)).await else {
        panic!("expected a Scribe audio JSON message");
    };
    let frame: Value = serde_json::from_str(text.as_ref()).unwrap();
    assert_eq!(frame["message_type"], "input_audio_chunk");
    assert!(!frame["commit"].as_bool().unwrap_or(false));
    let bytes = STANDARD
        .decode(frame["audio_base_64"].as_str().unwrap())
        .unwrap();
    assert_eq!(bytes, sample.to_le_bytes().repeat(FRAME_SAMPLES));
}

async fn partial(socket: &mut ServerSocket, text: &str) {
    send_event(
        socket,
        json!({"message_type": "partial_transcript", "text": text}),
    )
    .await;
}

async fn commit(socket: &mut ServerSocket, start: f64, end: f64) {
    let text = "Проверка связи.";
    let middle = (start + end) / 2.0;
    send_event(
        socket,
        json!({"message_type": "committed_transcript", "text": text}),
    )
    .await;
    send_event(
        socket,
        json!({
            "message_type": "committed_transcript_with_timestamps",
            "text": text,
            "language_code": "rus",
            "words": [
                { "text": "Проверка", "start": start, "end": middle, "type": "word" },
                { "text": "связи.", "start": middle, "end": end, "type": "word" }
            ],
        }),
    )
    .await;
}

async fn expect_disconnected(socket: &mut ServerSocket) {
    assert!(matches!(
        within(next_data(socket)).await,
        None | Some(Message::Close(_))
    ));
}

#[tokio::test]
async fn session_echo_gates_pcm_and_native_word_timing_finalizes_one_revision_per_turn() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let mut client = Client::start(listener.local_addr().unwrap());
    client.offer(-0.5, OFFSET);

    let mut socket = accept_scribe(&listener).await;
    assert!(timeout(Duration::from_millis(100), next_data(&mut socket))
        .await
        .is_err());
    start_session(&mut socket, MODEL).await;
    expect_pcm(&mut socket, -16_384).await;

    partial(&mut socket, "Проверка").await;
    let Some(TranscriptEvent::Upsert(partial1)) = within(client.events.recv()).await else {
        panic!("expected a partial before commit");
    };
    assert_eq!(partial1.text, "Проверка");
    assert_eq!(partial1.finality, TranscriptFinality::Partial);
    assert_eq!(partial1.source, AudioSource::SystemAudio);
    assert_eq!(partial1.stream_epoch, SOURCE_EPOCH);

    partial(&mut socket, "Проверка связи").await;
    let Some(TranscriptEvent::Upsert(partial2)) = within(client.events.recv()).await else {
        panic!("expected an updated partial");
    };
    assert_eq!(partial2.id, partial1.id);
    assert_eq!(partial2.sequence, partial1.sequence);
    assert!(partial2.revision > partial1.revision);
    assert_eq!(partial2.text, "Проверка связи");

    commit(&mut socket, 0.02, 0.08).await;
    let Some(TranscriptEvent::Finalize(final1)) = within(client.events.recv()).await else {
        panic!("expected a final with provider timestamps");
    };
    assert_eq!(final1.id, partial1.id);
    assert_eq!(final1.sequence, partial1.sequence);
    assert_eq!(final1.finality, TranscriptFinality::Final);
    assert!(final1.revision > partial2.revision);
    assert_eq!(final1.text, "Проверка связи.");
    assert!((final1.start_time - (OFFSET + 0.02)).abs() < 1e-6);
    assert!((final1.end_time - (OFFSET + 0.08)).abs() < 1e-6);

    client.offer(0.25, OFFSET + FRAME_DURATION);
    expect_pcm(&mut socket, 8_192).await;
    commit(&mut socket, 0.12, 0.18).await;
    let Some(TranscriptEvent::Finalize(final2)) = within(client.events.recv()).await else {
        panic!("expected a second final for the next utterance");
    };
    assert_eq!(final2.text, final1.text);
    assert_ne!(final2.id, final1.id);
    assert!(final2.sequence > final1.sequence);
    assert!((final2.start_time - (OFFSET + 0.12)).abs() < 1e-6);
    assert!((final2.end_time - (OFFSET + 0.18)).abs() < 1e-6);

    client.pipeline.stop();
    within(client.worker).await.unwrap();
    expect_disconnected(&mut socket).await;
    assert!(client.pipeline.snapshot().cloud_failure.is_none());
    assert!(!client.audio.is_accepting());
    assert!(client.events.try_recv().is_err());
}

#[tokio::test]
async fn rejects_mismatched_model_before_sending_queued_pcm() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let client = Client::start(listener.local_addr().unwrap());
    client.offer(-0.5, OFFSET);

    let mut socket = accept_scribe(&listener).await;
    start_session(&mut socket, "scribe_v3_live").await;
    expect_disconnected(&mut socket).await;
    within(client.worker).await.unwrap();
    assert_eq!(
        client.pipeline.snapshot().cloud_failure,
        Some(CloudSpeechError::Protocol)
    );
}

#[tokio::test]
async fn capture_gap_retires_the_previous_socket_and_sends_only_fresh_audio() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let mut client = Client::start(listener.local_addr().unwrap());
    client.offer(0.25, OFFSET);
    let mut first = accept_scribe(&listener).await;
    start_session(&mut first, MODEL).await;
    expect_pcm(&mut first, 8_192).await;
    partial(&mut first, "Прерванный фрагмент").await;
    let Some(TranscriptEvent::Upsert(retired)) = within(client.events.recv()).await else {
        panic!("expected a partial before the gap");
    };

    let after_gap = OFFSET + 0.22;
    client.offer(-0.5, after_gap);
    expect_disconnected(&mut first).await;
    let mut second = accept_scribe(&listener).await;
    start_session(&mut second, MODEL).await;
    expect_pcm(&mut second, -16_384).await;
    partial(&mut second, "Новый фрагмент").await;

    let fresh = within(async {
        let mut saw_gap = false;
        let mut saw_retraction = false;
        while let Some(event) = client.events.recv().await {
            match event {
                TranscriptEvent::Gap(gap) => {
                    assert_eq!(gap.cause, DiscontinuityCause::DeviceChanged);
                    saw_gap = true;
                }
                TranscriptEvent::Retract { id, .. } => {
                    assert_eq!(id, retired.id);
                    saw_retraction = true;
                }
                TranscriptEvent::Upsert(segment) => {
                    assert!(saw_gap && saw_retraction);
                    return segment;
                }
                _ => panic!("unexpected event after retiring the previous socket"),
            }
        }
        panic!("expected a partial from the fresh socket");
    })
    .await;
    assert_ne!(fresh.id, retired.id);
    assert!(fresh.sequence > retired.sequence);
    assert_eq!(fresh.source, retired.source);
    assert_eq!(fresh.stream_epoch, retired.stream_epoch);
    assert_eq!(fresh.text, "Новый фрагмент");
    assert!((fresh.start_time - after_gap).abs() < 1e-6);

    client.pipeline.stop();
    within(client.worker).await.unwrap();
    expect_disconnected(&mut second).await;
    assert!(client.pipeline.snapshot().cloud_failure.is_none());
}

#[tokio::test]
async fn delayed_final_on_expiry_leaves_the_unfinished_tail_visible_as_a_gap() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let mut client = Client::start(listener.local_addr().unwrap());
    client.offer(0.25, OFFSET);
    let mut socket = accept_scribe(&listener).await;
    start_session(&mut socket, MODEL).await;
    expect_pcm(&mut socket, 8_192).await;
    for frame in 1..10 {
        client.offer(0.25, OFFSET + f64::from(frame) * FRAME_DURATION);
        expect_pcm(&mut socket, 8_192).await;
    }

    // A full second is on the wire before the first 200 ms is committed.
    commit(&mut socket, 0.0, 0.2).await;
    let Some(TranscriptEvent::Finalize(done)) = within(client.events.recv()).await else {
        panic!("expected the delayed final");
    };
    assert!((done.end_time - OFFSET - 0.2).abs() < 1e-6);
    partial(&mut socket, "Незавершённый фрагмент").await;
    let Some(TranscriptEvent::Upsert(pending)) = within(client.events.recv()).await else {
        panic!("expected the pending turn");
    };
    assert_eq!(pending.start_time, done.end_time);
    send_event(
        &mut socket,
        json!({"message_type": "session_time_limit_exceeded"}),
    )
    .await;
    expect_disconnected(&mut socket).await;
    assert!(matches!(
        within(client.events.recv()).await,
        Some(TranscriptEvent::Retract { id, .. }) if id == pending.id
    ));
    let Some(TranscriptEvent::Gap(gap)) = within(client.events.recv()).await else {
        panic!("expected the unfinished tail after the delayed final");
    };
    assert_eq!(gap.cause, DiscontinuityCause::DecodingFailure);
    assert_eq!(gap.start_time, done.end_time);
    assert!((gap.end_time - OFFSET - 1.0).abs() < 1e-6);
    client.pipeline.stop();
    within(client.worker).await.unwrap();
}

#[tokio::test]
async fn session_time_limit_preserves_completed_text_and_reopens_for_new_pcm_only() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let mut client = Client::start(listener.local_addr().unwrap());
    client.offer(0.25, OFFSET);
    let mut first = accept_scribe(&listener).await;
    start_session(&mut first, MODEL).await;
    expect_pcm(&mut first, 8_192).await;
    // The server commits the first turn but never supplies word timestamps.
    send_event(
        &mut first,
        json!({"message_type": "committed_transcript", "text": "Первый фрагмент."}),
    )
    .await;
    send_event(
        &mut first,
        json!({"message_type": "session_time_limit_exceeded"}),
    )
    .await;
    expect_disconnected(&mut first).await;
    let Some(TranscriptEvent::Finalize(done)) = within(client.events.recv()).await else {
        panic!("expected the committed transcript before reopening");
    };
    assert_eq!(done.text, "Первый фрагмент.");
    assert!(client.audio.is_accepting());
    assert!(listener.accept().now_or_never().is_none());

    let next = OFFSET + FRAME_DURATION;
    client.offer(-0.5, next);
    let mut second = accept_scribe(&listener).await;
    start_session(&mut second, MODEL).await;
    expect_pcm(&mut second, -16_384).await;
    partial(&mut second, "Новый фрагмент").await;
    let Some(TranscriptEvent::Upsert(fresh)) = within(client.events.recv()).await else {
        panic!("expected text from the next connection");
    };
    assert!(fresh.sequence > done.sequence);
    assert!((fresh.start_time - next).abs() < 1e-6);
    send_event(
        &mut second,
        json!({"message_type": "session_time_limit_exceeded"}),
    )
    .await;
    expect_disconnected(&mut second).await;
    within(client.worker).await.unwrap();
    assert_eq!(
        client.pipeline.snapshot().cloud_failure,
        Some(CloudSpeechError::Disconnected)
    );
    assert!(!client.audio.is_accepting());
    assert!(listener.accept().now_or_never().is_none());
}

#[tokio::test]
async fn rate_limit_retracts_pending_text_and_stops_pcm_without_reconnecting() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let mut client = Client::start(listener.local_addr().unwrap());
    client.offer(0.25, OFFSET);
    let mut socket = accept_scribe(&listener).await;
    start_session(&mut socket, MODEL).await;
    expect_pcm(&mut socket, 8_192).await;
    partial(&mut socket, "Незавершённый фрагмент").await;
    let Some(TranscriptEvent::Upsert(pending)) = within(client.events.recv()).await else {
        panic!("expected a provisional transcript before the rate limit");
    };

    send_event(
        &mut socket,
        json!({"message_type": "rate_limited", "error": "Fixture-private provider details"}),
    )
    .await;
    expect_disconnected(&mut socket).await;
    within(client.worker).await.unwrap();

    assert!(matches!(
        client.events.try_recv().unwrap(),
        TranscriptEvent::Retract { id, revision, .. } if id == pending.id && revision > pending.revision
    ));
    assert!(matches!(
        client.events.try_recv().unwrap(),
        TranscriptEvent::Gap(gap) if gap.cause == DiscontinuityCause::DecodingFailure
    ));
    assert!(client.events.try_recv().is_err());
    let status = client.pipeline.snapshot();
    assert_eq!(status.cloud_failure, Some(CloudSpeechError::RateLimited));
    assert_eq!(
        status.failure,
        Some(CloudSpeechError::RateLimited.to_string())
    );
    assert!(!client.audio.is_accepting());
    assert!(listener.accept().now_or_never().is_none());
}

#[tokio::test]
async fn probe_confirms_an_authenticated_session_and_closes_without_audio() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let recognizer = recognizer_at(listener.local_addr().unwrap());
    let server = async {
        let mut socket = accept_scribe(&listener).await;
        start_session(&mut socket, MODEL).await;
        expect_disconnected(&mut socket).await;
    };
    let (result, ()) = within(async { tokio::join!(recognizer.verify_connection(), server) }).await;
    assert_eq!(result, Ok(()));
}

#[tokio::test]
async fn probe_reports_sanitized_authentication_failure() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let recognizer = recognizer_at(listener.local_addr().unwrap());
    let server = async {
        let mut socket = accept_scribe(&listener).await;
        send_event(
            &mut socket,
            json!({
                "message_type": "auth_error",
                "error": "Private billing information for the synthetic account",
            }),
        )
        .await;
        expect_disconnected(&mut socket).await;
    };
    let (result, ()) = within(async { tokio::join!(recognizer.verify_connection(), server) }).await;
    assert_eq!(result, Err(CloudSpeechError::Authentication));
}
