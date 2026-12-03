use super::*;
use freely_audio::{monotonic_uptime_seconds, AudioIngress, SourcePipeline};
use freely_core::{AudioSource, SourceEpoch, TranscriptEvent, TranscriptFinality};
use serde_json::json;
use std::collections::BTreeMap;
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};
use tokio::net::TcpListener;
use tokio_tungstenite::{
    accept_hdr_async,
    tungstenite::handshake::server::{Request as HandshakeRequest, Response},
};
use url::Url;

const REGION: &str = "eu-west-1";
const LANGUAGE: &str = "en-GB";
const ACCESS: &str = "EXAMPLEACCESS";
const SECRET: &str = "test-secret+base";
const SESSION: &str = "F+/=";
const EPOCH: SourceEpoch = SourceEpoch::new(31);
const FRAME_SAMPLES: usize = SAMPLE_RATE as usize / 50;
const CAPTURE_OFFSET: f64 = 0.25;

fn credentials() -> AwsTranscribeCredentials {
    AwsTranscribeCredentials::new(ACCESS, SECRET, Some(SESSION)).unwrap()
}

fn fixture(address: SocketAddr) -> AwsTranscribeRecognizer {
    let mut recognizer =
        AwsTranscribeRecognizer::new(REGION, LANGUAGE, None, credentials()).unwrap();
    recognizer.endpoint_override =
        Some(Url::parse(&format!("ws://{address}{}", signing::PATH)).unwrap());
    recognizer
}

async fn within<T>(work: impl Future<Output = T>) -> T {
    time::timeout(Duration::from_secs(5), work)
        .await
        .expect("local AWS fixture stalled")
}

async fn accept(listener: TcpListener) -> WebSocketStream<TcpStream> {
    let (tcp, _) = within(listener.accept()).await.unwrap();
    #[allow(clippy::result_large_err)]
    let handshake = accept_hdr_async(tcp, |request: &HandshakeRequest, response: Response| {
        assert_eq!(request.uri().path(), signing::PATH);
        assert!(request.headers().get("authorization").is_none());
        let query = request.uri().query().unwrap();
        assert!(!query.contains(SECRET));
        let parts: BTreeMap<_, _> = url::form_urlencoded::parse(query.as_bytes()).collect();
        assert_eq!(parts["X-Amz-Algorithm"], "AWS4-HMAC-SHA256");
        assert!(parts["X-Amz-Credential"].ends_with("/eu-west-1/transcribe/aws4_request"));
        assert_eq!(parts["X-Amz-Security-Token"], SESSION);
        assert_eq!(parts["X-Amz-SignedHeaders"], "host");
        assert_eq!(parts["X-Amz-Signature"].len(), 64);
        assert_eq!(parts["language-code"], LANGUAGE);
        assert_eq!(parts["media-encoding"], "pcm");
        assert_eq!(parts["sample-rate"], "16000");
        Ok(response)
    });
    within(handshake).await.unwrap()
}

#[test]
fn request_signs_the_pinned_aws_host_and_exposes_only_unsigned_endpoint() {
    let recognizer = AwsTranscribeRecognizer::new(REGION, LANGUAGE, None, credentials()).unwrap();
    let endpoint =
        "wss://transcribestreaming.eu-west-1.amazonaws.com:8443/stream-transcription-websocket";
    assert_eq!(recognizer.endpoint(), endpoint);
    assert_eq!(recognizer.region(), REGION);
    assert_eq!(
        recognizer.request().unwrap().headers()["host"],
        "transcribestreaming.eu-west-1.amazonaws.com:8443"
    );
    assert!(matches!(
        AwsTranscribeRecognizer::new("evil.example", LANGUAGE, None, credentials()),
        Err(CloudSpeechError::Configuration)
    ));
    assert!(matches!(
        AwsTranscribeRecognizer::new(REGION, "en-US&other=value", None, credentials()),
        Err(CloudSpeechError::Configuration)
    ));
}

