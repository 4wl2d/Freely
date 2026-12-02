use super::{VoxtralRecognizer, DEFAULT_MODEL_ID, ENDPOINT, SAMPLE_RATE, STREAMING_DELAY_MS};
use base64::{engine::general_purpose::STANDARD, Engine};
use freely_audio::{monotonic_uptime_seconds, AudioIngress, SourcePipeline};
use freely_core::{
    AudioSource, DiscontinuityCause, SourceEpoch, TranscriptEvent, TranscriptFinality,
    TranscriptSegment,
};
use freely_stt::CloudSpeechError;
use futures_util::{FutureExt, SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{
    future::Future,
    net::{Ipv4Addr, SocketAddr},
    sync::{atomic::Ordering, Arc},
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
        http::header::AUTHORIZATION,
        Message,
    },
    WebSocketStream,
};
use url::Url;

const KEY: &str = "synthetic-voxtral-test-key";
const LANGUAGE: &str = "ru";
const FRAME_SAMPLES: usize = SAMPLE_RATE / 10;
const FRAME_SECONDS: f64 = 0.1;
const SOURCE: AudioSource = AudioSource::SystemAudio;
const EPOCH: SourceEpoch = SourceEpoch::new(23);
const CAPTURE_START: f64 = 0.15;
const CLOCK_TOLERANCE: f64 = 1e-6;
const DEADLINE: Duration = Duration::from_secs(6);
type ServerSocket = WebSocketStream<TcpStream>;

struct Capture {
    pipeline: Arc<SourcePipeline>,
    audio: Arc<AudioIngress>,
    origin: f64,
    events: mpsc::UnboundedReceiver<TranscriptEvent>,
    worker: JoinHandle<()>,
}

