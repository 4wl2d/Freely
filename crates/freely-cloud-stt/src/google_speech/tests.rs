use super::*;
use crate::pcm::CHUNK_BYTES;
use crate::test_support::{rpc::Exchange, within, Fixture};
use freely_core::{SourceEpoch, TranscriptEvent};
use futures_util::StreamExt;
use std::{future::Future, sync::atomic::AtomicBool};
use tokio::net::TcpListener;

#[tokio::test]
async fn catalogue_rejects_expired_tokens_then_accepts_a_fresh_project_token_without_audio() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let metadata = r#"{"locationId":"eu","metadata":{"languages":{"models":{"ru-RU":{"modelFeatures":{"chirp_3":{}}}}}}}"#;
    for (token, status, body, expected) in [
        (
            "expired",
            401,
            "sensitive response",
            Err(CloudSpeechError::Authentication),
        ),
        (
            "forbidden",
            403,
            "sensitive response",
            Err(CloudSpeechError::Authentication),
        ),
        ("replaced", 200, metadata, Ok(())),
    ] {
        let mut voice = GoogleSpeechRecognizer::new(
            GoogleSpeechRegion::Eu,
            "fixture-project",
            "chirp_3",
            "ru-RU",
            token,
        )
        .unwrap();
        voice.endpoint_override = Some(listener.local_addr().unwrap());
        let server = async {
            let mut input = BufReader::new(listener.accept().await.unwrap().0);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert!(input.read_line(&mut headers).await.unwrap() > 0);
                assert!(headers.len() < 8192);
            }
            let mut lines = headers.lines();
            assert_eq!(
                lines.next(),
                Some("GET /v2/projects/fixture-project/locations/eu HTTP/1.1")
            );
            assert!(headers
                .lines()
                .any(|h| h == format!("authorization: Bearer {token}")));
            assert!(headers
                .lines()
                .any(|h| h == "x-goog-user-project: fixture-project"));
            assert!(input.buffer().is_empty());
            let reply = format!("HTTP/1.1 {status} fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
            input.get_mut().write_all(reply.as_bytes()).await.unwrap();
        };
        let (result, ()) = within(async { tokio::join!(voice.verify_connection(), server) }).await;
        assert_eq!(result, expected);
    }
}

#[tokio::test]
async fn google_grpc_checks_project_and_token_on_the_actual_transcription_stream() {
    use protocol::{Alternative, RecognitionResult, TimeOffset};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    for denied in [true, false] {
        let mut voice = recognizer();
        voice.endpoint_override = Some(listener.local_addr().unwrap());
        let options = voice.session_options();
        let mut session = Fixture::start(voice, SourceEpoch::new(1));
        session.offer_100ms(0.125, 0.0);
        let mut call = within(Exchange::accept(
            &listener,
            STREAMING_METHOD,
            "Bearer fixture-bearer",
            Some("fixture-project"),
            options,
            Some(StreamingRequest::audio([0, 16].repeat(1600))),
        ))
        .await;
        if denied {
            call.finish(tonic::Code::PermissionDenied);
            within(session.worker).await.unwrap();
            assert_eq!(
                session.pipeline.snapshot().cloud_failure,
                Some(CloudSpeechError::Authentication)
            );
            continue;
        }
        call.send(StreamingResponse {
            results: vec![RecognitionResult {
                alternatives: vec![Alternative {
                    transcript: "Привет".into(),
                    ..Default::default()
                }],
                is_final: true,
                result_end_offset: Some(TimeOffset {
                    seconds: 0,
                    nanos: 100_000_000,
                }),
            }],
            ..Default::default()
        });
        assert!(
            matches!(within(session.events.recv()).await, Some(TranscriptEvent::Finalize(text)) if text.text == "Привет")
        );
        session.stop().await;
    }
}

#[tokio::test]
async fn queued_audio_does_not_advance_google_timestamps() {
    let (send, receive) = mpsc::channel(2);
    let progress = RpcProgress::default();
    let settings = recognizer().session_options();
    let requests = stream_requests(
        settings.clone(),
        StreamingRequest::audio,
        receive,
        progress.sent_samples.clone(),
        || false,
    );
    tokio::pin!(requests);
    send.try_send(vec![1; CHUNK_BYTES]).unwrap();
    assert_eq!(requests.next().await.unwrap(), settings);
    assert_eq!(progress.sent_samples.load(Ordering::Acquire), 0);
    assert_eq!(
        requests.next().await.unwrap(),
        StreamingRequest::audio(vec![1; CHUNK_BYTES])
    );
    assert_eq!(progress.sent_samples.load(Ordering::Acquire), 1600);
}

