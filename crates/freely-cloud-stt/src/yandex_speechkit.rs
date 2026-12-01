//! Yandex SpeechKit v3 bidirectional recognition for explicitly selected regional endpoints.

mod results;
mod wire;

use freely_audio::{
    AudioNormalizer, CapturedAudio, SpeechStreamFuture, StreamingSpeechInput, StreamingSpeechIo,
    StreamingSpeechOutput, StreamingSpeechSource, StreamingSpeechTranscribing,
};
use freely_stt::{CloudSpeechError, SttError};
use futures_util::{stream, Stream};
use results::Results;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use std::time::Duration;
use tokio::{sync::mpsc, time};
use tonic::metadata::{Ascii, MetadataValue};
use tonic::transport::{Channel, ClientTlsConfig, Endpoint};
use tonic::{client::Grpc, CancellationHandle, Code, Request, Streaming};
use tonic_prost::ProstCodec;
use zeroize::Zeroizing;

use wire::{response::Event, StreamingRequest, StreamingResponse};

const SAMPLE_RATE: u32 = 16_000;
const CHUNK_BYTES: usize = 2 * SAMPLE_RATE as usize / 10;
const MAX_FRAME_SAMPLES: usize = SAMPLE_RATE as usize;
// Leave headroom under SpeechKit's 300-second and 10 MB limits for the final capture frame.
const ROTATE_BYTES: usize = 285 * 2 * SAMPLE_RATE as usize;
const OPEN_TIMEOUT: Duration = Duration::from_secs(8);
const SEND_TIMEOUT: Duration = Duration::from_secs(4);
const IDLE_TIMEOUT: Duration = Duration::from_secs(4);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(15);
const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// The countries use different endpoints, accounts, and storage locations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YandexSpeechKitRegion {
    Russia,
    Kazakhstan,
}

impl YandexSpeechKitRegion {
    pub const ALL: [Self; 2] = [Self::Russia, Self::Kazakhstan];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Russia => "ru-central1",
            Self::Kazakhstan => "kz1",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|region| region.id() == id)
    }

    pub const fn endpoint(self) -> &'static str {
        match self {
            Self::Russia => "https://stt.api.cloud.yandex.net:443",
            Self::Kazakhstan => "https://stt.api.ml.yandexcloud.kz:443",
        }
    }
}

/// Documented streaming model identifiers, checked on 2026-12-01.
/// Connection settings may also contain another exact model identifier.
pub const YANDEX_SPEECHKIT_MODELS: &[&str] = &["general", "general:rc", "general:deprecated"];

pub struct YandexSpeechKitRecognizer {
    region: YandexSpeechKitRegion,
    model: String,
    language_code: String,
    api_key: Zeroizing<String>,
}

