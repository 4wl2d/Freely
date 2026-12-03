//! File transcription sent in completed speech windows. This adapter never
//! publishes a live partial transcript or switches to another recipient.

use freely_audio::{
    SpeechStreamFuture, SpeechWindow, StreamingSpeechIo, StreamingSpeechOutput,
    StreamingSpeechSource, StreamingSpeechTranscribing,
};
use freely_core::{SegmentId, TranscriptEvent, TranscriptFinality, TranscriptSegment};
use freely_stt::{CloudSpeechError, SttError};
use futures_util::{stream, Stream};
use reqwest::{
    header::{HeaderValue, ACCEPT, AUTHORIZATION},
    multipart::{Form, Part},
    Body, Client, Response,
};
use serde::Deserialize;
use std::{
    future::{poll_fn, Future},
    io,
    task::Poll,
    time::Duration,
};
use tokio::sync::mpsc;
use url::{Host, Url};

mod azure;
pub use azure::{
    azure_fast_endpoint, AZURE_FAST_TRANSCRIPTION_PROFILE_ID, AZURE_FAST_TRANSCRIPTION_REGIONS,
};

#[cfg(test)]
mod tests;
mod utterance;
use utterance::Utterance;

pub const GROQ_ENDPOINT: &str = "https://api.groq.com/openai/v1/audio/transcriptions";
pub const GROQ_DEFAULT_MODEL_ID: &str = "whisper-large-v3-turbo";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(25);
const MAX_RESPONSE_BYTES: usize = 128 * 1024;
const MAX_TRANSCRIPT_BYTES: usize = 64 * 1024;
const UPLOAD_CHUNK_BYTES: usize = 16 * 1024;
const TIMESTAMP_ROUNDING_SECS: f64 = 0.050;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChunkedSpeechProfile {
    Groq,
    OpenAiCompatible,
    AzureFast,
}

