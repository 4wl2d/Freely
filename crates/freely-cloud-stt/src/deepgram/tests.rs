use super::{DeepgramRecognizer, DeepgramRegion};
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
    sync::{atomic::Ordering, Arc},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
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
        Message,
    },
    WebSocketStream,
};
use url::Url;

const KEY: &str = "synthetic-deepgram-token";
const MODEL: &str = "nova-3-general";
const LANGUAGE: &str = "ru";
const CAPTURE_OFFSET: f64 = 0.15;
const FRAME_DURATION: f64 = 0.02;
const FRAME_SIZE: usize = 320;
const CLOCK_TOLERANCE: f64 = 1e-6;
const TEST_DEADLINE: Duration = Duration::from_secs(5);
const STOP_DEADLINE: Duration = Duration::from_secs(2);
const SOURCE_EPOCH: SourceEpoch = SourceEpoch::new(7);

struct Fixture {
    pipeline: Arc<SourcePipeline>,
    audio: Arc<AudioIngress>,
    origin: f64,
    events: mpsc::UnboundedReceiver<TranscriptEvent>,
    worker: JoinHandle<()>,
}

fn fixture_recognizer(server: SocketAddr) -> DeepgramRecognizer {
    let mut recognizer = DeepgramRecognizer::new(
        DeepgramRegion::EuropeanUnion,
        MODEL.to_owned(),
        LANGUAGE.to_owned(),
        KEY,
    )
    .unwrap();
    recognizer.endpoint_override = Some(Url::parse(&format!("ws://{server}/v1/listen")).unwrap());
    recognizer
}

fn start_client(server: SocketAddr) -> Fixture {
    let recognizer = fixture_recognizer(server);
    let audio = Arc::new(AudioIngress::default());
    let origin = monotonic_uptime_seconds() - 0.5;
    let pipeline = Arc::new(SourcePipeline::new_streaming(
        AudioSource::SystemAudio,
        SOURCE_EPOCH,
        audio.clone(),
        Arc::new(recognizer),
        origin,
        None,
    ));
    let (send, events) = mpsc::unbounded_channel();
    let running = pipeline.clone();
    let worker = tokio::spawn(async move {
        running.run(|event| send.send(event).unwrap()).await;
    });
    Fixture {
        pipeline,
        audio,
        origin,
        events,
        worker,
    }
}

async fn within<T>(future: impl Future<Output = T>) -> T {
    timeout(TEST_DEADLINE, future)
        .await
        .expect("local WebSocket fixture stalled")
}

async fn accept_listen(listener: TcpListener) -> WebSocketStream<TcpStream> {
    let (tcp, _) = within(listener.accept()).await.unwrap();
    // The handshake callback's error type is fixed by Tungstenite.
    #[allow(clippy::result_large_err)]
    let socket = accept_hdr_async(tcp, |request: &Request, response: Response| {
        assert_eq!(request.uri().path(), "/v1/listen");
        assert_eq!(
            request.headers()[header::AUTHORIZATION],
            format!("Token {KEY}")
        );
        let query = request.uri().query().unwrap();
        assert!(!query.contains(KEY));
        let fields: BTreeMap<_, _> = url::form_urlencoded::parse(query.as_bytes()).collect();
        for (key, value) in [
            ("model", MODEL),
            ("language", LANGUAGE),
            ("encoding", "linear16"),
            ("sample_rate", "16000"),
            ("channels", "1"),
            ("interim_results", "true"),
        ] {
            assert_eq!(
                fields.get(key).map(|value| value.as_ref()),
                Some(value),
                "{key}"
            );
        }
        Ok(response)
    });
    within(socket).await.unwrap()
}

fn results(transcript: &str, finality: bool) -> Message {
    Message::Text(
        json!({
            "type": "Results",
            "channel_index": [0, 1],
            "start": 0,
            "duration": FRAME_DURATION * 2.0,
            "is_final": finality,
            "speech_final": finality,
            "from_finalize": finality,
            "channel": { "alternatives": [{
                "transcript": transcript,
                "confidence": 0.95,
                "words": [{
                    "word": "проверка", "start": 0, "end": FRAME_DURATION * 2.0, "confidence": 0.95
                }]
            }] }
        })
        .to_string()
        .into(),
    )
}