impl YandexSpeechKitRecognizer {
    /// Uses a SpeechKit service account API key. The service account must belong
    /// to the selected region and have the ai.speechkit-stt.user role. No network is opened.
    pub fn new(
        region: YandexSpeechKitRegion,
        model: &str,
        language_code: &str,
        api_key: &str,
    ) -> Result<Self, CloudSpeechError> {
        if model.is_empty()
            || model.len() > 128
            || !model.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'-' | b'_' | b'.')
            })
            || !valid_language_code(language_code)
        {
            return Err(CloudSpeechError::Configuration);
        }
        if api_key.is_empty()
            || api_key.len() > 4096
            || !api_key.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(CloudSpeechError::Authentication);
        }
        Ok(Self {
            region,
            model: model.to_owned(),
            language_code: language_code.to_owned(),
            api_key: Zeroizing::new(api_key.to_owned()),
        })
    }

    pub const fn region(&self) -> YandexSpeechKitRegion {
        self.region
    }

    pub const fn endpoint(&self) -> &'static str {
        self.region.endpoint()
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn language_code(&self) -> &str {
        &self.language_code
    }

    /// Sends the selected session options without capturing or sending audio.
    /// An authentication, configuration, or service error is returned as a typed result.
    pub async fn verify_connection(&self) -> Result<(), CloudSpeechError> {
        time::timeout(OPEN_TIMEOUT, async {
            let (mut response, _cancel) = self.call(stream::iter([self.session_options()])).await?;
            while let Some(message) = response.message().await.map_err(|s| classify(s.code()))? {
                check_status(&message)?;
            }
            Ok(())
        })
        .await
        .map_err(|_| CloudSpeechError::TimedOut)?
    }

    fn session_options(&self) -> StreamingRequest {
        StreamingRequest::configure(&self.model, &self.language_code)
    }

    fn authorization(&self) -> Result<MetadataValue<Ascii>, CloudSpeechError> {
        let header = Zeroizing::new(format!("Api-Key {}", self.api_key.as_str()));
        let mut authorization: MetadataValue<Ascii> = header
            .as_str()
            .parse()
            .map_err(|_| CloudSpeechError::Authentication)?;
        authorization.set_sensitive(true);
        Ok(authorization)
    }

    async fn call(
        &self,
        requests: impl Stream<Item = StreamingRequest> + Send + 'static,
    ) -> Result<(Streaming<StreamingResponse>, CancelRpc), CloudSpeechError> {
        let mut request = Request::new(requests);
        request
            .metadata_mut()
            .insert("authorization", self.authorization()?);
        let cancel = CancelRpc(Some(request.cancellation_handle()));
        let stream = time::timeout(OPEN_TIMEOUT, async {
            let endpoint = Endpoint::from_static(self.endpoint())
                .connect_timeout(OPEN_TIMEOUT)
                .tls_config(ClientTlsConfig::new().with_native_roots())
                .map_err(|_| CloudSpeechError::Unavailable)?;
            let channel: Channel = endpoint
                .connect()
                .await
                .map_err(|_| CloudSpeechError::Unavailable)?;
            let mut client = Grpc::new(channel)
                .max_encoding_message_size(CHUNK_BYTES + 256)
                .max_decoding_message_size(128 * 1024);
            client
                .ready()
                .await
                .map_err(|_| CloudSpeechError::Unavailable)?;
            // No redirect resolver, credential discovery, or retry middleware is used.
            let path = wire::RECOGNIZE_STREAMING
                .parse()
                .expect("the documented SpeechKit gRPC service path is valid");
            let response = client
                .streaming(request, path, ProstCodec::default())
                .await
                .map_err(|status| classify(status.code()))?;
            Ok::<_, CloudSpeechError>(response.into_inner())
        })
        .await
        .map_err(|_| CloudSpeechError::TimedOut)??;
        Ok((stream, cancel))
    }

    async fn run(
        &self,
        source: StreamingSpeechSource,
        io: StreamingSpeechIo,
    ) -> Result<(), SttError> {
        let (mut input, output) = io.split();
        let mut next_sequence = 0;
        let mut normalizer = AudioNormalizer::new();
        while let Some((origin, first_pcm)) = next_audio(&mut input, &mut normalizer).await? {
            let mut results = Results::new(source, origin);
            let end = self
                .run_connection(
                    first_pcm,
                    &mut normalizer,
                    &mut input,
                    &output,
                    &mut results,
                    &mut next_sequence,
                )
                .await;
            if let Some(retraction) = results.retract() {
                output.publish(retraction).await?;
            }
            match end? {
                ConnectionEnd::SourceEnded => return Ok(()),
                ConnectionEnd::Discontinuity => normalizer.reset(),
                ConnectionEnd::Rotate => {}
            }
        }
        Ok(())
    }

    async fn run_connection(
        &self,
        first_pcm: Vec<u8>,
        normalizer: &mut AudioNormalizer,
        input: &mut mpsc::Receiver<StreamingSpeechInput>,
        output: &StreamingSpeechOutput,
        results: &mut Results,
        next_sequence: &mut u64,
    ) -> Result<ConnectionEnd, SttError> {
        if output.is_cancelled() {
            return Err(SttError::Cancelled);
        }
        let (send, receive) = mpsc::channel(2);
        let sent_samples = Arc::new(AtomicU64::new(0));
        let sender = send_audio(send, first_pcm, normalizer, input, output);
        let receiver = async {
            let requests = stream_requests(
                self.session_options(),
                receive,
                sent_samples.clone(),
                output.cancellation_check(),
            );
            let (mut response, _cancel) = self.call(requests).await?;
            loop {
                let message = time::timeout(RESPONSE_TIMEOUT, response.message())
                    .await
                    .map_err(|_| CloudSpeechError::TimedOut)?
                    .map_err(|status| classify(status.code()))?;
                let Some(message) = message else {
                    return Ok::<(), SttError>(());
                };
                check_status(&message)?;
                let samples = sent_samples.load(Ordering::Acquire);
                for event in results.receive(message, samples, next_sequence)? {
                    output.publish(event).await?;
                }
            }
        };
        tokio::pin!(sender, receiver);
        tokio::select! {
            biased;
            sent = &mut sender => {
                let end = sent?;
                time::timeout(DRAIN_TIMEOUT, &mut receiver)
                    .await
                    .map_err(|_| CloudSpeechError::TimedOut)??;
                Ok(end)
            }
            received = &mut receiver => {
                received?;
                Err(CloudSpeechError::Disconnected.into())
            }
        }
    }
}

