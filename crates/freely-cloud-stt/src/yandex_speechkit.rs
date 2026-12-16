//! Yandex SpeechKit v3 bidirectional recognition for explicitly selected regional endpoints.

mod results;
#[cfg(test)]
mod tests;
mod wire;

use crate::grpc::{classify, stream_requests, AudioUpload, CancelRpc};
use crate::pcm::{PcmPackets, CHUNK_BYTES, SAMPLE_RATE};
use freely_audio::{
    SpeechStreamFuture, StreamingSpeechInput, StreamingSpeechIo, StreamingSpeechOutput,
    StreamingSpeechSource, StreamingSpeechTranscribing,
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
use tonic::{client::Grpc, Request, Streaming};
use tonic_prost::ProstCodec;
use zeroize::Zeroizing;

use wire::{response::Event, StreamingRequest, StreamingResponse};

// Leave headroom under SpeechKit's 300-second and 10 MB limits for the final capture frame.
const ROTATE_BYTES: usize = 285 * 2 * SAMPLE_RATE as usize;
const OPEN_TIMEOUT: Duration = Duration::from_secs(8);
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
    #[cfg(test)]
    endpoint_override: Option<std::net::SocketAddr>,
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
        if !crate::http::valid_identifier(api_key, 4096) {
            return Err(CloudSpeechError::Authentication);
        }
        Ok(Self {
            region,
            model: model.to_owned(),
            language_code: language_code.to_owned(),
            api_key: Zeroizing::new(api_key.to_owned()),
            #[cfg(test)]
            endpoint_override: None,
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
        let cancel = CancelRpc::new(request.cancellation_handle());
        let stream = time::timeout(OPEN_TIMEOUT, async {
            let endpoint = Endpoint::from_static(self.endpoint())
                .connect_timeout(OPEN_TIMEOUT)
                .tls_config(ClientTlsConfig::new().with_native_roots())
                .map_err(|_| CloudSpeechError::Unavailable)?;
            #[cfg(test)]
            let endpoint = crate::test_support::rpc::endpoint(self.endpoint_override, endpoint);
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
        let mut packets = PcmPackets::new(SAMPLE_RATE as usize);
        while let Some((origin, first_pcm)) = packets.first_packet(&mut input, &output).await? {
            let mut results = Results::new(source, origin);
            let end = self
                .run_connection(
                    first_pcm,
                    &mut packets,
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
                ConnectionEnd::Discontinuity => packets.reset(),
                ConnectionEnd::Rotate => {}
            }
        }
        Ok(())
    }

    async fn run_connection(
        &self,
        first_pcm: Vec<u8>,
        packets: &mut PcmPackets,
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
        let upload = AudioUpload::new(send, output);
        let sender = send_audio(upload, first_pcm, packets, input);
        let receiver = async {
            let requests = stream_requests(
                self.session_options(),
                StreamingRequest::audio,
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

#[derive(Debug, PartialEq, Eq)]
enum ConnectionEnd {
    SourceEnded,
    Discontinuity,
    Rotate,
}

async fn send_audio(
    mut upload: AudioUpload<'_>,
    mut bytes: Vec<u8>,
    packets: &mut PcmPackets,
    input: &mut mpsc::Receiver<StreamingSpeechInput>,
) -> Result<ConnectionEnd, SttError> {
    let mut total = bytes.len();
    upload.append(&bytes).await?;
    let end = loop {
        match time::timeout(IDLE_TIMEOUT, input.recv()).await {
            Ok(Some(StreamingSpeechInput::Audio(frame))) => {
                packets.encode_into(&frame, &mut bytes)?;
                total += bytes.len();
                upload.append(&bytes).await?;
                if total >= ROTATE_BYTES {
                    break ConnectionEnd::Rotate;
                }
            }
            Ok(Some(StreamingSpeechInput::Finalize)) => {
                // The configured server end-of-utterance detector does not admit forced EOU.
                // Flush captured PCM immediately so the normal endpoint can finalize it.
                upload.flush().await?;
            }
            Ok(Some(StreamingSpeechInput::Discontinuity(_))) => {
                break ConnectionEnd::Discontinuity;
            }
            Ok(None) => break ConnectionEnd::SourceEnded,
            Err(_) => break ConnectionEnd::Rotate,
        }
    };
    upload.flush().await?;
    Ok(end)
}
