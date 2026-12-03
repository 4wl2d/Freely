//! Region-bound AWS Transcribe streaming over its authenticated WebSocket.

mod event_stream;
mod results;
mod signing;
#[cfg(test)]
mod tests;

use crate::deepgram::{classify_socket_error, close_probe, system_tls};
use freely_audio::{
    AudioNormalizer, CapturedAudio, SpeechStreamFuture, StreamingSpeechInput, StreamingSpeechIo,
    StreamingSpeechOutput, StreamingSpeechSource, StreamingSpeechTranscribing,
};
use freely_stt::{CloudSpeechError, SttError};
use futures_util::{stream::SplitSink, stream::SplitStream, SinkExt, StreamExt};
use results::Results;
use std::future::{poll_fn, Future};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use std::task::Poll;
use std::time::Duration;
use tokio::{net::TcpStream, sync::mpsc, time};
use tokio_tungstenite::{
    connect_async_tls_with_config,
    tungstenite::{client::IntoClientRequest, http::Request, protocol::WebSocketConfig, Message},
    Connector, MaybeTlsStream, WebSocketStream,
};
use zeroize::Zeroizing;

const SAMPLE_RATE: u32 = 16_000;
const MAX_INPUT_SAMPLES: usize = SAMPLE_RATE as usize;
const CHUNK_BYTES: usize = SAMPLE_RATE as usize / 10 * 2;
const OPEN_TIMEOUT: Duration = Duration::from_secs(8);
const WRITE_TIMEOUT: Duration = Duration::from_secs(4);
const PING_INTERVAL: Duration = Duration::from_secs(10);
const END_DRAIN_TIMEOUT: Duration = Duration::from_secs(1);

/// Standard regional streaming endpoints listed in the AWS General Reference.
pub const AWS_TRANSCRIBE_REGIONS: &[&str] = &[
    "af-south-1",
    "ap-northeast-1",
    "ap-northeast-2",
    "ap-south-1",
    "ap-southeast-1",
    "ap-southeast-2",
    "ap-southeast-5",
    "ap-southeast-7",
    "ca-central-1",
    "eu-central-1",
    "eu-central-2",
    "eu-west-1",
    "eu-west-2",
    "mx-central-1",
    "sa-east-1",
    "us-east-1",
    "us-east-2",
    "us-gov-east-1",
    "us-gov-west-1",
    "us-west-2",
];

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
type SocketWriter = SplitSink<Socket, Message>;
type SocketReader = SplitStream<Socket>;

// Tungstenite's Debug/Trace output includes the signed request target and audio.
const _: () = assert!(log::STATIC_MAX_LEVEL as usize <= log::LevelFilter::Info as usize);

/// Caller-supplied IAM credentials. AWS environment/profile fallback is not used.
pub struct AwsTranscribeCredentials {
    access_key_id: Zeroizing<String>,
    secret_access_key: Zeroizing<String>,
    session_token: Option<Zeroizing<String>>,
}

impl AwsTranscribeCredentials {
    pub fn new(
        access_key_id: &str,
        secret_access_key: &str,
        session_token: Option<&str>,
    ) -> Result<Self, CloudSpeechError> {
        let printable = |value: &str, limit| {
            !value.is_empty()
                && value.len() <= limit
                && value.bytes().all(|byte| byte.is_ascii_graphic())
        };
        if access_key_id.is_empty()
            || access_key_id.len() > 128
            || !access_key_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric())
            || !printable(secret_access_key, 128)
            || session_token.is_some_and(|token| !printable(token, 16 * 1024))
        {
            return Err(CloudSpeechError::Authentication);
        }
        Ok(Self {
            access_key_id: Zeroizing::new(access_key_id.to_owned()),
            secret_access_key: Zeroizing::new(secret_access_key.to_owned()),
            session_token: session_token.map(|value| Zeroizing::new(value.to_owned())),
        })
    }
}

pub struct AwsTranscribeRecognizer {
    region: &'static str,
    host: String,
    endpoint: String,
    language_code: String,
    language_model: Option<String>,
    credentials: AwsTranscribeCredentials,
    tls: Arc<rustls::ClientConfig>,
    #[cfg(test)]
    endpoint_override: Option<url::Url>,
}

