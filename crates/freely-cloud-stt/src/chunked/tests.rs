use super::{ChunkedSpeechRecognizer, ChunkedSpeechTimeOrigin};
use crate::test_support::Fixture;
use freely_core::{
    AudioSource, DiscontinuityCause, SourceEpoch, TranscriptEvent, TranscriptFinality,
    TranscriptSegment,
};
use freely_stt::CloudSpeechError;
use std::{collections::BTreeMap, future::Future, net::Ipv4Addr, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    time::timeout,
};
use url::Url;

const KEY: &str = "synthetic-chunked-speech-key";
const COMPATIBLE_MODEL: &str = "local-model/exact-id";
const GROQ_MODEL: &str = "whisper-large-v3-turbo";
const AZURE_PATH: &str = "/speechtotext/transcriptions:transcribe?api-version=2025-10-15";
const AZURE_LOCALE: &str = "ru-RU";
const LANGUAGE: &str = "ru";
const SOURCE: AudioSource = AudioSource::SystemAudio;
const EPOCH: SourceEpoch = SourceEpoch::new(9);
const CAPTURE_START: f64 = 0.15;
const SAMPLE_RATE: usize = 16_000;
const FRAME_SAMPLES: usize = 320;
const VOICED_FRAMES: usize = 20;
const DEADLINE: Duration = Duration::from_secs(6);
const QUIET_DEADLINE: Duration = Duration::from_millis(120);

fn offer_frames(capture: &Fixture, first_frame: usize, count: usize, sample: f32) {
    for frame in first_frame..first_frame + count {
        let elapsed = (frame * FRAME_SAMPLES) as f64 / SAMPLE_RATE as f64;
        capture.audio.offer(
            &[sample; FRAME_SAMPLES],
            SAMPLE_RATE as f64,
            capture.origin + CAPTURE_START + elapsed,
        );
    }
}

fn complete_speech(capture: &Fixture) {
    offer_frames(capture, 0, VOICED_FRAMES, 0.125);
    assert!(capture.pipeline.finalize_utterance());
}

async fn next_final(capture: &mut Fixture) -> TranscriptSegment {
    let TranscriptEvent::Finalize(segment) = within(capture.events.recv()).await.unwrap() else {
        panic!("expected a final chunk transcript as the first event");
    };
    assert_eq!(segment.source, SOURCE);
    assert_eq!(segment.stream_epoch, EPOCH);
    assert_eq!(segment.finality, TranscriptFinality::Final);
    segment
}

async fn stop(capture: Fixture) {
    capture.pipeline.stop();
    within(capture.worker).await.unwrap();
    assert!(!capture.audio.is_accepting());
    assert!(capture.pipeline.snapshot().cloud_failure.is_none());
    assert!(capture.events.is_empty());
}

async fn expect_failure(mut capture: Fixture, expected: CloudSpeechError) {
    within(capture.worker).await.unwrap();
    assert_eq!(capture.pipeline.snapshot().cloud_failure, Some(expected));
    let TranscriptEvent::Gap(gap) = capture.events.try_recv().unwrap() else {
        panic!("expected exactly one gap for the failed transcription");
    };
    assert_eq!(gap.cause, DiscontinuityCause::DecodingFailure);
    assert!(capture.events.try_recv().is_err());
}

async fn within<T>(future: impl Future<Output = T>) -> T {
    timeout(DEADLINE, future)
        .await
        .expect("local transcription fixture stalled")
}

async fn listener() -> TcpListener {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap()
}

fn endpoint(listener: &TcpListener, path: &str) -> String {
    format!("http://{}{path}", listener.local_addr().unwrap())
}

fn compatible(listener: &TcpListener, key: Option<&str>) -> ChunkedSpeechRecognizer {
    ChunkedSpeechRecognizer::openai_compatible(
        &endpoint(listener, "/v1/audio/transcriptions"),
        COMPATIBLE_MODEL.into(),
        Some(LANGUAGE.into()),
        key,
    )
    .unwrap()
}

