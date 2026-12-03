//! Google Cloud Speech-to-Text V2 streaming, pinned to a project and region.

mod protocol;
mod results;

use freely_audio::{
    AudioNormalizer, CapturedAudio, SpeechStreamFuture, StreamingSpeechInput, StreamingSpeechIo,
    StreamingSpeechOutput, StreamingSpeechSource, StreamingSpeechTranscribing,
};
use freely_stt::{CloudSpeechError, SttError};
use futures_util::Stream;
use protocol::{StreamingRequest, StreamingResponse, END_OF_SINGLE_UTTERANCE, SAMPLE_RATE};
use reqwest::StatusCode;
use results::Results;
use serde::Deserialize;
use std::{
    collections::HashMap,
    future::{poll_fn, Future},
    str::FromStr,
    sync::atomic::{AtomicU64, Ordering},
    task::Poll,
    time::Duration,
};
use tokio::{sync::mpsc, sync::Notify, time};
use tonic::{
    client::Grpc,
    transport::{Channel, ClientTlsConfig, Endpoint},
    CancellationHandle, Code, Request, Status,
};
use tonic_prost::ProstCodec;
use zeroize::Zeroizing;

const STREAMING_METHOD: &str = "/google.cloud.speech.v2.Speech/StreamingRecognize";
const CHUNK_BYTES: usize = SAMPLE_RATE as usize / 10 * 2;
const MAX_INPUT_SAMPLES: usize = SAMPLE_RATE as usize;
const MAX_RESPONSE_BYTES: usize = 128 * 1024;
const MAX_LOCATION_BYTES: usize = 1024 * 1024;
const OPEN_TIMEOUT: Duration = Duration::from_secs(8);
const WRITE_TIMEOUT: Duration = Duration::from_secs(4);
const DRAIN_TIMEOUT: Duration = Duration::from_secs(1);
// V2 has a five-minute stream limit. Half-close before that deadline.
const STREAM_DURATION: Duration = Duration::from_secs(4 * 60 + 45);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GoogleSpeechRegion {
    Global,
    Us,
    Eu,
    AsiaSoutheast1,
}

impl GoogleSpeechRegion {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Us => "us",
            Self::Eu => "eu",
            Self::AsiaSoutheast1 => "asia-southeast1",
        }
    }

    pub const fn endpoint(self) -> &'static str {
        match self {
            Self::Global => "https://speech.googleapis.com",
            Self::Us => "https://us-speech.googleapis.com",
            Self::Eu => "https://eu-speech.googleapis.com",
            Self::AsiaSoutheast1 => "https://asia-southeast1-speech.googleapis.com",
        }
    }
}

impl FromStr for GoogleSpeechRegion {
    type Err = CloudSpeechError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "global" => Ok(Self::Global),
            "us" => Ok(Self::Us),
            "eu" => Ok(Self::Eu),
            "asia-southeast1" => Ok(Self::AsiaSoutheast1),
            _ => Err(CloudSpeechError::Configuration),
        }
    }
}

pub struct GoogleSpeechRecognizer {
    region: GoogleSpeechRegion,
    project: String,
    model: String,
    language: String,
    access_token: Zeroizing<String>,
}