impl AwsTranscribeRecognizer {
    /// Pin the AWS Region, language and optional custom language model before consent.
    /// Construction opens no network connection.
    pub fn new(
        region: &str,
        language_code: &str,
        language_model: Option<&str>,
        credentials: AwsTranscribeCredentials,
    ) -> Result<Self, CloudSpeechError> {
        let region = AWS_TRANSCRIBE_REGIONS
            .iter()
            .copied()
            .find(|&valid| valid == region)
            .ok_or(CloudSpeechError::Configuration)?;
        if !valid_language_code(language_code)
            || language_model.is_some_and(|model| {
                model.is_empty()
                    || model.len() > 200
                    || !model.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')
                    })
            })
        {
            return Err(CloudSpeechError::Configuration);
        }
        let host = format!("transcribestreaming.{region}.amazonaws.com:8443");
        Ok(Self {
            endpoint: format!("wss://{host}{}", signing::PATH),
            region,
            host,
            language_code: language_code.to_owned(),
            language_model: language_model.map(str::to_owned),
            credentials,
            tls: system_tls()?,
            #[cfg(test)]
            endpoint_override: None,
        })
    }

    pub const fn region(&self) -> &'static str {
        self.region
    }

    /// Unsigned endpoint for consent and diagnostics. Request signatures never leave the transport.
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub fn language_code(&self) -> &str {
        &self.language_code
    }

    pub fn language_model(&self) -> Option<&str> {
        self.language_model.as_deref()
    }

    /// Checks WebSocket admission and then closes without sending any audio.
    pub async fn verify_connection(&self) -> Result<(), CloudSpeechError> {
        close_probe(self.connect().await?).await
    }

    fn request(&self) -> Result<Request<()>, CloudSpeechError> {
        let signed = signing::presign(
            &self.host,
            self.region,
            &self.language_code,
            self.language_model.as_deref(),
            &self.credentials,
            chrono::Utc::now(),
        );
        #[cfg(test)]
        if let Some(local) = &self.endpoint_override {
            let mut local = local.clone();
            local.set_query(signed.split_once('?').map(|(_, query)| query));
            return local
                .as_str()
                .into_client_request()
                .map_err(|_| CloudSpeechError::Configuration);
        }
        signed
            .as_str()
            .into_client_request()
            .map_err(|_| CloudSpeechError::Configuration)
    }

    async fn connect(&self) -> Result<Socket, CloudSpeechError> {
        let config = WebSocketConfig::default()
            .read_buffer_size(16 * 1024)
            .write_buffer_size(0)
            .max_write_buffer_size(256 * 1024)
            .max_frame_size(Some(event_stream::MAX_FRAME_BYTES))
            .max_message_size(Some(event_stream::MAX_FRAME_BYTES));
        let request = self.request()?;
        let connector = Connector::Rustls(self.tls.clone());
        // This upgrade is single-hop. Errors are mapped before reaching diagnostics.
        let (socket, _) = time::timeout(
            OPEN_TIMEOUT,
            connect_async_tls_with_config(request, Some(config), false, Some(connector)),
        )
        .await
        .map_err(|_| CloudSpeechError::TimedOut)?
        .map_err(classify_socket_error)?;
        Ok(socket)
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
            let Some((origin, first_pcm)) = wait_for_audio(&mut input, &mut normalizer).await?
            else {
                return Ok(());
            };
            if output.is_cancelled() {
                return Err(SttError::Cancelled);
            }
            let socket = self.connect().await?;
            let mut results = Results::new(source, origin);
            let outcome = run_connection(
                socket,
                first_pcm,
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
            // A capture discontinuity starts a fresh timeline with a fresh
            // signed upgrade. It never resends the previous connection's audio.
        }
    }
}

impl StreamingSpeechTranscribing for AwsTranscribeRecognizer {
    fn open(&self, source: StreamingSpeechSource, io: StreamingSpeechIo) -> SpeechStreamFuture<'_> {
        Box::pin(self.run(source, io))
    }
}