impl StreamingSpeechTranscribing for YandexSpeechKitRecognizer {
    fn open(&self, source: StreamingSpeechSource, io: StreamingSpeechIo) -> SpeechStreamFuture<'_> {
        Box::pin(self.run(source, io))
    }
}

fn valid_language_code(code: &str) -> bool {
    code == "auto"
        || code.split_once('-').is_some_and(|(language, region)| {
            (2..=3).contains(&language.len())
                && language.bytes().all(|byte| byte.is_ascii_alphabetic())
                && region.len() == 2
                && region.bytes().all(|byte| byte.is_ascii_alphabetic())
        })
}

fn check_status(response: &StreamingResponse) -> Result<(), CloudSpeechError> {
    if let Some(Event::Status(status)) = &response.event {
        match status.code_type {
            wire::STATUS_WORKING | wire::STATUS_CLOSED => {}
            // The provider uses WARNING for fallback or invalid realtime pacing.
            wire::STATUS_WARNING => return Err(CloudSpeechError::Rejected),
            _ => return Err(CloudSpeechError::Protocol),
        }
    }
    Ok(())
}

fn classify(code: Code) -> CloudSpeechError {
    match code {
        Code::PermissionDenied | Code::Unauthenticated => CloudSpeechError::Authentication,
        Code::ResourceExhausted => CloudSpeechError::RateLimited,
        Code::InvalidArgument | Code::FailedPrecondition | Code::NotFound | Code::OutOfRange => {
            CloudSpeechError::Rejected
        }
        Code::Unavailable | Code::Internal => CloudSpeechError::Unavailable,
        Code::DeadlineExceeded => CloudSpeechError::TimedOut,
        Code::Cancelled => CloudSpeechError::Disconnected,
        _ => CloudSpeechError::Protocol,
    }
}

// Tonic wakes its outgoing encoder and resets the HTTP/2 stream when this
// guard drops, including while the client still waits for response headers.
struct CancelRpc(Option<CancellationHandle>);

impl Drop for CancelRpc {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.cancel();
        }
    }
}

fn stream_requests(
    options: StreamingRequest,
    receive: mpsc::Receiver<Vec<u8>>,
    sent_samples: Arc<AtomicU64>,
    cancelled: impl Fn() -> bool + Send + 'static,
) -> impl Stream<Item = StreamingRequest> + Send + 'static {
    stream::unfold(
        (Some(options), receive, sent_samples, cancelled),
        |(options, mut receive, sent_samples, cancelled)| async move {
            if cancelled() {
                return None;
            }
            if let Some(options) = options {
                return Some((options, (None, receive, sent_samples, cancelled)));
            }
            let pcm = receive.recv().await?;
            if cancelled() {
                return None;
            }
            sent_samples.fetch_add((pcm.len() / 2) as u64, Ordering::Release);
            Some((
                StreamingRequest::audio(pcm),
                (None, receive, sent_samples, cancelled),
            ))
        },
    )
}

#[derive(Debug, PartialEq, Eq)]
enum ConnectionEnd {
    SourceEnded,
    Discontinuity,
    Rotate,
}

async fn next_audio(
    input: &mut mpsc::Receiver<StreamingSpeechInput>,
    normalizer: &mut AudioNormalizer,
) -> Result<Option<(f64, Vec<u8>)>, CloudSpeechError> {
    while let Some(event) = input.recv().await {
        match event {
            StreamingSpeechInput::Audio(frame) => {
                let bytes = pcm(normalizer, &frame)?;
                if !bytes.is_empty() {
                    return Ok(Some((frame.timestamp, bytes)));
                }
            }
            StreamingSpeechInput::Discontinuity(_) => normalizer.reset(),
            StreamingSpeechInput::Finalize => {}
        }
    }
    Ok(None)
}