impl GoogleSpeechRecognizer {
    /// Configures an exact regional route without opening a connection.
    ///
    /// The supplied OAuth access token must grant the Google Cloud Platform
    /// scope and access to the named project. It is never refreshed or replaced
    /// implicitly. The project also supplies the request quota and billing.
    pub fn new(
        region: GoogleSpeechRegion,
        project: &str,
        model: &str,
        language: &str,
        oauth_access_token: &str,
    ) -> Result<Self, CloudSpeechError> {
        if !valid_project(project) || !valid_model(model) || !valid_language(language) {
            return Err(CloudSpeechError::Configuration);
        }
        if oauth_access_token.is_empty()
            || oauth_access_token.len() > 8192
            || !oauth_access_token.bytes().all(|byte| {
                byte.is_ascii_alphanumeric()
                    || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'+' | b'/' | b'=')
            })
        {
            return Err(CloudSpeechError::Authentication);
        }
        Ok(Self {
            region,
            project: project.to_owned(),
            model: model.to_owned(),
            language: language.to_owned(),
            access_token: Zeroizing::new(oauth_access_token.to_owned()),
        })
    }

    pub const fn region(&self) -> GoogleSpeechRegion {
        self.region
    }

    pub const fn endpoint(&self) -> &'static str {
        self.region.endpoint()
    }

    pub fn project(&self) -> &str {
        &self.project
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn language(&self) -> &str {
        &self.language
    }

    fn location(&self) -> String {
        format!(
            "projects/{}/locations/{}",
            self.project,
            self.region.as_str()
        )
    }

    fn recognizer(&self) -> String {
        format!("{}/recognizers/_", self.location())
    }

    /// Verifies regional catalogue access and the exact language/model pair
    /// without sending audio. Streaming permissions and quota are checked by
    /// Google when the user opens an audio session.
    pub async fn verify_connection(&self) -> Result<(), CloudSpeechError> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .timeout(OPEN_TIMEOUT)
            .build()
            .map_err(|_| CloudSpeechError::Configuration)?;
        let mut response = client
            .get(format!("{}/v2/{}", self.endpoint(), self.location()))
            .bearer_auth(self.access_token.as_str())
            .header("x-goog-user-project", &self.project)
            .send()
            .await
            .map_err(classify_http_error)?;
        if !response.status().is_success() {
            return Err(classify_http_status(response.status()));
        }
        if response
            .content_length()
            .is_some_and(|length| length > MAX_LOCATION_BYTES as u64)
        {
            return Err(CloudSpeechError::Protocol);
        }
        let mut metadata = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(classify_http_error)? {
            if chunk.len() > MAX_LOCATION_BYTES - metadata.len() {
                return Err(CloudSpeechError::Protocol);
            }
            metadata.extend_from_slice(&chunk);
        }
        self.verify_location(&metadata)
    }

    fn verify_location(&self, metadata: &[u8]) -> Result<(), CloudSpeechError> {
        let location: Location =
            serde_json::from_slice(metadata).map_err(|_| CloudSpeechError::Protocol)?;
        if location.location_id != self.region.as_str() {
            return Err(CloudSpeechError::Protocol);
        }
        let metadata = location.metadata.ok_or(CloudSpeechError::Protocol)?;
        if metadata.access_metadata.is_some_and(|access| {
            access.constraint_type == "RESOURCE_LOCATIONS_ORG_POLICY_CREATE_CONSTRAINT"
        }) {
            return Err(CloudSpeechError::Rejected);
        }
        let has_model = metadata.languages.is_some_and(|catalogue| {
            catalogue
                .models
                .get(self.language())
                .is_some_and(|language| language.model_features.contains_key(self.model()))
        });
        if !has_model {
            return Err(CloudSpeechError::Rejected);
        }
        Ok(())
    }

    async fn connect(&self) -> Result<Channel, CloudSpeechError> {
        let endpoint = Endpoint::from_static(self.endpoint())
            .connect_timeout(OPEN_TIMEOUT)
            .tls_config(ClientTlsConfig::new().with_native_roots())
            .map_err(|_| CloudSpeechError::Configuration)?;
        time::timeout(OPEN_TIMEOUT, endpoint.connect())
            .await
            .map_err(|_| CloudSpeechError::TimedOut)?
            .map_err(|_| CloudSpeechError::Unavailable)
    }

    async fn open_responses(
        channel: Channel,
        request: Request<impl Stream<Item = StreamingRequest> + Send + 'static>,
    ) -> Result<tonic::Streaming<StreamingResponse>, CloudSpeechError> {
        let mut grpc = Grpc::new(channel)
            .max_encoding_message_size(16 * 1024)
            .max_decoding_message_size(MAX_RESPONSE_BYTES);
        grpc.ready()
            .await
            .map_err(|_| CloudSpeechError::Unavailable)?;
        let method = STREAMING_METHOD
            .parse()
            .map_err(|_| CloudSpeechError::Configuration)?;
        let codec = ProstCodec::<StreamingRequest, StreamingResponse>::default();
        grpc.streaming(request, method, codec)
            .await
            .map(tonic::Response::into_inner)
            .map_err(redact_status)
    }

    fn authorize<T>(&self, request: &mut Request<T>) -> Result<(), CloudSpeechError> {
        let bearer = Zeroizing::new(format!("Bearer {}", self.access_token.as_str()));
        let mut authorization: tonic::metadata::AsciiMetadataValue = bearer
            .parse()
            .map_err(|_| CloudSpeechError::Authentication)?;
        authorization.set_sensitive(true);
        request
            .metadata_mut()
            .insert("authorization", authorization);
        request.metadata_mut().insert(
            "x-goog-user-project",
            self.project
                .parse()
                .map_err(|_| CloudSpeechError::Configuration)?,
        );
        Ok(())
    }

    async fn run(
        &self,
        source: StreamingSpeechSource,
        io: StreamingSpeechIo,
    ) -> Result<(), SttError> {
        let (mut input, output) = io.split();
        let mut next_sequence = 0;
        loop {
            let mut normalizer = AudioNormalizer::new();
            let Some((origin, audio)) = next_audio(&mut input, &mut normalizer, &output).await?
            else {
                return Ok(());
            };
            let channel = self.connect().await?;
            if output.is_cancelled() {
                return Err(SttError::Cancelled);
            }
            let mut results = Results::new(source, origin);
            let outcome = self
                .drive(
                    channel,
                    audio,
                    normalizer,
                    &mut input,
                    &output,
                    &mut results,
                    &mut next_sequence,
                )
                .await;
            if let Some(retraction) = results.retract() {
                output.publish(retraction).await?;
            }
            if !outcome? {
                return Ok(());
            }
        }
    }

    async fn drive(
        &self,
        channel: Channel,
        first_pcm: Vec<u8>,
        normalizer: AudioNormalizer,
        input: &mut mpsc::Receiver<StreamingSpeechInput>,
        output: &StreamingSpeechOutput,
        results: &mut Results,
        next_sequence: &mut u64,
    ) -> Result<bool, SttError> {
        let (requests, request_stream) = mpsc::channel(2);
        requests
            .try_send(StreamingRequest::configure(
                self.recognizer(),
                self.model.clone(),
                self.language.clone(),
            ))
            .map_err(|_| CloudSpeechError::Disconnected)?;
        let progress = RpcProgress::default();
        let stream = stream_requests(request_stream, output.cancellation_check());
        let mut request = Request::new(stream);
        self.authorize(&mut request)?;
        let cancellation = request.cancellation_handle();
        let send = send_audio(requests, first_pcm, normalizer, input, output, &progress);
        let receive = async {
            let responses = Self::open_responses(channel, request).await?;
            read_results(responses, output, results, next_sequence, &progress).await
        };
        tokio::pin!(send, receive);
        // Reset any unfinished HTTP/2 stream if the source supervisor drops us.
        let _stream = CancelRequestStream(Some(cancellation));
        tokio::select! {
            biased;
            received = &mut receive => {
                if received? {
                    Ok(true)
                } else {
                    Err(CloudSpeechError::Disconnected.into())
                }
            }
            sent = &mut send => {
                let restart = sent?;
                time::timeout(DRAIN_TIMEOUT, &mut receive)
                    .await
                    .map_err(|_| CloudSpeechError::TimedOut)??;
                Ok(restart)
            }
        }
    }
}