fn valid_language_code(language_code: &str) -> bool {
    language_code
        .split_once('-')
        .is_some_and(|(language, region)| {
            (2..=3).contains(&language.len())
                && language.bytes().all(|byte| byte.is_ascii_lowercase())
                && region.len() == 2
                && region.bytes().all(|byte| byte.is_ascii_uppercase())
        })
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
    if samples.len() > MAX_INPUT_SAMPLES {
        return Err(CloudSpeechError::InvalidAudio);
    }
    let mut wire = Vec::with_capacity(samples.len() * 2);
    for &sample in samples {
        let sample = if sample.is_finite() { sample } else { 0.0 };
        let value = (sample.clamp(-1.0, 1.0) * 32_768.0).round() as i16;
        wire.extend_from_slice(&value.to_le_bytes());
    }
    Ok(wire)
}

async fn wait_for_audio(
    input: &mut mpsc::Receiver<StreamingSpeechInput>,
    normalizer: &mut AudioNormalizer,
) -> Result<Option<(f64, Vec<u8>)>, CloudSpeechError> {
    while let Some(event) = input.recv().await {
        match event {
            StreamingSpeechInput::Audio(frame) => {
                let bytes = pcm(normalizer, &frame)?;
                if !bytes.is_empty() {
                    return Ok(Some((frame.timestamp.max(0.0), bytes)));
                }
            }
            StreamingSpeechInput::Discontinuity(_) => normalizer.reset(),
            StreamingSpeechInput::Finalize => {}
        }
    }
    Ok(None)
}

#[derive(Default)]
struct Progress {
    sent_samples: AtomicU64,
    pending_ping: AtomicU64,
    confirmed_ping: AtomicU64,
}

async fn run_connection(
    socket: Socket,
    first_pcm: Vec<u8>,
    normalizer: AudioNormalizer,
    input: &mut mpsc::Receiver<StreamingSpeechInput>,
    output: &StreamingSpeechOutput,
    results: &mut Results,
    next_sequence: &mut u64,
) -> Result<bool, SttError> {
    let (writer, reader) = socket.split();
    let progress = Progress::default();
    let sender = send_audio(writer, first_pcm, normalizer, &progress, input, output);
    let receiver = receive_results(reader, &progress, output, results, next_sequence);
    tokio::pin!(sender, receiver);
    tokio::select! {
        biased;
        sent = &mut sender => {
            let restart = sent?;
            if let Ok(result) = time::timeout(END_DRAIN_TIMEOUT, &mut receiver).await {
                result?;
            }
            Ok(restart)
        }
        received = &mut receiver => {
            received?;
            Err(CloudSpeechError::Disconnected.into())
        }
    }
}

async fn send_audio(
    mut writer: SocketWriter,
    first_pcm: Vec<u8>,
    mut normalizer: AudioNormalizer,
    progress: &Progress,
    input: &mut mpsc::Receiver<StreamingSpeechInput>,
    output: &StreamingSpeechOutput,
) -> Result<bool, SttError> {
    let mut chunk = Vec::with_capacity(CHUNK_BYTES);
    append_audio(&mut writer, &mut chunk, &first_pcm, progress, output).await?;
    let mut ping = time::interval_at(time::Instant::now() + PING_INTERVAL, PING_INTERVAL);
    ping.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            event = input.recv() => match event {
                Some(StreamingSpeechInput::Audio(frame)) => {
                    let bytes = pcm(&mut normalizer, &frame)?;
                    append_audio(&mut writer, &mut chunk, &bytes, progress, output).await?;
                }
                Some(StreamingSpeechInput::Finalize) => {
                    // AWS has no in-stream force-endpoint message. Flush PCM
                    // and keep the stream open for its speech segmentation.
                    flush_audio(&mut writer, &mut chunk, progress, output).await?;
                }
                end => {
                    flush_audio(&mut writer, &mut chunk, progress, output).await?;
                    send_chunk(&mut writer, &[], progress, output).await?;
                    return Ok(matches!(end, Some(StreamingSpeechInput::Discontinuity(_))));
                }
            },
            _ = ping.tick() => {
                let prior = progress.pending_ping.load(Ordering::Relaxed);
                if progress.confirmed_ping.load(Ordering::Acquire) != prior {
                    return Err(CloudSpeechError::TimedOut.into());
                }
                let next = prior.wrapping_add(1);
                progress.pending_ping.store(next, Ordering::Release);
                write_message(&mut writer, Message::Ping(next.to_be_bytes().to_vec().into()), output).await?;
            }
        }
    }
}