impl Capture {
    fn start(address: SocketAddr) -> Self {
        let audio = Arc::new(AudioIngress::default());
        let origin = monotonic_uptime_seconds() - 0.5;
        let pipeline = Arc::new(SourcePipeline::new_streaming(
            SOURCE,
            EPOCH,
            audio.clone(),
            Arc::new(recognizer_at(address)),
            origin,
            None,
        ));
        let (send, events) = mpsc::unbounded_channel();
        let running = pipeline.clone();
        let worker = tokio::spawn(async move {
            running
                .run(|event| {
                    let _ = send.send(event);
                })
                .await;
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
        self.audio.offer(
            &[sample; FRAME_SAMPLES],
            SAMPLE_RATE as f64,
            self.origin + offset,
        );
    }

    async fn next_partial(&mut self) -> TranscriptSegment {
        let Some(TranscriptEvent::Upsert(segment)) = within(self.events.recv()).await else {
            panic!("expected a live provisional transcript");
        };
        assert_eq!(segment.source, SOURCE);
        assert_eq!(segment.stream_epoch, EPOCH);
        assert_eq!(segment.finality, TranscriptFinality::Partial);
        segment
    }

    async fn stop(self) {
        self.pipeline.cancel_token().store(true, Ordering::Release);
        self.offer(0.75, CAPTURE_START + 1.0);
        within(self.worker).await.unwrap();
        assert!(self.pipeline.snapshot().cloud_failure.is_none());
        assert!(!self.audio.is_accepting());
    }
}

fn recognizer_at(address: SocketAddr) -> VoxtralRecognizer {
    let mut recognizer =
        VoxtralRecognizer::new(DEFAULT_MODEL_ID.into(), Some(LANGUAGE.into()), KEY).unwrap();
    recognizer.endpoint_override =
        Some(Url::parse(&format!("ws://{address}/v1/audio/transcriptions/realtime")).unwrap());
    recognizer
}

async fn within<T>(future: impl Future<Output = T>) -> T {
    timeout(DEADLINE, future)
        .await
        .expect("Voxtral loopback fixture stalled")
}

async fn read_event(socket: &mut ServerSocket) -> Value {
    let Some(Ok(Message::Text(text))) = within(socket.next()).await else {
        panic!("expected a Voxtral JSON event");
    };
    serde_json::from_str(&text).unwrap()
}

async fn send_event(socket: &mut ServerSocket, event: Value) {
    within(socket.send(Message::Text(event.to_string().into())))
        .await
        .unwrap();
}

async fn expect_disconnected(socket: &mut ServerSocket) {
    assert!(matches!(
        within(socket.next()).await,
        None | Some(Err(_)) | Some(Ok(Message::Close(_)))
    ));
}

async fn accept_update(listener: &TcpListener, request_id: &str) -> (ServerSocket, Value) {
    let (tcp, _) = within(listener.accept()).await.unwrap();
    // The handshake callback must return Tungstenite's fixed error type.
    #[allow(clippy::result_large_err)]
    let accept = accept_hdr_async(tcp, |request: &Request, response: Response| {
        assert_eq!(request.uri().path(), "/v1/audio/transcriptions/realtime");
        assert_eq!(
            request.uri().query(),
            Some("model=voxtral-mini-transcribe-realtime-3-0")
        );
        assert_eq!(request.headers()[AUTHORIZATION], format!("Bearer {KEY}"));
        Ok(response)
    });
    let mut socket = within(accept).await.unwrap();
    send_event(
        &mut socket,
        json!({
            "type": "session.created",
            "session": {
                "request_id": request_id,
                "model": DEFAULT_MODEL_ID,
                "audio_format": {"encoding": "pcm_s16le", "sample_rate": SAMPLE_RATE}
            }
        }),
    )
    .await;
    let update = read_event(&mut socket).await;
    assert_eq!(
        update,
        json!({
            "type": "session.update",
            "session": {
                "audio_format": {"encoding": "pcm_s16le", "sample_rate": SAMPLE_RATE},
                "target_streaming_delay_ms": STREAMING_DELAY_MS,
                "turn_detection": {},
                "language": LANGUAGE
            }
        })
    );
    let mut effective = update["session"].clone();
    effective["model"] = json!(DEFAULT_MODEL_ID);
    effective["request_id"] = json!(request_id);
    effective["turn_detection"] = json!({
        "start_threshold": 0.5,
        "eager_end_threshold": 0.5,
        "end_threshold": 0.33,
        "min_silence_ms": 500,
        "end_timeout_ms": 3000
    });
    (socket, effective)
}

async fn acknowledge(socket: &mut ServerSocket, session: Value) {
    send_event(
        socket,
        json!({"type": "session.updated", "session": session}),
    )
    .await;
}

async fn expect_pcm(socket: &mut ServerSocket, sample: i16) {
    let append = read_event(socket).await;
    assert_eq!(append["type"], "input_audio.append");
    let pcm = STANDARD.decode(append["audio"].as_str().unwrap()).unwrap();
    assert_eq!(pcm, sample.to_le_bytes().repeat(FRAME_SAMPLES));
}

#[tokio::test]
async fn connection_probe_checks_the_pinned_route_and_closes_without_audio() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let recognizer = recognizer_at(listener.local_addr().unwrap());
    let mut production = recognizer_at(listener.local_addr().unwrap());
    production.endpoint_override = None;
    let request = production.request().unwrap();
    assert_eq!(
        request.uri().to_string(),
        format!("{ENDPOINT}?model={DEFAULT_MODEL_ID}")
    );
    assert!(request.headers()[AUTHORIZATION].is_sensitive());

    let server = async {
        let (mut socket, session) = accept_update(&listener, "probe").await;
        acknowledge(&mut socket, session).await;
        assert!(matches!(
            within(socket.next()).await,
            Some(Ok(Message::Close(_)))
        ));
    };
    let (result, ()) = within(async { tokio::join!(recognizer.verify_connection(), server) }).await;
    assert_eq!(result, Ok(()));
}

#[tokio::test]
async fn changed_effective_model_or_pcm_format_refuses_buffered_audio() {
    for wrong_model in [true, false] {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let capture = Capture::start(listener.local_addr().unwrap());
        let server = async {
            let (mut socket, mut session) = accept_update(&listener, "changed-settings").await;
            if wrong_model {
                session["model"] = json!("different-model");
            } else {
                session["audio_format"]["sample_rate"] = json!(24_000);
            }
            acknowledge(&mut socket, session).await;
            expect_disconnected(&mut socket).await;
        };
        capture.offer(0.25, CAPTURE_START);
        let (worker, ()) = within(async { tokio::join!(capture.worker, server) }).await;
        worker.unwrap();
        assert_eq!(
            capture.pipeline.snapshot().cloud_failure,
            Some(CloudSpeechError::Protocol)
        );
        assert!(!capture.audio.is_accepting());
    }
}

#[tokio::test]
async fn live_turn_keeps_its_identity_and_late_words_after_the_end_marker() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let mut capture = Capture::start(listener.local_addr().unwrap());
    let server = async {
        let (mut socket, session) = accept_update(&listener, "active-source").await;
        acknowledge(&mut socket, session).await;
        expect_pcm(&mut socket, -16_384).await;
        send_event(&mut socket, json!({"type": "turn.start", "time_s": 0.02})).await;
        send_event(
            &mut socket,
            json!({"type": "transcription.text.delta", "text": "Проверка"}),
        )
        .await;
        assert_eq!(
            read_event(&mut socket).await,
            json!({"type": "input_audio.flush"})
        );
        send_event(
            &mut socket,
            json!({"type": "turn.end", "time_s": 0.08, "end_reason": "threshold"}),
        )
        .await;
        send_event(
            &mut socket,
            json!({"type": "transcription.text.delta", "text": " связи."}),
        )
        .await;

        // Explicit Flush preserves this connection for the next real frame.
        expect_pcm(&mut socket, 8_192).await;
        send_event(&mut socket, json!({"type": "turn.start", "time_s": 0.11})).await;
        send_event(
            &mut socket,
            json!({"type": "transcription.text.delta", "text": "Следующий вопрос"}),
        )
        .await;
        expect_disconnected(&mut socket).await;
    };
    let client = async {
        capture.offer(-0.5, CAPTURE_START);
        let first = capture.next_partial().await;
        assert_eq!(first.text, "Проверка");
        assert!((first.start_time - (CAPTURE_START + 0.02)).abs() < CLOCK_TOLERANCE);
        assert!(capture.pipeline.finalize_utterance());

        let final_segment = loop {
            match within(capture.events.recv()).await {
                Some(TranscriptEvent::Upsert(tail)) => assert_eq!(tail.id, first.id),
                Some(TranscriptEvent::Finalize(segment)) => break segment,
                _ => panic!("expected the current turn's final transcript"),
            }
        };
        assert_eq!(final_segment.text, "Проверка связи.");
        assert_eq!(final_segment.id, first.id);
        assert_eq!(final_segment.sequence, first.sequence);
        assert!(final_segment.revision > first.revision);
        assert_eq!(final_segment.finality, TranscriptFinality::Final);
        assert_eq!(final_segment.source, SOURCE);
        assert_eq!(final_segment.stream_epoch, EPOCH);
        assert!((final_segment.start_time - (CAPTURE_START + 0.02)).abs() < CLOCK_TOLERANCE);
        assert!((final_segment.end_time - (CAPTURE_START + 0.08)).abs() < CLOCK_TOLERANCE);

        capture.offer(0.25, CAPTURE_START + FRAME_SECONDS);
        let second = capture.next_partial().await;
        assert_eq!(second.text, "Следующий вопрос");
        assert_ne!(second.id, first.id);
        assert!(second.sequence > first.sequence);
        capture.stop().await;
    };
    within(async { tokio::join!(server, client) }).await;
}