#[tokio::test]
async fn listen_stream_sends_incremental_pcm_maps_results_and_stops_on_revocation() {
    assert_eq!(
        DeepgramRegion::EuropeanUnion.endpoint(),
        "wss://api.eu.deepgram.com/v1/listen"
    );
    assert_eq!(
        DeepgramRegion::Global.endpoint(),
        "wss://api.deepgram.com/v1/listen"
    );
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let mut ws = accept_listen(listener).await;

        for sample in [-16384_i16, 8192_i16] {
            let Message::Binary(bytes) = within(ws.next()).await.unwrap().unwrap() else {
                panic!("expected a PCM binary message");
            };
            let expected = sample.to_le_bytes().repeat(FRAME_SIZE);
            assert_eq!(bytes.as_ref(), expected.as_slice());
        }
        within(ws.send(results("проверка", false))).await.unwrap();
        let Message::Text(command) = within(ws.next()).await.unwrap().unwrap() else {
            panic!("expected a Finalize text message");
        };
        assert_eq!(
            serde_json::from_str::<Value>(command.as_ref()).unwrap(),
            json!({"type":"Finalize"})
        );
        within(ws.send(results("Проверка.", true))).await.unwrap();
        assert!(matches!(
            timeout(STOP_DEADLINE, ws.next()).await.unwrap(),
            None | Some(Err(_)) | Some(Ok(Message::Close(_)))
        ));
    });

    let Fixture {
        pipeline,
        audio,
        origin,
        mut events,
        worker,
    } = start_client(address);
    audio.offer(&[-0.5; FRAME_SIZE], 16_000.0, origin + CAPTURE_OFFSET);
    audio.offer(
        &[0.25; FRAME_SIZE],
        16_000.0,
        origin + CAPTURE_OFFSET + FRAME_DURATION,
    );
    let TranscriptEvent::Upsert(interim) = within(events.recv()).await.unwrap() else {
        panic!("expected a partial result");
    };
    assert_eq!(interim.text, "проверка");
    assert_eq!(interim.finality, TranscriptFinality::Partial);
    assert_eq!(interim.source, AudioSource::SystemAudio);
    assert_eq!(interim.stream_epoch, SOURCE_EPOCH);
    assert!((interim.start_time - CAPTURE_OFFSET).abs() < CLOCK_TOLERANCE);
    assert!((interim.end_time - CAPTURE_OFFSET - FRAME_DURATION * 2.0).abs() < CLOCK_TOLERANCE);
    assert!(pipeline.finalize_utterance());
    let TranscriptEvent::Finalize(final_result) = within(events.recv()).await.unwrap() else {
        panic!("expected a final result");
    };
    assert_eq!(final_result.text, "Проверка.");
    assert_eq!(final_result.finality, TranscriptFinality::Final);
    assert_eq!(final_result.id, interim.id);
    assert_eq!(final_result.sequence, interim.sequence);
    assert!(final_result.revision > interim.revision);

    pipeline.cancel_token().store(true, Ordering::Release);
    audio.offer(
        &[0.75; FRAME_SIZE],
        16_000.0,
        origin + CAPTURE_OFFSET + FRAME_DURATION * 2.0,
    );
    timeout(STOP_DEADLINE, worker).await.unwrap().unwrap();
    within(server).await.unwrap();
    assert!(pipeline.snapshot().cloud_failure.is_none());
    assert!(!audio.is_accepting());
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn capture_gap_drains_the_old_timeline_and_reopens_with_fresh_audio() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let (first_audio, received) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (tcp, _) = within(listener.accept()).await.unwrap();
        let mut first = within(tokio_tungstenite::accept_async(tcp)).await.unwrap();
        let Some(Ok(Message::Binary(bytes))) = within(first.next()).await else {
            panic!("expected the first source sample");
        };
        assert_eq!(bytes.as_ref(), &8192_i16.to_le_bytes().repeat(FRAME_SIZE));
        first_audio.send(()).unwrap();
        let Some(Ok(Message::Text(command))) = within(first.next()).await else {
            panic!("expected CloseStream at the capture break");
        };
        assert_eq!(
            serde_json::from_str::<Value>(command.as_ref()).unwrap(),
            json!({"type":"CloseStream"})
        );
        within(first.send(results("From the old socket.", true)))
            .await
            .unwrap();
        within(first.send(Message::Close(None))).await.unwrap();
        let (tcp, _) = within(listener.accept()).await.unwrap();
        let mut second = within(tokio_tungstenite::accept_async(tcp)).await.unwrap();
        let Some(Ok(Message::Binary(bytes))) = within(second.next()).await else {
            panic!("expected the next source sample");
        };
        assert_eq!(
            bytes.as_ref(),
            &(-16384_i16).to_le_bytes().repeat(FRAME_SIZE)
        );
        within(second.send(results("После разрыва.", true)))
            .await
            .unwrap();
        assert!(matches!(
            timeout(STOP_DEADLINE, second.next()).await.unwrap(),
            None | Some(Err(_)) | Some(Ok(Message::Close(_)))
        ));
    });

    let Fixture {
        pipeline,
        audio,
        origin,
        mut events,
        worker,
    } = start_client(address);
    audio.offer(&[0.25; FRAME_SIZE], 16_000.0, origin + CAPTURE_OFFSET);
    within(received).await.unwrap();
    let after_gap = CAPTURE_OFFSET + 0.3;
    audio.offer(&[-0.5; FRAME_SIZE], 16_000.0, origin + after_gap);
    assert!(matches!(
        within(events.recv()).await,
        Some(TranscriptEvent::Gap(gap)) if gap.cause == DiscontinuityCause::DeviceChanged
    ));
    let Some(TranscriptEvent::Finalize(old)) = within(events.recv()).await else {
        panic!("the preceding final must survive the reconnect");
    };
    let Some(TranscriptEvent::Finalize(new)) = within(events.recv()).await else {
        panic!("the resumed stream must publish a final");
    };
    assert_eq!(old.text, "From the old socket.");
    assert!((old.start_time - CAPTURE_OFFSET).abs() < CLOCK_TOLERANCE);
    assert_eq!(new.text, "После разрыва.");
    assert!((new.start_time - after_gap).abs() < CLOCK_TOLERANCE);
    assert!(new.sequence > old.sequence);
    assert_ne!(new.id, old.id);
    pipeline.stop();
    timeout(STOP_DEADLINE, worker).await.unwrap().unwrap();
    within(server).await.unwrap();
    assert!(pipeline.snapshot().cloud_failure.is_none());
}