#[tokio::test]
async fn revoked_request_body_drops_pcm_arriving_during_a_pending_read() {
    let cancelled = Arc::new(AtomicBool::new(false));
    let gate = Arc::clone(&cancelled);
    let (send, receive) = mpsc::channel(2);
    let progress = RpcProgress::default();
    let requests = stream_requests(
        recognizer().session_options(),
        StreamingRequest::audio,
        receive,
        progress.sent_samples.clone(),
        move || gate.load(Ordering::Acquire),
    );
    tokio::pin!(requests);
    assert!(requests.next().await.is_some());
    let next = requests.next();
    tokio::pin!(next);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(next.as_mut().poll(&mut cx).is_pending());

    cancelled.store(true, Ordering::Release);
    send.try_send(vec![1, 2]).unwrap();
    assert!(next.await.is_none());
    assert_eq!(progress.sent_samples.load(Ordering::Acquire), 0);
    assert!(send.is_closed());
}

fn recognizer() -> GoogleSpeechRecognizer {
    GoogleSpeechRecognizer::new(
        GoogleSpeechRegion::Eu,
        "fixture-project",
        "chirp_3",
        "ru-RU",
        "fixture-bearer",
    )
    .unwrap()
}

#[test]
fn resource_and_credentials_are_fixed_to_the_selected_project_and_region() {
    let voice = recognizer();
    assert_eq!(voice.endpoint(), "https://eu-speech.googleapis.com");
    assert_eq!(
        voice.recognizer(),
        "projects/fixture-project/locations/eu/recognizers/_"
    );
    assert_eq!(voice.model(), "chirp_3");
    assert_eq!(voice.language(), "ru-RU");
    let mut request = Request::new(());
    voice.authorize(&mut request).unwrap();
    assert_eq!(
        request
            .metadata()
            .get("x-goog-user-project")
            .unwrap()
            .to_str()
            .unwrap(),
        "fixture-project"
    );
    assert!(request
        .metadata()
        .get("authorization")
        .unwrap()
        .is_sensitive());
    assert!(!format!("{request:?}").contains("fixture-bearer"));
    assert_eq!(
        "us-speech.googleapis.com".parse::<GoogleSpeechRegion>(),
        Err(CloudSpeechError::Configuration)
    );
}

#[test]
fn project_preview_and_stream_admit_the_same_ids_and_numbers() {
    for (value, valid) in [
        ("abc-01", true),
        ("123456", true),
        ("12345678901234567890", true),
        ("abcdefghijklmnopqrstuvwxyz1234", true),
        ("12345", false),
        ("123456789012345678901", false),
        ("abcdefghijklmnopqrstuvwxyz12345", false),
        ("abcde-", false),
        ("12project", false),
        ("Project", false),
        ("abc /def", false),
        ("project\n", false),
    ] {
        assert_eq!(valid_project(value), valid, "{value:?}");
        let connection = GoogleSpeechRecognizer::new(
            GoogleSpeechRegion::Global,
            value,
            "long",
            "en-US",
            "fixture",
        );
        assert_eq!(connection.is_ok(), valid, "{value:?}");
    }
}

#[test]
fn rejects_malformed_projects_and_tokens_without_a_connection() {
    for malformed in ["../other", "project/name", "https://fake.test", "proj-"] {
        assert_eq!(
            GoogleSpeechRecognizer::new(
                GoogleSpeechRegion::Us,
                malformed,
                "chirp_3",
                "en-US",
                "fixture"
            )
            .err(),
            Some(CloudSpeechError::Configuration)
        );
    }
    assert_eq!(
        GoogleSpeechRecognizer::new(
            GoogleSpeechRegion::Us,
            "fixture-project",
            "chirp_3",
            "en-US",
            "bad\r\nauthorization"
        )
        .err(),
        Some(CloudSpeechError::Authentication)
    );
}

#[test]
fn regional_catalogue_must_contain_the_exact_model_and_language() {
    let voice = recognizer();
    let mut catalogue = serde_json::json!({
        "locationId": "eu",
        "metadata": {
            "@type": "type.googleapis.com/google.cloud.speech.v2.LocationsMetadata",
            "languages": { "models": { "ru-RU": { "modelFeatures": { "chirp_3": {} } } } }
        }
    });
    assert!(voice
        .verify_location(&serde_json::to_vec(&catalogue).unwrap())
        .is_ok());
    catalogue["locationId"] = "us".into();
    assert_eq!(
        voice.verify_location(&serde_json::to_vec(&catalogue).unwrap()),
        Err(CloudSpeechError::Protocol)
    );
    catalogue["locationId"] = "eu".into();
    catalogue["metadata"]["languages"]["models"]["ru-RU"]["modelFeatures"] =
        serde_json::json!({"chirp_2": {}});
    assert_eq!(
        voice.verify_location(&serde_json::to_vec(&catalogue).unwrap()),
        Err(CloudSpeechError::Rejected)
    );
}

#[test]
fn maps_expired_credentials_and_provider_errors_without_remote_details() {
    let status = Status::unauthenticated("provider response may contain credentials");
    assert_eq!(redact_status(status), CloudSpeechError::Authentication);
    assert_eq!(
        classify(tonic::Code::ResourceExhausted),
        CloudSpeechError::RateLimited
    );
    assert_eq!(
        crate::http::status_error(307),
        CloudSpeechError::RedirectDenied
    );
}