async fn append_audio(
    writer: &mut SocketWriter,
    chunk: &mut Vec<u8>,
    mut pcm: &[u8],
    progress: &Progress,
    output: &StreamingSpeechOutput,
) -> Result<(), SttError> {
    while !pcm.is_empty() {
        let count = (CHUNK_BYTES - chunk.len()).min(pcm.len());
        chunk.extend_from_slice(&pcm[..count]);
        pcm = &pcm[count..];
        if chunk.len() == CHUNK_BYTES {
            flush_audio(writer, chunk, progress, output).await?;
        }
    }
    Ok(())
}

async fn flush_audio(
    writer: &mut SocketWriter,
    chunk: &mut Vec<u8>,
    progress: &Progress,
    output: &StreamingSpeechOutput,
) -> Result<(), SttError> {
    if !chunk.is_empty() {
        send_chunk(writer, chunk, progress, output).await?;
        chunk.clear();
    }
    Ok(())
}

async fn send_chunk(
    writer: &mut SocketWriter,
    pcm: &[u8],
    progress: &Progress,
    output: &StreamingSpeechOutput,
) -> Result<(), SttError> {
    let encoded = event_stream::encode_audio(pcm).map_err(|_| CloudSpeechError::InvalidAudio)?;
    progress
        .sent_samples
        .fetch_add((pcm.len() / 2) as u64, Ordering::Release);
    write_message(writer, Message::Binary(encoded.into()), output).await
}

async fn write_message(
    writer: &mut SocketWriter,
    message: Message,
    output: &StreamingSpeechOutput,
) -> Result<(), SttError> {
    let send = writer.send(message);
    tokio::pin!(send);
    let pending = poll_fn(|cx| {
        if output.is_cancelled() {
            return Poll::Ready(Err(SttError::Cancelled));
        }
        send.as_mut()
            .poll(cx)
            .map(|result| result.map_err(|error| classify_socket_error(error).into()))
    });
    time::timeout(WRITE_TIMEOUT, pending)
        .await
        .map_err(|_| CloudSpeechError::TimedOut)?
}

async fn receive_results(
    mut reader: SocketReader,
    progress: &Progress,
    output: &StreamingSpeechOutput,
    results: &mut Results,
    next_sequence: &mut u64,
) -> Result<(), SttError> {
    while let Some(message) = reader.next().await {
        match message.map_err(classify_socket_error)? {
            Message::Binary(frame) => {
                match event_stream::decode(&frame).map_err(|_| CloudSpeechError::Protocol)? {
                    event_stream::Event::Transcript(payload) => {
                        let sent = progress.sent_samples.load(Ordering::Acquire) as f64
                            / SAMPLE_RATE as f64;
                        for event in results.receive(payload, sent, next_sequence)? {
                            output.publish(event).await?;
                        }
                    }
                    event_stream::Event::Exception(error) => {
                        return Err(classify_exception(error).into())
                    }
                }
            }
            Message::Close(Some(frame)) => match u16::from(frame.code) {
                1000 | 1001 => return Ok(()),
                1008 => return Err(CloudSpeechError::Rejected.into()),
                1011..=1014 => return Err(CloudSpeechError::Unavailable.into()),
                _ => return Err(CloudSpeechError::Disconnected.into()),
            },
            Message::Close(None) => return Ok(()),
            Message::Pong(payload) => {
                let pending = progress.pending_ping.load(Ordering::Acquire);
                if payload.as_ref() == pending.to_be_bytes() {
                    progress.confirmed_ping.store(pending, Ordering::Release);
                }
            }
            Message::Ping(_) => {}
            Message::Text(_) | Message::Frame(_) => return Err(CloudSpeechError::Protocol.into()),
        }
    }
    Ok(())
}

fn classify_exception(error: event_stream::Exception) -> CloudSpeechError {
    use event_stream::Exception::*;
    match error {
        Unauthorized => CloudSpeechError::Authentication,
        LimitExceeded => CloudSpeechError::RateLimited,
        InternalFailure | ServiceUnavailable => CloudSpeechError::Unavailable,
        BadRequest | Conflict | Other => CloudSpeechError::Rejected,
    }
}