async fn reject_handshake(listener: TcpListener, response: String) {
    within(async {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            assert!(request.len() < 4096, "oversized fixture handshake");
            request.push(socket.read_u8().await.unwrap());
        }
        socket.write_all(response.as_bytes()).await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn connection_probe_upgrades_with_the_chosen_configuration_and_closes_without_payload() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let recognizer = fixture_recognizer(listener.local_addr().unwrap());
    let server = async {
        let mut socket = accept_listen(listener).await;
        assert!(matches!(
            within(socket.next()).await,
            Some(Ok(Message::Close(_)))
        ));
    };

    let (probe, ()) = tokio::join!(within(recognizer.verify_connection()), server);
    assert_eq!(probe, Ok(()));
}

#[tokio::test]
async fn connection_probe_reports_denied_authentication() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let recognizer = fixture_recognizer(listener.local_addr().unwrap());
    let server = reject_handshake(
        listener,
        "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
    );

    let (probe, ()) = tokio::join!(within(recognizer.verify_connection()), server);
    assert_eq!(probe, Err(CloudSpeechError::Authentication));
}

#[tokio::test]
async fn connection_probe_rejects_redirects_without_reaching_the_target() {
    let recipient = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let redirect = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let recognizer = fixture_recognizer(recipient.local_addr().unwrap());
    let address = redirect.local_addr().unwrap();
    let server = reject_handshake(recipient, format!(
        "HTTP/1.1 307 Temporary Redirect\r\nLocation: ws://{address}/elsewhere\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    ));
    let probe = async {
        tokio::select! {
            biased;
            _ = redirect.accept() => panic!("adapter followed a redirect"),
            result = recognizer.verify_connection() => result,
        }
    };

    let (probe, ()) = tokio::join!(within(probe), server);
    assert_eq!(probe, Err(CloudSpeechError::RedirectDenied));
}

#[tokio::test]
async fn handshake_reports_authentication_and_rate_limits() {
    for (status, expected) in [
        ("401 Unauthorized", CloudSpeechError::Authentication),
        ("429 Too Many Requests", CloudSpeechError::RateLimited),
    ] {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let client = start_client(listener.local_addr().unwrap());
        let server = tokio::spawn(reject_handshake(
            listener,
            format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
        ));
        client.audio.offer(
            &[0.25; FRAME_SIZE],
            16_000.0,
            client.origin + CAPTURE_OFFSET,
        );
        within(client.worker).await.unwrap();
        within(server).await.unwrap();
        assert_eq!(client.pipeline.snapshot().cloud_failure, Some(expected));
    }
}

#[tokio::test]
async fn handshake_redirect_cannot_reach_another_recipient() {
    let recipient = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let redirect = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let client = start_client(recipient.local_addr().unwrap());
    let address = redirect.local_addr().unwrap();
    let server = tokio::spawn(reject_handshake(recipient, format!(
        "HTTP/1.1 307 Temporary Redirect\r\nLocation: ws://{address}/elsewhere\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )));
    client.audio.offer(
        &[0.25; FRAME_SIZE],
        16_000.0,
        client.origin + CAPTURE_OFFSET,
    );
    within(async {
        tokio::select! {
            biased;
            _ = redirect.accept() => panic!("adapter followed a redirect"),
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