fn azure(listener: &TcpListener) -> ChunkedSpeechRecognizer {
    let mut recognizer =
        ChunkedSpeechRecognizer::azure_fast("northeurope", AZURE_LOCALE.into(), KEY).unwrap();
    recognizer.endpoint_override = Some(Url::parse(&endpoint(listener, AZURE_PATH)).unwrap());
    recognizer
}

struct Exchange {
    socket: TcpStream,
    request_line: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

struct Part<'a> {
    headers: &'a str,
    body: &'a [u8],
}

impl Exchange {
    async fn accept(listener: &TcpListener) -> Self {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = BufReader::new(socket);
        let mut request_line = String::new();
        assert!(socket.read_line(&mut request_line).await.unwrap() > 0);
        let mut headers = BTreeMap::new();
        loop {
            let mut line = String::new();
            assert!(socket.read_line(&mut line).await.unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            let (name, value) = line.trim_end().split_once(':').unwrap();
            headers.insert(name.to_ascii_lowercase(), value.trim_start().to_owned());
        }
        let length: usize = headers["content-length"].parse().unwrap();
        assert!(length == 0 || (44..=512 * 1024).contains(&length));
        let mut body = vec![0; length];
        socket.read_exact(&mut body).await.unwrap();
        Self {
            socket: socket.into_inner(),
            request_line,
            headers,
            body,
        }
    }

    fn wav(&self, path: &str, model: &str, format: &str, key: Option<&str>) -> Vec<i16> {
        assert_eq!(
            self.request_line.trim_end(),
            format!("POST {path} HTTP/1.1")
        );
        let expected = key.map(|key| format!("Bearer {key}"));
        assert_eq!(self.headers.get("authorization"), expected.as_ref());
        let parts = self.multipart();
        assert_eq!(parts["model"].body, model.as_bytes());
        assert_eq!(parts["language"].body, LANGUAGE.as_bytes());
        assert_eq!(parts["response_format"].body, format.as_bytes());
        assert!(!parts.contains_key("prompt"));
        assert!(!parts.contains_key("url"));
        assert!(parts.get("stream").is_none_or(|part| part.body == b"false"));

        Self::wav_pcm(&parts["file"])
    }

    fn wav_pcm(file: &Part<'_>) -> Vec<i16> {
        assert!(file.headers.contains("filename=\"utterance.wav\""));
        assert!(file
            .headers
            .to_ascii_lowercase()
            .contains("content-type: audio/wav"));
        let wave = file.body;
        assert!(wave.len() >= 44);
        assert_eq!(&wave[..4], b"RIFF");
        assert_eq!(le_u32(&wave[4..8]) as usize, wave.len() - 8);
        assert_eq!(&wave[8..16], b"WAVEfmt ");
        assert_eq!(le_u32(&wave[16..20]), 16);
        assert_eq!(&wave[20..24], b"\x01\x00\x01\x00"); // PCM, mono.
        assert_eq!(le_u32(&wave[24..28]), 16_000);
        assert_eq!(le_u32(&wave[28..32]), 32_000);
        assert_eq!(&wave[32..36], b"\x02\x00\x10\x00"); // Block size, bit depth.
        assert_eq!(&wave[36..40], b"data");
        assert_eq!(le_u32(&wave[40..44]) as usize, wave.len() - 44);
        let (samples, remainder) = wave[44..].as_chunks::<2>();
        assert!(remainder.is_empty());
        samples.iter().copied().map(i16::from_le_bytes).collect()
    }

    fn multipart(&self) -> BTreeMap<&str, Part<'_>> {
        let boundary = self.headers["content-type"]
            .strip_prefix("multipart/form-data; boundary=")
            .unwrap();
        let marker = format!("--{boundary}");
        let next = format!("\r\n{marker}");
        let mut input = self.body.as_slice();
        let mut parts = BTreeMap::new();
        loop {
            input = input.strip_prefix(marker.as_bytes()).unwrap();
            if input == b"--\r\n" {
                return parts;
            }
            input = input.strip_prefix(b"\r\n").unwrap();
            let header_len = find(input, b"\r\n\r\n");
            let headers = std::str::from_utf8(&input[..header_len]).unwrap();
            let name = headers
                .lines()
                .find_map(|line| {
                    let (key, value) = line.split_once(':')?;
                    key.eq_ignore_ascii_case("content-disposition")
                        .then_some(value)
                })
                .unwrap()
                .split(';')
                .find_map(|parameter| parameter.trim().strip_prefix("name=\""))
                .unwrap()
                .strip_suffix('"')
                .unwrap();
            input = &input[header_len + 4..];
            let data_len = find(input, next.as_bytes());
            assert!(parts
                .insert(
                    name,
                    Part {
                        headers,
                        body: &input[..data_len]
                    }
                )
                .is_none());
            input = &input[data_len + 2..];
        }
    }