fn stream_requests(
    requests: mpsc::Receiver<StreamingRequest>,
    cancelled: impl Fn() -> bool + Send + 'static,
) -> impl Stream<Item = StreamingRequest> + Send + 'static {
    futures_util::stream::unfold(
        (requests, cancelled),
        |(mut requests, cancelled)| async move {
            if cancelled() {
                return None;
            }
            let request = requests.recv().await?;
            if cancelled() {
                return None;
            }
            Some((request, (requests, cancelled)))
        },
    )
}

impl StreamingSpeechTranscribing for GoogleSpeechRecognizer {
    fn open(&self, source: StreamingSpeechSource, io: StreamingSpeechIo) -> SpeechStreamFuture<'_> {
        Box::pin(self.run(source, io))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Location {
    location_id: String,
    metadata: Option<LocationMetadata>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocationMetadata {
    access_metadata: Option<AccessMetadata>,
    languages: Option<LanguageCatalogue>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccessMetadata {
    #[serde(default)]
    constraint_type: String,
}

#[derive(Deserialize)]
struct LanguageCatalogue {
    #[serde(default)]
    models: HashMap<String, LanguageMetadata>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LanguageMetadata {
    #[serde(default)]
    model_features: HashMap<String, serde::de::IgnoredAny>,
}

fn valid_project(project: &str) -> bool {
    if (6..=20).contains(&project.len()) && project.bytes().all(|byte| byte.is_ascii_digit()) {
        return true;
    }
    (6..=30).contains(&project.len())
        && project.as_bytes()[0].is_ascii_lowercase()
        && !project.ends_with('-')
        && project
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn valid_model(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= 128
        && model
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

fn valid_language(language: &str) -> bool {
    if language.len() > 35 {
        return false;
    }
    let mut parts = language.split('-');
    parts.next().is_some_and(|primary| {
        (2..=8).contains(&primary.len()) && primary.bytes().all(|byte| byte.is_ascii_alphabetic())
    }) && parts.all(|part| {
        (1..=8).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_alphanumeric())
    })
}

fn classify_http_error(error: reqwest::Error) -> CloudSpeechError {
    if error.is_timeout() {
        CloudSpeechError::TimedOut
    } else {
        CloudSpeechError::Unavailable
    }
}

fn classify_http_status(status: StatusCode) -> CloudSpeechError {
    match status.as_u16() {
        300..=399 => CloudSpeechError::RedirectDenied,
        401 | 403 => CloudSpeechError::Authentication,
        408 | 504 => CloudSpeechError::TimedOut,
        429 => CloudSpeechError::RateLimited,
        500..=599 => CloudSpeechError::Unavailable,
        _ => CloudSpeechError::Rejected,
    }
}

fn classify_grpc_code(code: Code) -> CloudSpeechError {
    match code {
        Code::Unauthenticated | Code::PermissionDenied => CloudSpeechError::Authentication,
        Code::ResourceExhausted => CloudSpeechError::RateLimited,
        Code::DeadlineExceeded => CloudSpeechError::TimedOut,
        Code::Cancelled => CloudSpeechError::Disconnected,
        Code::Unavailable | Code::Internal | Code::Aborted => CloudSpeechError::Unavailable,
        Code::InvalidArgument
        | Code::NotFound
        | Code::FailedPrecondition
        | Code::OutOfRange
        | Code::Unimplemented => CloudSpeechError::Rejected,
        _ => CloudSpeechError::Protocol,
    }
}

#[derive(Default)]
struct RpcProgress {
    sent_samples: AtomicU64,
    end_of_utterance: Notify,
}

struct CancelRequestStream(Option<CancellationHandle>);

impl Drop for CancelRequestStream {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.cancel();
        }
    }
}

fn normalized_pcm(
    normalizer: &mut AudioNormalizer,
    frame: &CapturedAudio,
) -> Result<Vec<u8>, CloudSpeechError> {
    if !frame.timestamp.is_finite() {
        return Err(CloudSpeechError::InvalidAudio);
    }
    let samples = normalizer
        .convert_into_scratch(frame)
        .map_err(|_| CloudSpeechError::InvalidAudio)?;
    if samples.len() > MAX_INPUT_SAMPLES {
        return Err(CloudSpeechError::InvalidAudio);
    }
    let mut pcm = Vec::with_capacity(samples.len() * 2);
    for sample in samples {
        let sample = if sample.is_finite() { *sample } else { 0.0 };
        let quantized = (sample.clamp(-1.0, 1.0) * 32768.0).round() as i16;
        pcm.extend_from_slice(&quantized.to_le_bytes());
    }
    Ok(pcm)
}

async fn next_audio(
    input: &mut mpsc::Receiver<StreamingSpeechInput>,
    normalizer: &mut AudioNormalizer,
    output: &StreamingSpeechOutput,
) -> Result<Option<(f64, Vec<u8>)>, SttError> {
    while let Some(event) = input.recv().await {
        if output.is_cancelled() {
            return Err(SttError::Cancelled);
        }
        match event {
            StreamingSpeechInput::Audio(frame) => {
                let bytes = normalized_pcm(normalizer, &frame)?;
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

async fn send_audio(
    requests: mpsc::Sender<StreamingRequest>,
    first_pcm: Vec<u8>,
    mut normalizer: AudioNormalizer,
    input: &mut mpsc::Receiver<StreamingSpeechInput>,
    output: &StreamingSpeechOutput,
    progress: &RpcProgress,
) -> Result<bool, SttError> {
    let mut pcm = Vec::with_capacity(CHUNK_BYTES);
    let rollover = time::sleep(STREAM_DURATION);
    tokio::pin!(rollover);
    append_audio(&requests, &mut pcm, &first_pcm, output, progress).await?;
    loop {
        tokio::select! {
            biased;
            _ = progress.end_of_utterance.notified() => {
                // The provider has stopped recognizing the current utterance.
                // Do not send further data to a connection the peer is closing.
                return Ok(true);
            }
            _ = &mut rollover => {
                flush_audio(&requests, &mut pcm, output, progress).await?;
                return Ok(true);
            }
            event = input.recv() => match event {
                Some(StreamingSpeechInput::Audio(frame)) => {
                    let bytes = normalized_pcm(&mut normalizer, &frame)?;
                    append_audio(&requests, &mut pcm, &bytes, output, progress).await?;
                }
                Some(StreamingSpeechInput::Finalize) => {
                    // Google segments speech server-side. Flush the last PCM
                    // immediately without inventing an audio control message.
                    flush_audio(&requests, &mut pcm, output, progress).await?;
                }
                end => {
                    flush_audio(&requests, &mut pcm, output, progress).await?;
                    return Ok(matches!(end, Some(StreamingSpeechInput::Discontinuity(_))));
                }
            }
        }
    }
}

async fn append_audio(
    requests: &mpsc::Sender<StreamingRequest>,
    chunk: &mut Vec<u8>,
    mut pcm: &[u8],
    output: &StreamingSpeechOutput,
    progress: &RpcProgress,
) -> Result<(), SttError> {
    while !pcm.is_empty() {
        let amount = (CHUNK_BYTES - chunk.len()).min(pcm.len());
        chunk.extend_from_slice(&pcm[..amount]);
        pcm = &pcm[amount..];
        if chunk.len() == CHUNK_BYTES {
            flush_audio(requests, chunk, output, progress).await?;
        }
    }
    Ok(())
}

async fn flush_audio(
    requests: &mpsc::Sender<StreamingRequest>,
    pcm: &mut Vec<u8>,
    output: &StreamingSpeechOutput,
    progress: &RpcProgress,
) -> Result<(), SttError> {
    if pcm.is_empty() {
        return Ok(());
    }
    let send = requests.reserve();
    tokio::pin!(send);
    let permit = time::timeout(
        WRITE_TIMEOUT,
        poll_fn(|cx| {
            if output.is_cancelled() {
                return Poll::Ready(Err(SttError::Cancelled));
            }
            send.as_mut()
                .poll(cx)
                .map(|result| result.map_err(|_| CloudSpeechError::Disconnected.into()))
        }),
    )
    .await
    .map_err(|_| CloudSpeechError::TimedOut)??;
    if output.is_cancelled() {
        return Err(SttError::Cancelled);
    }
    progress
        .sent_samples
        .fetch_add((pcm.len() / 2) as u64, Ordering::Release);
    permit.send(StreamingRequest::audio(std::mem::replace(
        pcm,
        Vec::with_capacity(CHUNK_BYTES),
    )));
    Ok(())
}

async fn read_results(
    mut responses: tonic::Streaming<StreamingResponse>,
    output: &StreamingSpeechOutput,
    results: &mut Results,
    next_sequence: &mut u64,
    progress: &RpcProgress,
) -> Result<bool, SttError> {
    let mut ended = false;
    while let Some(response) = responses.message().await.map_err(redact_status)? {
        if response.speech_event_type == END_OF_SINGLE_UTTERANCE {
            ended = true;
            progress.end_of_utterance.notify_one();
        }
        let sent = progress.sent_samples.load(Ordering::Acquire) as f64 / SAMPLE_RATE as f64;
        for event in results.receive(response, sent, next_sequence)? {
            output.publish(event).await?;
        }
    }
    Ok(ended)
}

fn redact_status(status: Status) -> CloudSpeechError {
    classify_grpc_code(status.code())
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;
    use std::future::Future;
    use std::sync::{atomic::AtomicBool, Arc};

    #[tokio::test]
    async fn revoked_request_body_drops_pcm_arriving_during_a_pending_read() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let gate = Arc::clone(&cancelled);
        let (send, receive) = mpsc::channel(2);
        let requests = stream_requests(receive, move || gate.load(Ordering::Acquire));
        tokio::pin!(requests);
        let next = requests.next();
        tokio::pin!(next);
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(next.as_mut().poll(&mut cx).is_pending());

        cancelled.store(true, Ordering::Release);
        send.try_send(StreamingRequest::audio(vec![1, 2])).unwrap();
        assert!(next.await.is_none());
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
            classify_grpc_code(Code::ResourceExhausted),
            CloudSpeechError::RateLimited
        );
        assert_eq!(
            classify_http_status(StatusCode::TEMPORARY_REDIRECT),
            CloudSpeechError::RedirectDenied
        );
    }
}