impl ChunkedSpeechProfile {
    pub fn timing(self) -> ChunkedSpeechTiming {
        ChunkedSpeechTiming {
            quiet_period: Duration::from_secs_f64(
                SpeechWindow::ENDING_SILENCE_SAMPLES as f64 / SpeechWindow::SAMPLE_RATE,
            ),
            max_utterance: Duration::from_secs_f64(
                SpeechWindow::MAXIMUM_SAMPLES as f64 / SpeechWindow::SAMPLE_RATE,
            ),
            request_timeout: REQUEST_TIMEOUT,
            time_origin: match self {
                Self::Groq | Self::AzureFast => ChunkedSpeechTimeOrigin::ProviderSegments,
                Self::OpenAiCompatible => ChunkedSpeechTimeOrigin::CaptureWindow,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChunkedSpeechTimeOrigin {
    /// The envelope of relative segment timestamps reported by the provider.
    ProviderSegments,
    /// The interval of the uploaded audio window.
    CaptureWindow,
}

/// Describes capture time and result delay separately from realtime STT.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChunkedSpeechTiming {
    /// Silence threshold, evaluated at 20 ms capture boundaries.
    pub quiet_period: Duration,
    pub max_utterance: Duration,
    /// Network budget for a request after its capture window closes.
    pub request_timeout: Duration,
    pub time_origin: ChunkedSpeechTimeOrigin,
}

pub struct ChunkedSpeechRecognizer {
    profile: ChunkedSpeechProfile,
    endpoint: Url,
    model_id: String,
    language: Option<String>,
    authorization: Option<HeaderValue>,
    client: Client,
    #[cfg(test)]
    endpoint_override: Option<Url>,
}

impl ChunkedSpeechRecognizer {
    pub fn groq(
        model_id: String,
        language: Option<String>,
        api_key: &str,
    ) -> Result<Self, CloudSpeechError> {
        let endpoint = Url::parse(GROQ_ENDPOINT).map_err(|_| CloudSpeechError::Configuration)?;
        Self::new(
            ChunkedSpeechProfile::Groq,
            endpoint,
            model_id,
            language,
            Some(api_key),
        )
    }

    /// Accepts the full, explicitly chosen transcription URL, including its
    /// `/audio/transcriptions` path. Only loopback allows plain HTTP.
    pub fn openai_compatible(
        endpoint: &str,
        model_id: String,
        language: Option<String>,
        api_key: Option<&str>,
    ) -> Result<Self, CloudSpeechError> {
        let endpoint = compatible_endpoint(endpoint).ok_or(CloudSpeechError::Configuration)?;
        Self::new(
            ChunkedSpeechProfile::OpenAiCompatible,
            endpoint,
            model_id,
            language,
            api_key,
        )
    }

    fn new(
        profile: ChunkedSpeechProfile,
        endpoint: Url,
        model_id: String,
        language: Option<String>,
        api_key: Option<&str>,
    ) -> Result<Self, CloudSpeechError> {
        if model_id.is_empty()
            || model_id.len() > 256
            || model_id.trim() != model_id
            || model_id.chars().any(char::is_control)
            || match profile {
                ChunkedSpeechProfile::AzureFast => {
                    !language.as_deref().is_some_and(azure::valid_locale)
                }
                _ => language.as_ref().is_some_and(|code| {
                    code.len() != 2 || !code.bytes().all(|byte| byte.is_ascii_lowercase())
                }),
            }
        {
            return Err(CloudSpeechError::Configuration);
        }
        let authorization = match profile {
            ChunkedSpeechProfile::AzureFast => Some(azure::resource_key(
                api_key.ok_or(CloudSpeechError::Authentication)?,
            )?),
            _ => api_key.map(bearer).transpose()?,
        };
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .pool_max_idle_per_host(1)
            .build()
            .map_err(request_error)?;
        Ok(Self {
            profile,
            endpoint,
            model_id,
            language,
            authorization,
            client,
            #[cfg(test)]
            endpoint_override: None,
        })
    }

    pub const fn profile(&self) -> ChunkedSpeechProfile {
        self.profile
    }

    pub fn endpoint(&self) -> &str {
        self.endpoint.as_str()
    }

    pub fn model_id(&self) -> &str {
        &self.model_id
    }

    pub fn language(&self) -> Option<&str> {
        self.language.as_deref()
    }

    pub fn timing(&self) -> ChunkedSpeechTiming {
        self.profile.timing()
    }

    /// Sends one half-second of generated silence through the exact transcription
    /// operation. Call only after approval of the recipient and potential charge.
    pub async fn verify_with_synthetic_audio(&self) -> Result<(), CloudSpeechError> {
        let wave = utterance::synthetic_probe_wave();
        self.submit(wave, 0.5, None).await.map(|_| ())
    }

    async fn submit(
        &self,
        audio: Vec<u8>,
        duration: f64,
        output: Option<&StreamingSpeechOutput>,
    ) -> Result<Option<(String, f64, f64)>, CloudSpeechError> {
        let file = match output {
            Some(output) => {
                let len = audio.len() as u64;
                let body = Body::wrap_stream(wav_chunks(audio, output.cancellation_check()));
                Part::stream_with_length(body, len)
            }
            None => Part::bytes(audio),
        }
        .file_name("utterance.wav")
        .mime_str("audio/wav")
        .map_err(|_| CloudSpeechError::Configuration)?;
        let form = match self.profile {
            ChunkedSpeechProfile::AzureFast => azure::multipart(
                file,
                self.language
                    .as_deref()
                    .ok_or(CloudSpeechError::Configuration)?,
            ),
            ChunkedSpeechProfile::Groq => self.openai_multipart(file, "verbose_json"),
            ChunkedSpeechProfile::OpenAiCompatible => self.openai_multipart(file, "json"),
        };
        let request = self
            .client
            .post(self.request_endpoint().clone())
            .header(ACCEPT, "application/json");
        let response = self
            .authenticate(request)
            .multipart(form)
            .send()
            .await
            .map_err(request_error)?;
        if !response.status().is_success() {
            return Err(status_error(response.status().as_u16()));
        }
        let body = bounded_response(response).await?;
        if self.profile == ChunkedSpeechProfile::AzureFast {
            return azure::decode(&body, duration);
        }
        let result: Transcription =
            serde_json::from_slice(&body).map_err(|_| CloudSpeechError::Protocol)?;
        let text = result.text.trim();
        if text.is_empty() {
            return Ok(None);
        }
        if text.len() > MAX_TRANSCRIPT_BYTES {
            return Err(CloudSpeechError::Protocol);
        }
        let (start, end) = if self.profile == ChunkedSpeechProfile::Groq {
            provider_bounds(result.segments, duration)?
        } else {
            (0.0, duration)
        };
        Ok(Some((text.to_owned(), start, end)))
    }

    fn openai_multipart(&self, file: Part, format: &'static str) -> Form {
        let mut form = Form::new()
            .part("file", file)
            .text("model", self.model_id.clone())
            .text("response_format", format);
        if let Some(language) = &self.language {
            form = form.text("language", language.clone());
        }
        form
    }

    fn request_endpoint(&self) -> &Url {
        #[cfg(test)]
        if let Some(endpoint) = &self.endpoint_override {
            return endpoint;
        }
        &self.endpoint
    }

    fn authenticate(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let Some(value) = &self.authorization else {
            return request;
        };
        let name = match self.profile {
            ChunkedSpeechProfile::AzureFast => azure::RESOURCE_KEY_HEADER,
            _ => AUTHORIZATION,
        };
        request.header(name, value.clone())
    }

    async fn consume(
        &self,
        source: StreamingSpeechSource,
        mut ready: mpsc::Receiver<Utterance>,
        output: &StreamingSpeechOutput,
    ) -> Result<(), SttError> {
        let mut sequence = 0u64;
        while let Some(chunk) = ready.recv().await {
            let start_time = chunk.start_seconds;
            let request = self.submit(chunk.wave, chunk.duration_seconds, Some(output));
            tokio::pin!(request);
            let result = poll_fn(|cx| {
                if output.is_cancelled() {
                    Poll::Ready(Err(SttError::Cancelled))
                } else {
                    request.as_mut().poll(cx).map_err(SttError::from)
                }
            })
            .await?;
            let Some((text, start, end)) = result else {
                continue;
            };
            let segment = TranscriptSegment {
                id: SegmentId::new(),
                source: source.source,
                stream_epoch: source.stream_epoch,
                sequence,
                start_time: start_time + start,
                end_time: start_time + end,
                text,
                confidence: None,
                finality: TranscriptFinality::Final,
                revision: 1,
            };
            sequence = sequence.checked_add(1).ok_or(CloudSpeechError::Protocol)?;
            output.publish(TranscriptEvent::Finalize(segment)).await?;
        }
        Ok(())
    }
}

impl StreamingSpeechTranscribing for ChunkedSpeechRecognizer {
    fn open(&self, source: StreamingSpeechSource, io: StreamingSpeechIo) -> SpeechStreamFuture<'_> {
        Box::pin(async move {
            let (input, output) = io.split();
            // One submitted chunk and one queue slot. The collector can wait
            // with one completed chunk when the network is slower than capture.
            let (send, ready) = mpsc::channel(1);
            tokio::try_join!(
                utterance::collect(source, input, &output, send),
                self.consume(source, ready, &output),
            )?;
            Ok(())
        })
    }
}

fn wav_chunks(
    audio: Vec<u8>,
    cancelled: impl Fn() -> bool + Send + 'static,
) -> impl Stream<Item = io::Result<Vec<u8>>> + Send + 'static {
    let mut offset = 0;
    // Reqwest may poll the multipart body independently of the source task.
    stream::iter(std::iter::from_fn(move || {
        if offset == audio.len() {
            return None;
        }
        let end = (offset + UPLOAD_CHUNK_BYTES).min(audio.len());
        let bytes = (!cancelled()).then(|| audio[offset..end].to_vec());
        if let Some(bytes) = bytes.filter(|_| !cancelled()) {
            offset = end;
            return Some(Ok(bytes));
        }
        offset = audio.len();
        Some(Err(io::ErrorKind::Interrupted.into()))
    }))
}

#[cfg(test)]
mod upload_tests {
    use super::*;
    use futures_util::StreamExt;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };

