use super::*;
use crate::test_support::{rpc::Exchange, within, Fixture};
use freely_core::{SourceEpoch, TranscriptEvent};
use futures_util::StreamExt;
use prost::Message;
use std::sync::atomic::AtomicBool;
use tokio::net::TcpListener;

#[tokio::test]
async fn speechkit_grpc_rechecks_credentials_without_audio_then_transcribes_on_a_new_stream() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let voice = |key: &str| {
        let mut voice = YandexSpeechKitRecognizer::new(
            YandexSpeechKitRegion::Kazakhstan,
            "general",
            "ru-RU",
            key,
        )
        .unwrap();
        voice.endpoint_override = Some(listener.local_addr().unwrap());
        voice
    };
    for (key, status, expected) in [
        (
            "expired",
            tonic::Code::Unauthenticated,
            Err(CloudSpeechError::Authentication),
        ),
        (
            "forbidden",
            tonic::Code::PermissionDenied,
            Err(CloudSpeechError::Authentication),
        ),
        ("replacement", tonic::Code::Ok, Ok(())),
    ] {
        let client = voice(key);
        let options = client.session_options();
        let probe = tokio::spawn(async move { client.verify_connection().await });
        let mut call = within(Exchange::accept(
            &listener,
            wire::RECOGNIZE_STREAMING,
            &format!("Api-Key {key}"),
            None,
            options,
            None,
        ))
        .await;
        call.finish(status);
        assert_eq!(within(probe).await.unwrap(), expected);
    }

    let client = voice("replacement");
    let options = client.session_options();
    let mut session = Fixture::start(client, SourceEpoch::new(1));
    session.offer_100ms(0.125, 0.0);
    let mut call = within(Exchange::accept(
        &listener,
        wire::RECOGNIZE_STREAMING,
        "Api-Key replacement",
        None,
        options,
        Some(StreamingRequest::audio([0, 16].repeat(1600))),
    ))
    .await;
    call.send(StreamingResponse {
        audio_cursors: Some(wire::AudioCursors {
            received_data_ms: 100,
            final_time_ms: 100,
            final_index: 1,
            ..Default::default()
        }),
        event: Some(Event::Final(wire::AlternativeUpdate {
            alternatives: vec![wire::Alternative {
                text: "Привет".into(),
                end_time_ms: 100,
                ..Default::default()
            }],
        })),
    });
    assert!(
        matches!(within(session.events.recv()).await, Some(TranscriptEvent::Finalize(text)) if text.text == "Привет")
    );
    session.stop().await;
}

#[test]
fn pins_exact_model_and_region_with_sensitive_service_account_authorization() {
    let settings = YandexSpeechKitRecognizer::new(
        YandexSpeechKitRegion::Kazakhstan,
        "general:rc",
        "ru-RU",
        "synthetic-test-key",
    )
    .unwrap();
    assert_eq!(settings.region().id(), "kz1");
    assert_eq!(settings.endpoint(), "https://stt.api.ml.yandexcloud.kz:443");
    assert_eq!(settings.model(), "general:rc");
    assert_eq!(settings.language_code(), "ru-RU");
    let authorization = settings.authorization().unwrap();
    assert_eq!(
        authorization.to_str().unwrap(),
        "Api-Key synthetic-test-key"
    );
    assert!(authorization.is_sensitive());
    assert!(!format!("{authorization:?}").contains("synthetic-test-key"));
    assert_eq!(
        YandexSpeechKitRegion::from_id("ru-central1")
            .unwrap()
            .endpoint(),
        "https://stt.api.cloud.yandex.net:443"
    );
    assert_eq!(YandexSpeechKitRegion::from_id("global"), None);
    assert_eq!(
        YandexSpeechKitRecognizer::new(
            YandexSpeechKitRegion::Russia,
            "general",
            "auto",
            "bad\r\nkey",
        )
        .err(),
        Some(CloudSpeechError::Authentication)
    );
    assert_eq!(
        YandexSpeechKitRecognizer::new(
            YandexSpeechKitRegion::Russia,
            "general ",
            "auto",
            "synthetic-test-key",
        )
        .err(),
        Some(CloudSpeechError::Configuration)
    );
}

#[tokio::test]
async fn options_precede_audio_and_progress_tracks_the_outgoing_stream() {
    let settings = StreamingRequest::configure("general", "auto");
    let settings_bytes = settings.encode_to_vec();
    let sent_samples = Arc::new(AtomicU64::new(0));
    let (send, receive) = mpsc::channel(2);
    send.try_send(vec![1, 2, 3, 4]).unwrap();
    send.try_send(vec![5, 6]).unwrap();
    let requests = stream_requests(
        settings,
        StreamingRequest::audio,
        receive,
        sent_samples.clone(),
        || false,
    );
    tokio::pin!(requests);
    assert_eq!(
        requests.next().await.unwrap().encode_to_vec(),
        settings_bytes
    );
    assert_eq!(sent_samples.load(Ordering::Acquire), 0);
    assert_eq!(
        requests.next().await.unwrap().encode_to_vec(),
        [0x12, 6, 0x0a, 4, 1, 2, 3, 4]
    );
    assert_eq!(sent_samples.load(Ordering::Acquire), 2);
    drop(send);
    assert_eq!(
        requests.next().await.unwrap().encode_to_vec(),
        [0x12, 4, 0x0a, 2, 5, 6]
    );
    assert!(requests.next().await.is_none());
    assert_eq!(sent_samples.load(Ordering::Acquire), 3);
}

#[tokio::test]
async fn revoked_request_body_does_not_yield_buffered_pcm_or_count_it() {
    let cancelled = Arc::new(AtomicBool::new(false));
    let gate = Arc::clone(&cancelled);
    let sent_samples = Arc::new(AtomicU64::new(0));
    let (send, receive) = mpsc::channel(2);
    send.try_send(vec![1, 2]).unwrap();
    let requests = stream_requests(
        StreamingRequest::configure("general", "auto"),
        StreamingRequest::audio,
        receive,
        sent_samples.clone(),
        move || gate.load(Ordering::Acquire),
    );
    tokio::pin!(requests);
    assert!(requests.next().await.is_some());

    cancelled.store(true, Ordering::Release);
    assert!(requests.next().await.is_none());
    assert_eq!(sent_samples.load(Ordering::Acquire), 0);
    assert!(send.is_closed());
}