    async fn reply(mut self, status: u16, headers: &str, body: &str) {
        let response = format!(
            "HTTP/1.1 {status} fixture\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len(),
        );
        self.socket.write_all(response.as_bytes()).await.unwrap();
    }

    async fn oversized_json(mut self) {
        self.socket.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
        ).await.unwrap();
        let padding = vec![b'x'; 64 * 1024];
        // The complete JSON would otherwise be valid and produce a short final transcript.
        let chunks = std::iter::once(br#"{"text":"valid","padding":""#.as_slice())
            .chain(std::iter::repeat_n(padding.as_slice(), 16))
            .chain(std::iter::once(b"\"}".as_slice()));
        for chunk in chunks {
            let header = format!("{:X}\r\n", chunk.len());
            if self.socket.write_all(header.as_bytes()).await.is_err()
                || self.socket.write_all(chunk).await.is_err()
                || self.socket.write_all(b"\r\n").await.is_err()
            {
                return; // The client can close as soon as it detects the limit.
            }
        }
        let _ = self.socket.write_all(b"0\r\n\r\n").await;
    }
}

fn find(bytes: &[u8], separator: &[u8]) -> usize {
    bytes
        .windows(separator.len())
        .position(|window| window == separator)
        .unwrap()
}

fn le_u32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes.try_into().unwrap())
}

fn assert_time(actual: f64, expected: f64) {
    assert!((actual - expected).abs() < 1e-6, "{actual} != {expected}");
}

#[test]
fn compatible_endpoint_keeps_the_selected_https_path_and_guards_cleartext() {
    for url in [
        "http://example.invalid/v1/audio/transcriptions",
        "http://192.168.0.2/v1/audio/transcriptions",
        "https://user@example.invalid/v1/audio/transcriptions",
        "https://example.invalid/v1/audio/transcriptions?key=fixture",
        "http://localhost:1234/v1/audio/models",
    ] {
        assert!(matches!(
            ChunkedSpeechRecognizer::openai_compatible(url, COMPATIBLE_MODEL.into(), None, None),
            Err(CloudSpeechError::Configuration)
        ));
    }
    for (input, expected) in [
        (
            "http://localhost:1234/service/audio/transcriptions",
            "http://127.0.0.1:1234/service/audio/transcriptions",
        ),
        (
            "http://[::1]:1234/service/audio/transcriptions",
            "http://[::1]:1234/service/audio/transcriptions",
        ),
        (
            "https://example.invalid/service/audio/transcriptions",
            "https://example.invalid/service/audio/transcriptions",
        ),
    ] {
        let recognizer =
            ChunkedSpeechRecognizer::openai_compatible(input, COMPATIBLE_MODEL.into(), None, None)
                .unwrap();
        assert_eq!(recognizer.endpoint(), expected);
    }
}