#[tokio::test]
async fn rate_limit_retracts_pending_text_and_stops_pcm_without_reconnecting() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let mut capture = Capture::start(listener.local_addr().unwrap());
    capture.offer(0.25, CAPTURE_START);
    let (mut socket, session) = accept_update(&listener, "rated-source").await;
    acknowledge(&mut socket, session).await;
    expect_pcm(&mut socket, 8_192).await;
    send_event(
        &mut socket,
        json!({"type": "transcription.text.delta", "text": "Незавершённый фрагмент"}),
    )
    .await;
    let pending = capture.next_partial().await;

    send_event(
        &mut socket,
        json!({"type": "error", "error": {"code": 429, "message": "Fixture-private provider details"}}),
    )
    .await;
    expect_disconnected(&mut socket).await;
    within(capture.worker).await.unwrap();

    assert!(matches!(
        capture.events.try_recv().unwrap(),
        TranscriptEvent::Retract { id, revision, .. } if id == pending.id && revision > pending.revision
    ));
    assert!(matches!(
        capture.events.try_recv().unwrap(),
        TranscriptEvent::Gap(gap) if gap.cause == DiscontinuityCause::DecodingFailure
    ));
    assert!(capture.events.try_recv().is_err());
    let status = capture.pipeline.snapshot();
    assert_eq!(status.cloud_failure, Some(CloudSpeechError::RateLimited));
    assert_eq!(
        status.failure,
        Some(CloudSpeechError::RateLimited.to_string())
    );
    assert!(!capture.audio.is_accepting());
    assert!(listener.accept().now_or_never().is_none());
}