    #[tokio::test]
    async fn wav_upload_aborts_before_yielding_the_next_chunk_after_revocation() {
        let stopped = Arc::new(AtomicBool::new(false));
        let gate = Arc::clone(&stopped);
        let upload = wav_chunks(vec![7; UPLOAD_CHUNK_BYTES + 1], move || {
            gate.load(Ordering::Acquire)
        });
        tokio::pin!(upload);
        assert_eq!(
            upload.next().await.unwrap().unwrap(),
            vec![7; UPLOAD_CHUNK_BYTES]
        );

        stopped.store(true, Ordering::Release);
        let error = upload.next().await.unwrap().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert!(upload.next().await.is_none());
    }

    #[tokio::test]
    async fn an_admitted_wav_upload_yields_exactly_the_declared_bytes() {
        let mut audio = vec![7; UPLOAD_CHUNK_BYTES];
        audio.extend_from_slice(&[8, 9]);
        let chunks = wav_chunks(audio.clone(), || false);
        let received: Vec<_> = chunks.collect().await;
        assert_eq!(
            received
                .into_iter()
                .collect::<io::Result<Vec<_>>>()
                .unwrap()
                .concat(),
            audio
        );
    }
}

fn compatible_endpoint(endpoint: &str) -> Option<Url> {
    if endpoint.trim() != endpoint
        || endpoint.contains(['@', '\\'])
        || endpoint.chars().any(char::is_control)
    {
        return None;
    }
    let mut url = Url::parse(endpoint).ok()?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.path().ends_with("/audio/transcriptions")
    {
        return None;
    }
    match (url.scheme(), url.host()?) {
        ("https", _) => {}
        ("http", Host::Ipv4(ip)) if ip.is_loopback() => {}
        ("http", Host::Ipv6(ip)) if ip.is_loopback() => {}
        ("http", Host::Domain("localhost")) => url.set_host(Some("127.0.0.1")).ok()?,
        _ => return None,
    }
    Some(url)
}