#[tokio::test]
async fn verification_performs_a_signed_handshake_and_sends_no_audio() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let mut ws = accept(listener).await;
        assert!(matches!(
            within(ws.next()).await,
            Some(Ok(Message::Close(_)))
        ));
    });
    within(fixture(address).verify_connection()).await.unwrap();
    within(server).await.unwrap();
}

fn transcript(id: &str, text: &str, partial: bool) -> Message {
    let body = json!({
        "Transcript": {
            "Results": [{
                "ResultId": id,
                "StartTime": 0.0,
                "EndTime": 0.1,
                "IsPartial": partial,
                "Alternatives": [{ "Transcript": text }],
            }],
        },
    })
    .to_string();
    Message::Binary(
        event_stream::encode(
            &[
                (":content-type", "application/json"),
                (":event-type", "TranscriptEvent"),
                (":message-type", "event"),
            ],
            body.as_bytes(),
        )
        .into(),
    )
}

fn offer_chunk(audio: &AudioIngress, origin: f64, start: usize, sample: f32) {
    for index in start..start + 5 {
        audio.offer(
            &[sample; FRAME_SAMPLES],
            SAMPLE_RATE as f64,
            origin + CAPTURE_OFFSET + index as f64 / 50.0,
        );
    }
}

#[tokio::test]
async fn streams_batched_pcm_and_preserves_segment_identity_until_revocation() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let mut ws = accept(listener).await;
        for sample in [-16_384_i16, 8_192_i16] {
            let Some(Ok(Message::Binary(frame))) = within(ws.next()).await else {
                panic!("expected a binary AudioEvent");
            };
            let expected =
                event_stream::encode_audio(&sample.to_le_bytes().repeat(SAMPLE_RATE as usize / 10))
                    .unwrap();
            assert_eq!(frame.as_ref(), expected.as_slice());
            if sample < 0 {
                within(ws.send(transcript("partial-id", "test", true)))
                    .await
                    .unwrap();
            }
        }
        within(ws.send(transcript("final-id", "Test.", false)))
            .await
            .unwrap();
        assert!(matches!(
            within(ws.next()).await,
            None | Some(Err(_)) | Some(Ok(Message::Close(_)))
        ));
    });
    let audio = Arc::new(AudioIngress::default());
    let origin = monotonic_uptime_seconds() - 1.0;
    let pipeline = Arc::new(SourcePipeline::new_streaming(
        AudioSource::SystemAudio,
        EPOCH,
        audio.clone(),
        Arc::new(fixture(address)),
        origin,
        None,
    ));
    let (send, mut events) = mpsc::unbounded_channel();
    let running = pipeline.clone();
    let worker = tokio::spawn(async move {
        running.run(|event| send.send(event).unwrap()).await;
    });

    offer_chunk(&audio, origin, 0, -0.5);
    let TranscriptEvent::Upsert(partial) = within(events.recv()).await.unwrap() else {
        panic!("expected AWS partial");
    };
    assert_eq!(partial.text, "test");
    assert_eq!(partial.finality, TranscriptFinality::Partial);
    assert_eq!(partial.source, AudioSource::SystemAudio);
    assert_eq!(partial.stream_epoch, EPOCH);
    assert!((partial.start_time - CAPTURE_OFFSET).abs() < 1e-6);
    assert!((partial.end_time - CAPTURE_OFFSET - 0.1).abs() < 1e-6);

    offer_chunk(&audio, origin, 5, 0.25);
    let TranscriptEvent::Finalize(final_result) = within(events.recv()).await.unwrap() else {
        panic!("expected AWS final");
    };
    assert_eq!(final_result.text, "Test.");
    assert_eq!(final_result.id, partial.id);
    assert_eq!(final_result.sequence, partial.sequence);
    assert!(final_result.revision > partial.revision);

    pipeline.cancel_token().store(true, Ordering::Release);
    offer_chunk(&audio, origin, 10, 0.75);
    within(worker).await.unwrap();
    within(server).await.unwrap();
    assert!(!audio.is_accepting());
    assert!(pipeline.snapshot().cloud_failure.is_none());
}
