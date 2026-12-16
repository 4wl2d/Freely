//! Google Cloud Speech-to-Text V2 streaming, pinned to a project and region.

mod catalogue;
mod protocol;
mod results;
#[cfg(test)]
mod tests;

use crate::grpc::{classify, stream_requests, AudioUpload, CancelRpc};
use crate::pcm::{PcmPackets, SAMPLE_RATE};

use freely_audio::{
    SpeechStreamFuture, StreamingSpeechInput, StreamingSpeechIo, StreamingSpeechOutput,
    StreamingSpeechSource, StreamingSpeechTranscribing,
};
use freely_stt::{CloudSpeechError, SttError};
use futures_util::Stream;
use protocol::{StreamingRequest, StreamingResponse, END_OF_SINGLE_UTTERANCE};
use results::Results;
use std::{
    str::FromStr,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{sync::mpsc, sync::Notify, time};
use tonic::{
    client::Grpc,
    transport::{Channel, ClientTlsConfig, Endpoint},
    Request, Status,
};
use tonic_prost::ProstCodec;
use zeroize::Zeroizing;

const STREAMING_METHOD: &str = "/google.cloud.speech.v2.Speech/StreamingRecognize";
const MAX_RESPONSE_BYTES: usize = 128 * 1024;
const OPEN_TIMEOUT: Duration = Duration::from_secs(8);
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
    #[cfg(test)]
    endpoint_override: Option<std::net::SocketAddr>,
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
        if oauth_access_token.len() > 8192
            || !crate::http::valid_bearer_token(oauth_access_token.as_bytes())
        {
            return Err(CloudSpeechError::Authentication);
        }
        Ok(Self {
            region,
            project: project.to_owned(),
            model: model.to_owned(),
            language: language.to_owned(),
            access_token: Zeroizing::new(oauth_access_token.to_owned()),
            #[cfg(test)]
            endpoint_override: None,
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

    fn session_options(&self) -> StreamingRequest {
        StreamingRequest::configure(self.recognizer(), self.model.clone(), self.language.clone())
    }

    async fn connect(&self) -> Result<Channel, CloudSpeechError> {
        let endpoint = Endpoint::from_static(self.endpoint())
            .connect_timeout(OPEN_TIMEOUT)
            .tls_config(ClientTlsConfig::new().with_native_roots())
            .map_err(|_| CloudSpeechError::Configuration)?;
        #[cfg(test)]
        let endpoint = crate::test_support::rpc::endpoint(self.endpoint_override, endpoint);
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
            let mut packets = PcmPackets::new(SAMPLE_RATE as usize);
            let Some((origin, audio)) = packets.first_packet(&mut input, &output).await? else {
                return Ok(());
            };
            let mut results = Results::new(source, origin);
            let outcome = self
                .drive(
                    audio,
                    packets,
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
        first_pcm: Vec<u8>,
        packets: PcmPackets,
        input: &mut mpsc::Receiver<StreamingSpeechInput>,
        output: &StreamingSpeechOutput,
        results: &mut Results,
        next_sequence: &mut u64,
    ) -> Result<bool, SttError> {
        let channel = self.connect().await?;
        if output.is_cancelled() {
            return Err(SttError::Cancelled);
        }
        let (requests, request_stream) = mpsc::channel(2);
        let progress = RpcProgress::default();
        let stream = stream_requests(
            self.session_options(),
            StreamingRequest::audio,
            request_stream,
            progress.sent_samples.clone(),
            output.cancellation_check(),
        );
        let mut request = Request::new(stream);
        self.authorize(&mut request)?;
        let cancellation = request.cancellation_handle();
        let upload = AudioUpload::new(requests, output);
        let send = send_audio(upload, first_pcm, packets, input, &progress);
        let receive = async {
            let responses = Self::open_responses(channel, request).await?;
            read_results(responses, output, results, next_sequence, &progress).await
        };
        tokio::pin!(send, receive);
        let _stream = CancelRpc::new(cancellation);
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

impl StreamingSpeechTranscribing for GoogleSpeechRecognizer {
    fn open(&self, source: StreamingSpeechSource, io: StreamingSpeechIo) -> SpeechStreamFuture<'_> {
        Box::pin(self.run(source, io))
    }
}

/// Checks the project ID or number used in a recognizer resource and its
/// billing header. Use the same syntax for the consent preview and connection.
/// Only the provider can confirm that the project exists and grants access.
pub fn valid_project(project: &str) -> bool {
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

#[derive(Default)]
struct RpcProgress {
    sent_samples: Arc<AtomicU64>,
    end_of_utterance: Notify,
}

async fn send_audio(
    mut upload: AudioUpload<'_>,
    mut bytes: Vec<u8>,
    mut packets: PcmPackets,
    input: &mut mpsc::Receiver<StreamingSpeechInput>,
    progress: &RpcProgress,
) -> Result<bool, SttError> {
    let rollover = time::sleep(STREAM_DURATION);
    tokio::pin!(rollover);
    upload.append(&bytes).await?;
    loop {
        tokio::select! {
            biased;
            _ = progress.end_of_utterance.notified() => {
                // The provider has stopped recognizing the current utterance.
                // Do not send further data to a connection the peer is closing.
                return Ok(true);
            }
            _ = &mut rollover => {
                upload.flush().await?;
                return Ok(true);
            }
            event = input.recv() => match event {
                Some(StreamingSpeechInput::Audio(frame)) => {
                    packets.encode_into(&frame, &mut bytes)?;
                    upload.append(&bytes).await?;
                }
                Some(StreamingSpeechInput::Finalize) => {
                    // Google segments speech server-side. Flush the last PCM
                    // immediately without inventing an audio control message.
                    upload.flush().await?;
                }
                end => {
                    upload.flush().await?;
                    return Ok(matches!(end, Some(StreamingSpeechInput::Discontinuity(_))));
                }
            }
        }
    }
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
    classify(status.code())
}