fn bearer(key: &str) -> Result<HeaderValue, CloudSpeechError> {
    if key.is_empty() || key.len() > 4096 || !key.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(CloudSpeechError::Authentication);
    }
    let mut value = HeaderValue::from_str(&format!("Bearer {key}"))
        .map_err(|_| CloudSpeechError::Authentication)?;
    value.set_sensitive(true);
    Ok(value)
}

#[derive(Deserialize)]
struct Transcription {
    text: String,
    #[serde(default)]
    segments: Vec<SegmentTime>,
}

#[derive(Deserialize)]
struct SegmentTime {
    start: f64,
    end: f64,
}

fn provider_bounds(
    segments: impl IntoIterator<Item = SegmentTime>,
    duration: f64,
) -> Result<(f64, f64), CloudSpeechError> {
    let mut segments = segments.into_iter().peekable();
    let start = segments.peek().ok_or(CloudSpeechError::Protocol)?.start;
    let mut previous = start;
    let mut end = start;
    for segment in segments {
        if !segment.start.is_finite()
            || !segment.end.is_finite()
            || segment.start < 0.0
            || segment.start < previous
            || segment.start >= duration
            || segment.end < segment.start
            || segment.end > duration + TIMESTAMP_ROUNDING_SECS
        {
            return Err(CloudSpeechError::Protocol);
        }
        previous = segment.start;
        end = end.max(segment.end);
    }
    let end = end.min(duration);
    if end <= start {
        return Err(CloudSpeechError::Protocol);
    }
    Ok((start, end))
}

async fn bounded_response(mut response: Response) -> Result<Vec<u8>, CloudSpeechError> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
    {
        return Err(CloudSpeechError::Protocol);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(request_error)? {
        if chunk.len() > MAX_RESPONSE_BYTES - body.len() {
            return Err(CloudSpeechError::Protocol);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn request_error(error: reqwest::Error) -> CloudSpeechError {
    if error.is_timeout() {
        CloudSpeechError::TimedOut
    } else if error.is_builder() {
        CloudSpeechError::Configuration
    } else if error.is_connect() {
        CloudSpeechError::Unavailable
    } else {
        CloudSpeechError::Disconnected
    }
}

fn status_error(status: u16) -> CloudSpeechError {
    match status {
        300..=399 => CloudSpeechError::RedirectDenied,
        401 | 403 => CloudSpeechError::Authentication,
        408 | 504 => CloudSpeechError::TimedOut,
        413 => CloudSpeechError::InvalidAudio,
        429 => CloudSpeechError::RateLimited,
        500..=599 => CloudSpeechError::Unavailable,
        _ => CloudSpeechError::Rejected,
    }
}