fn pcm(
    normalizer: &mut AudioNormalizer,
    frame: &CapturedAudio,
) -> Result<Vec<u8>, CloudSpeechError> {
    if !frame.timestamp.is_finite() {
        return Err(CloudSpeechError::InvalidAudio);
    }
    let samples = normalizer
        .convert_into_scratch(frame)
        .map_err(|_| CloudSpeechError::InvalidAudio)?;
    if samples.len() > MAX_FRAME_SAMPLES {
        return Err(CloudSpeechError::InvalidAudio);
    }
    let mut bytes = Vec::with_capacity(samples.len() * 2);
    for &sample in samples {
        let clean = if sample.is_finite() { sample } else { 0.0 };
        let pcm = (clean.clamp(-1.0, 1.0) * 32_768.0).round() as i16;
        bytes.extend_from_slice(&pcm.to_le_bytes());
    }
    Ok(bytes)
}

async fn send_audio(
    send: mpsc::Sender<Vec<u8>>,
    first_pcm: Vec<u8>,
    normalizer: &mut AudioNormalizer,
    input: &mut mpsc::Receiver<StreamingSpeechInput>,
    output: &StreamingSpeechOutput,
) -> Result<ConnectionEnd, SttError> {
    let mut chunk = Vec::with_capacity(CHUNK_BYTES);
    let mut total = first_pcm.len();
    append_audio(&send, output, &mut chunk, &first_pcm).await?;
    let end = loop {
        match time::timeout(IDLE_TIMEOUT, input.recv()).await {
            Ok(Some(StreamingSpeechInput::Audio(frame))) => {
                let bytes = pcm(normalizer, &frame)?;
                total += bytes.len();
                append_audio(&send, output, &mut chunk, &bytes).await?;
                if total >= ROTATE_BYTES {
                    break ConnectionEnd::Rotate;
                }
            }
            Ok(Some(StreamingSpeechInput::Finalize)) => {
                // The configured server end-of-utterance detector does not admit forced EOU.
                // Flush captured PCM immediately so the normal endpoint can finalize it.
                flush_audio(&send, output, &mut chunk).await?;
            }
            Ok(Some(StreamingSpeechInput::Discontinuity(_))) => {
                break ConnectionEnd::Discontinuity;
            }
            Ok(None) => break ConnectionEnd::SourceEnded,
            Err(_) => break ConnectionEnd::Rotate,
        }
    };
    flush_audio(&send, output, &mut chunk).await?;
    // Dropping the sender half-closes gRPC so SpeechKit can emit its last final.
    Ok(end)
}

async fn append_audio(
    send: &mpsc::Sender<Vec<u8>>,
    output: &StreamingSpeechOutput,
    chunk: &mut Vec<u8>,
    mut pcm: &[u8],
) -> Result<(), SttError> {
    while !pcm.is_empty() {
        let count = (CHUNK_BYTES - chunk.len()).min(pcm.len());
        chunk.extend_from_slice(&pcm[..count]);
        pcm = &pcm[count..];
        if chunk.len() == CHUNK_BYTES {
            flush_audio(send, output, chunk).await?;
        }
    }
    Ok(())
}

async fn flush_audio(
    send: &mpsc::Sender<Vec<u8>>,
    output: &StreamingSpeechOutput,
    chunk: &mut Vec<u8>,
) -> Result<(), SttError> {
    if chunk.is_empty() {
        return Ok(());
    }
    if output.is_cancelled() {
        return Err(SttError::Cancelled);
    }
    let permit = time::timeout(SEND_TIMEOUT, send.reserve())
        .await
        .map_err(|_| CloudSpeechError::TimedOut)?
        .map_err(|_| CloudSpeechError::Disconnected)?;
    if output.is_cancelled() {
        return Err(SttError::Cancelled);
    }
    permit.send(std::mem::replace(chunk, Vec::with_capacity(CHUNK_BYTES)));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;
    use prost::Message;
    use std::sync::atomic::AtomicBool;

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
        let requests = stream_requests(settings, receive, sent_samples.clone(), || false);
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
}