#[tokio::test]
async fn explicit_probe_submits_only_generated_silence_to_the_exact_route() {
    let listener = listener().await;
    let recognizer = compatible(&listener, Some(KEY));
    let server = async {
        let exchange = Exchange::accept(&listener).await;
        let pcm = exchange.wav(
            "/v1/audio/transcriptions",
            COMPATIBLE_MODEL,
            "json",
            Some(KEY),
        );
        assert_eq!(pcm.len(), SAMPLE_RATE / 2);
        assert!(pcm.iter().all(|sample| *sample == 0));
        exchange
            .reply(200, "Content-Type: application/json\r\n", r#"{"text":""}"#)
            .await;
    };
    let (result, ()) =
        within(async { tokio::join!(recognizer.verify_with_synthetic_audio(), server) }).await;
    assert_eq!(result, Ok(()));
    assert!(timeout(QUIET_DEADLINE, listener.accept()).await.is_err());
}

#[tokio::test]
async fn file_probes_report_rejected_credentials_and_can_be_rechecked() {
    let listener = listener().await;
    let mut groq =
        ChunkedSpeechRecognizer::groq(GROQ_MODEL.into(), Some(LANGUAGE.into()), KEY).unwrap();
    groq.endpoint_override =
        Some(Url::parse(&endpoint(&listener, "/openai/v1/audio/transcriptions")).unwrap());
    for (recognizer, path, model, format, key) in [
        (
            groq,
            "/openai/v1/audio/transcriptions",
            GROQ_MODEL,
            "verbose_json",
            Some(KEY),
        ),
        (
            compatible(&listener, Some(KEY)),
            "/v1/audio/transcriptions",
            COMPATIBLE_MODEL,
            "json",
            Some(KEY),
        ),
        (
            compatible(&listener, None),
            "/v1/audio/transcriptions",
            COMPATIBLE_MODEL,
            "json",
            None,
        ),
    ] {
        for (status, body, expected) in [
            (401, KEY, Err(CloudSpeechError::Authentication)),
            (403, KEY, Err(CloudSpeechError::Authentication)),
            (429, KEY, Err(CloudSpeechError::RateLimited)),
            (
                200,
                r#"{"error":{"type":"authentication_error"}}"#,
                Err(CloudSpeechError::Authentication),
            ),
            (200, r#"{}"#, Err(CloudSpeechError::Protocol)),
            (
                200,
                r#"{"text":"","error":{"code":"invalid_api_key"}}"#,
                Err(CloudSpeechError::Authentication),
            ),
            (
                200,
                r#"{"text":"","error":{"code":"unknown"}}"#,
                Err(CloudSpeechError::Rejected),
            ),
            (200, r#"{"text":""}"#, Ok(())),
        ] {
            let server = async {
                let exchange = Exchange::accept(&listener).await;
                let pcm = exchange.wav(path, model, format, key);
                assert!(pcm.iter().all(|sample| *sample == 0));
                exchange
                    .reply(status, "Content-Type: application/json\r\n", body)
                    .await;
            };
            let (result, ()) =
                within(async { tokio::join!(recognizer.verify_with_synthetic_audio(), server) })
                    .await;
            assert_eq!(result, expected);
        }
    }
}

#[tokio::test]
async fn compatible_uploads_only_a_completed_utterance_and_uses_its_capture_window() {
    let listener = listener().await;
    let recognizer = compatible(&listener, Some(KEY));
    assert_eq!(
        recognizer.timing().time_origin,
        ChunkedSpeechTimeOrigin::CaptureWindow
    );
    let mut capture = Fixture::start(recognizer, EPOCH);
    offer_frames(&capture, 0, VOICED_FRAMES, 0.125);
    assert!(timeout(QUIET_DEADLINE, listener.accept()).await.is_err());
    assert!(capture.events.is_empty());

    assert!(capture.pipeline.finalize_utterance());
    let exchange = within(Exchange::accept(&listener)).await;
    let pcm = exchange.wav(
        "/v1/audio/transcriptions",
        COMPATIBLE_MODEL,
        "json",
        Some(KEY),
    );
    assert_eq!(pcm, vec![4096; VOICED_FRAMES * FRAME_SAMPLES]);
    within(exchange.reply(
        200,
        "Content-Type: application/json\r\n",
        r#"{"text":"проверка"}"#,
    ))
    .await;
    let segment = next_final(&mut capture).await;
    assert_eq!(segment.text, "проверка");
    assert_time(segment.start_time, CAPTURE_START);
    assert_time(
        segment.end_time,
        CAPTURE_START + pcm.len() as f64 / SAMPLE_RATE as f64,
    );
    stop(capture).await;
}

#[tokio::test]
async fn groq_uploads_after_silence_and_uses_reported_segment_bounds() {
    let listener = listener().await;
    let mut recognizer =
        ChunkedSpeechRecognizer::groq(GROQ_MODEL.into(), Some(LANGUAGE.into()), KEY).unwrap();
    let timing = recognizer.timing();
    assert_eq!(
        timing.time_origin,
        ChunkedSpeechTimeOrigin::ProviderSegments
    );
    assert_eq!(timing.quiet_period, Duration::from_millis(450));
    assert_eq!(timing.max_utterance, Duration::from_secs(15));
    recognizer.endpoint_override =
        Some(Url::parse(&endpoint(&listener, "/openai/v1/audio/transcriptions")).unwrap());
    let mut capture = Fixture::start(recognizer, EPOCH);
    offer_frames(&capture, 0, VOICED_FRAMES, 0.125);
    offer_frames(&capture, VOICED_FRAMES, 23, 0.0);

    let exchange = within(Exchange::accept(&listener)).await;
    let pcm = exchange.wav(
        "/openai/v1/audio/transcriptions",
        GROQ_MODEL,
        "verbose_json",
        Some(KEY),
    );
    assert!(pcm.len() >= VOICED_FRAMES * FRAME_SAMPLES);
    assert!(pcm[..VOICED_FRAMES * FRAME_SAMPLES]
        .iter()
        .all(|&sample| sample == 4096));
    assert!(pcm[VOICED_FRAMES * FRAME_SAMPLES..]
        .iter()
        .all(|&sample| sample == 0));
    within(exchange.reply(
        200,
        "Content-Type: application/json\r\n",
        r#"{"text":"Готово.","segments":[{"text":"Готово.","start":0.06,"end":0.31}]}"#,
    ))
    .await;
    let segment = next_final(&mut capture).await;
    assert_eq!(segment.text, "Готово.");
    assert_time(segment.start_time, CAPTURE_START + 0.06);
    assert_time(segment.end_time, CAPTURE_START + 0.31);
    stop(capture).await;
}

#[test]
fn azure_uses_only_the_explicit_supported_public_region_and_locale() {
    for region in [
        "centralus",
        "NORTHEUROPE",
        "",
        "../eastus",
        "eastus@other.test",
    ] {
        assert!(matches!(
            ChunkedSpeechRecognizer::azure_fast(region, AZURE_LOCALE.into(), KEY),
            Err(CloudSpeechError::Configuration)
        ));
    }
    for locale in ["", "auto", "ru", "ru--RU", "ru_RU", "ru-RU\n"] {
        assert!(matches!(
            ChunkedSpeechRecognizer::azure_fast("northeurope", locale.into(), KEY),
            Err(CloudSpeechError::Configuration)
        ));
    }
    assert!(matches!(
        ChunkedSpeechRecognizer::azure_fast("northeurope", AZURE_LOCALE.into(), "invalid key"),
        Err(CloudSpeechError::Authentication)
    ));
    let recognizer =
        ChunkedSpeechRecognizer::azure_fast("northeurope", AZURE_LOCALE.into(), KEY).unwrap();
    assert_eq!(
        recognizer.endpoint(),
        format!("https://northeurope.api.cognitive.microsoft.com{AZURE_PATH}")
    );
    assert_eq!(
        recognizer.model_id(),
        super::AZURE_FAST_TRANSCRIPTION_PROFILE_ID
    );
    assert_eq!(recognizer.language(), Some(AZURE_LOCALE));
    assert!(recognizer.authorization.as_ref().unwrap().is_sensitive());
    assert_eq!(
        recognizer.timing().time_origin,
        ChunkedSpeechTimeOrigin::ProviderSegments
    );
}

#[tokio::test]
async fn azure_validates_credentials_without_uploading_audio() {
    let listener = listener().await;
    let recognizer = azure(&listener);
    let server = async {
        let exchange = Exchange::accept(&listener).await;
        assert_eq!(
            exchange.request_line.trim_end(),
            "POST /sts/v1.0/issueToken HTTP/1.1"
        );
        assert_eq!(exchange.headers["ocp-apim-subscription-key"], KEY);
        assert_eq!(
            exchange.headers["content-type"],
            "application/x-www-form-urlencoded"
        );
        assert!(!exchange.headers.contains_key("authorization"));
        assert!(exchange.body.is_empty());
        exchange.reply(200, "", "synthetic-unused-token").await;
    };
    let (result, ()) =
        within(async { tokio::join!(recognizer.verify_azure_fast_credentials(), server) }).await;
    assert_eq!(result, Ok(()));
}

#[tokio::test]
async fn azure_rejects_a_denied_or_missing_token_and_can_verify_again_without_audio() {
    let listener = listener().await;
    let recognizer = azure(&listener);
    for (status, body, expected) in [
        (403, "denied", Err(CloudSpeechError::Authentication)),
        (200, "", Err(CloudSpeechError::Protocol)),
        (
            200,
            "<html>login required</html>",
            Err(CloudSpeechError::Protocol),
        ),
        (
            200,
            r#"{"error":"access_denied"}"#,
            Err(CloudSpeechError::Protocol),
        ),
        (200, "fixture-issued-token", Ok(())),
    ] {
        let server = async {
            let exchange = Exchange::accept(&listener).await;
            assert_eq!(exchange.headers["ocp-apim-subscription-key"], KEY);
            assert!(exchange.body.is_empty());
            exchange.reply(status, "", body).await;
        };
        let (result, ()) =
            within(async { tokio::join!(recognizer.verify_azure_fast_credentials(), server) })
                .await;
        assert_eq!(result, expected);
    }
}

#[tokio::test]
async fn azure_uploads_a_completed_wav_with_its_locale_and_maps_phrase_times() {
    let listener = listener().await;
    let mut capture = Fixture::start(azure(&listener), EPOCH);
    offer_frames(&capture, 0, VOICED_FRAMES, 0.125);
    assert!(timeout(QUIET_DEADLINE, listener.accept()).await.is_err());
    assert!(capture.events.is_empty());

    assert!(capture.pipeline.finalize_utterance());
    let exchange = within(Exchange::accept(&listener)).await;
    assert_eq!(
        exchange.request_line.trim_end(),
        format!("POST {AZURE_PATH} HTTP/1.1")
    );
    assert_eq!(exchange.headers["ocp-apim-subscription-key"], KEY);
    assert!(!exchange.headers.contains_key("authorization"));
    let parts = exchange.multipart();
    assert_eq!(parts.len(), 2);
    assert_eq!(
        Exchange::wav_pcm(&parts["audio"]),
        vec![4096; VOICED_FRAMES * FRAME_SAMPLES]
    );
    let definition: serde_json::Value = serde_json::from_slice(parts["definition"].body).unwrap();
    assert_eq!(
        definition,
        serde_json::json!({"locales": [AZURE_LOCALE], "profanityFilterMode": "None"})
    );
    within(exchange.reply(
        200,
        "Content-Type: application/json\r\n",
        r#"{
          "durationMilliseconds":400,
          "combinedPhrases":[{"text":"Проверка. Готово."}],
          "phrases":[
            {"locale":"ru-RU","text":"Проверка.","offsetMilliseconds":60,"durationMilliseconds":140},
            {"locale":"ru-RU","text":"Готово.","offsetMilliseconds":260,"durationMilliseconds":100}
          ]
        }"#,
    ))
    .await;
    let segment = next_final(&mut capture).await;
    assert_eq!(segment.text, "Проверка. Готово.");
    assert_time(segment.start_time, CAPTURE_START + 0.06);
    assert_time(segment.end_time, CAPTURE_START + 0.36);
    stop(capture).await;
}

#[test]
fn azure_silence_is_empty_and_timestamps_cannot_escape_the_uploaded_wav() {
    use super::azure::decode;
    assert_eq!(
        decode(br#"{"combinedPhrases":[],"phrases":[]}"#, 0.4),
        Ok(None)
    );
    for times in [
        r#"[]"#,
        r#"[{"offsetMilliseconds":401,"durationMilliseconds":100}]"#,
        r#"[{"offsetMilliseconds":300,"durationMilliseconds":200}]"#,
        r#"[{"offsetMilliseconds":-1,"durationMilliseconds":2}]"#,
    ] {
        let response = format!(r#"{{"combinedPhrases":[{{"text":"fixture"}}],"phrases":{times}}}"#);
        assert_eq!(
            decode(response.as_bytes(), 0.4),
            Err(CloudSpeechError::Protocol)
        );
    }
}

#[tokio::test]
async fn azure_protects_the_resource_key_and_audio_when_origin_redirects() {
    let origin = listener().await;
    let redirected = listener().await;
    let capture = Fixture::start(azure(&origin), EPOCH);
    complete_speech(&capture);
    let exchange = within(Exchange::accept(&origin)).await;
    let location = format!("Location: {}\r\n", endpoint(&redirected, AZURE_PATH));
    within(exchange.reply(307, &location, "")).await;
    expect_failure(capture, CloudSpeechError::RedirectDenied).await;
    assert!(timeout(QUIET_DEADLINE, redirected.accept()).await.is_err());
    assert!(timeout(QUIET_DEADLINE, origin.accept()).await.is_err());
}

#[tokio::test]
async fn compatible_denies_redirects_without_resending_captured_audio() {
    let origin = listener().await;
    let redirected = listener().await;
    let capture = Fixture::start(compatible(&origin, Some(KEY)), EPOCH);
    complete_speech(&capture);
    let exchange = within(Exchange::accept(&origin)).await;
    assert!(!exchange
        .wav(
            "/v1/audio/transcriptions",
            COMPATIBLE_MODEL,
            "json",
            Some(KEY)
        )
        .is_empty());
    let location = format!(
        "Location: {}\r\n",
        endpoint(&redirected, "/v1/audio/transcriptions")
    );
    within(exchange.reply(307, &location, "")).await;
    expect_failure(capture, CloudSpeechError::RedirectDenied).await;
    assert!(timeout(QUIET_DEADLINE, redirected.accept()).await.is_err());
    assert!(timeout(QUIET_DEADLINE, origin.accept()).await.is_err());
}

#[tokio::test]
async fn compatible_rejects_an_oversized_streamed_json_response() {
    let listener = listener().await;
    let capture = Fixture::start(compatible(&listener, None), EPOCH);
    complete_speech(&capture);
    let exchange = within(Exchange::accept(&listener)).await;
    assert!(!exchange
        .wav("/v1/audio/transcriptions", COMPATIBLE_MODEL, "json", None)
        .is_empty());
    within(exchange.oversized_json()).await;
    expect_failure(capture, CloudSpeechError::Protocol).await;
}

#[tokio::test]
async fn revoking_capture_drops_a_pending_transcription_without_emitting_text() {
    let listener = listener().await;
    let capture = Fixture::start(compatible(&listener, None), EPOCH);
    complete_speech(&capture);
    let request = within(Exchange::accept(&listener)).await;
    // Keep the request pending until the cancelled capture owner has returned.
    stop(capture).await;
    drop(request);
    assert!(timeout(QUIET_DEADLINE, listener.accept()).await.is_err());
}