#[tokio::test]
async fn capture_gap_retracts_the_old_partial_and_never_replays_audio() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let mut capture = Capture::start(listener.local_addr().unwrap());
    let server = async {
        let (mut first, session) = accept_update(&listener, "before-gap").await;
        acknowledge(&mut first, session).await;
        expect_pcm(&mut first, 8_192).await;
        send_event(
            &mut first,
            json!({"type": "transcription.text.delta", "text": "Ранний фрагмент"}),
        )
        .await;
        expect_disconnected(&mut first).await;

        let (mut second, session) = accept_update(&listener, "after-gap").await;
        acknowledge(&mut second, session).await;
        expect_pcm(&mut second, -16_384).await;
        send_event(
            &mut second,
            json!({"type": "transcription.text.delta", "text": "После разрыва"}),
        )
        .await;
        expect_disconnected(&mut second).await;
    };
    let client = async {
        capture.offer(0.25, CAPTURE_START);
        let old = capture.next_partial().await;
        let post_gap = CAPTURE_START + 0.45;
        capture.offer(-0.5, post_gap);
        let mut saw_gap = false;
        let mut retracted_old = false;
        let fresh = loop {
            match within(capture.events.recv()).await {
                Some(TranscriptEvent::Gap(gap)) => {
                    assert_eq!(gap.cause, DiscontinuityCause::DeviceChanged);
                    saw_gap = true;
                }
                Some(TranscriptEvent::Retract {
                    id,
                    source,
                    stream_epoch,
                    revision,
                    ..
                }) => {
                    assert_eq!(id, old.id);
                    assert_eq!(source, SOURCE);
                    assert_eq!(stream_epoch, EPOCH);
                    assert!(revision > old.revision);
                    retracted_old = true;
                }
                Some(TranscriptEvent::Upsert(segment)) => break segment,
                _ => panic!("the old socket must not publish a final transcript"),
            }
        };
        assert!(saw_gap && retracted_old);
        assert_eq!(fresh.text, "После разрыва");
        assert_ne!(fresh.id, old.id);
        assert!(fresh.sequence > old.sequence);
        assert_eq!(fresh.source, SOURCE);
        assert_eq!(fresh.stream_epoch, EPOCH);
        assert!((fresh.start_time - post_gap).abs() < CLOCK_TOLERANCE);
        assert!((fresh.end_time - (post_gap + FRAME_SECONDS)).abs() < CLOCK_TOLERANCE);
        capture.stop().await;
    };
    within(async { tokio::join!(server, client) }).await;
}
