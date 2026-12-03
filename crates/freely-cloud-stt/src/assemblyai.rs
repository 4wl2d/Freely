use crate::deepgram::{classify_socket_error, system_tls};
use freely_audio::{
    AudioNormalizer, CapturedAudio, SpeechStreamFuture, StreamingSpeechInput, StreamingSpeechIo,
    StreamingSpeechOutput, StreamingSpeechSource, StreamingSpeechTranscribing,
};
use freely_core::{AudioDiscontinuity, DiscontinuityCause, TranscriptEvent};
use freely_stt::{CloudSpeechError, SttError};
use futures_util::{stream::SplitSink, stream::SplitStream, FutureExt, SinkExt, StreamExt};
use std::{
    future::{poll_fn, Future},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    task::Poll,
    time::Duration,
};
use tokio::{net::TcpStream, sync::mpsc, time};
use tokio_tungstenite::{
    connect_async_tls_with_config,
    tungstenite::{
        client::IntoClientRequest,
        http::{header::AUTHORIZATION, HeaderValue, Request},
        protocol::{CloseFrame, WebSocketConfig},
        Message,
    },
    Connector, MaybeTlsStream, WebSocketStream,
};
use url::Url;

mod results;
#[cfg(test)]
mod tests;
use results::{Results, ServerMessage};

pub const DEFAULT_MODEL_ID: &str = "assemblyai-stt-3-7-realtime";
const AGENT_MODEL_ID: &str = "assemblyai-stt-3-7-realtime-agent";
const API_VERSION: &str = "2025-05-12";
const SAMPLE_RATE: usize = 16_000;
const PACKET_SAMPLES: usize = SAMPLE_RATE / 10;
const MIN_PACKET_SAMPLES: usize = SAMPLE_RATE / 20;
const MAX_MESSAGE_BYTES: usize = 128 * 1024;
const OPEN_TIMEOUT: Duration = Duration::from_secs(8);
const WRITE_TIMEOUT: Duration = Duration::from_secs(4);
const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
const KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(10);
const MIN_ROLLOVER_INTERVAL: Duration = Duration::from_secs(60);
const SESSION_EXPIRED: u16 = 3008;
const SESSION_RATE_LIMIT_REASON: &str = "Unauthorized Connection: Too many concurrent sessions";

const FORCE_ENDPOINT: &str = r#"{"type":"ForceEndpoint"}"#;
const TERMINATE: &str = r#"{"type":"Terminate"}"#;
const KEEP_ALIVE: &str = r#"{"type":"KeepAlive"}"#;
const LANGUAGE_CODES: &[&str] = &[
    "af", "ar", "yue", "ca", "da", "nl", "en", "et", "fi", "fr", "gl", "de", "he", "hi", "it",
    "ja", "ko", "zh", "mr", "no", "nn", "fa", "pt", "ro", "ru", "es", "sv", "tr", "ur", "vi", "xh",
    "zu",
];

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
type SocketWriter = SplitSink<Socket, Message>;
type SocketReader = SplitStream<Socket>;

// Tungstenite's Trace logging includes authorization headers and audio.
const _: () = assert!(log::STATIC_MAX_LEVEL as usize <= log::LevelFilter::Info as usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssemblyAiRegion {
    /// The provider routes this endpoint to a nearby processing region.
    Global,
    UnitedStates,
    EuropeanUnion,
}

impl AssemblyAiRegion {
    /// The exact origin shown before authorizing transmission of a source.
    pub const fn endpoint(self) -> &'static str {
        match self {
            Self::Global => "wss://streaming.assemblyai.com/v3/ws",
            Self::UnitedStates => "wss://streaming.us.assemblyai.com/v3/ws",
            Self::EuropeanUnion => "wss://streaming.eu.assemblyai.com/v3/ws",
        }
    }
}

pub struct AssemblyAiRecognizer {
    region: AssemblyAiRegion,
    model_id: String,
    language_codes: Vec<String>,
    authorization: HeaderValue,
    tls: Arc<rustls::ClientConfig>,
    #[cfg(test)]
    endpoint_override: Option<Url>,
}

impl AssemblyAiRecognizer {
    /// Prepares one explicit recipient. Language codes steer the 3.7 models.
    /// An empty list leaves detection to the selected model.
    pub fn new(
        region: AssemblyAiRegion,
        model_id: String,
        language_codes: Vec<String>,
        api_key: &str,
    ) -> Result<Self, CloudSpeechError> {
        if !opaque(&model_id, 256)
            || language_codes.len() > 10
            || (!language_codes.is_empty()
                && !matches!(model_id.as_str(), DEFAULT_MODEL_ID | AGENT_MODEL_ID))
            || language_codes.iter().enumerate().any(|(index, code)| {
                !LANGUAGE_CODES.contains(&code.as_str()) || language_codes[..index].contains(code)
            })
        {
            return Err(CloudSpeechError::Configuration);
        }
        if !opaque(api_key, 4_096) {
            return Err(CloudSpeechError::Authentication);
        }
        let mut authorization =
            HeaderValue::from_str(api_key).map_err(|_| CloudSpeechError::Authentication)?;
        authorization.set_sensitive(true);
        Ok(Self {
            region,
            model_id,
            language_codes,
            authorization,
            tls: system_tls()?,
            #[cfg(test)]
            endpoint_override: None,
        })
    }

    pub const fn region(&self) -> AssemblyAiRegion {
        self.region
    }

    pub fn model_id(&self) -> &str {
        &self.model_id
    }

    pub fn language_codes(&self) -> &[String] {
        &self.language_codes
    }

    /// Checks admission and effective model without opening a microphone or sending audio.
    pub async fn verify_connection(&self) -> Result<(), CloudSpeechError> {
        let mut socket = self.connect().await?;
        time::timeout(DRAIN_TIMEOUT, async {
            socket
                .send(Message::Text(TERMINATE.into()))
                .await
                .map_err(classify_socket_error)?;
            loop {
                match next_server_message(&mut socket).await? {
                    ServerMessage::Termination {
                        audio_duration_seconds,
                        session_duration_seconds,
                    } if audio_duration_seconds == 0.0
                        && session_duration_seconds.is_finite()
                        && session_duration_seconds >= 0.0 =>
                    {
                        return Ok(());
                    }
                    ServerMessage::Other => {}
                    _ => return Err(CloudSpeechError::Protocol),
                }
            }
        })
        .await
        .map_err(|_| CloudSpeechError::TimedOut)?
    }

    fn request(&self) -> Result<Request<()>, CloudSpeechError> {
        let mut url =
            Url::parse(self.region.endpoint()).map_err(|_| CloudSpeechError::Configuration)?;
        #[cfg(test)]
        if let Some(local) = &self.endpoint_override {
            url = local.clone();
        }
        {
            let mut query = url.query_pairs_mut();
            query.extend_pairs([
                ("sample_rate", "16000"),
                ("encoding", "pcm_s16le"),
                ("speech_model", self.model_id.as_str()),
                // Drop-based cancellation cannot await a remote acknowledgement.
                ("inactivity_timeout", "30"),
            ]);
            if !self.language_codes.is_empty() {
                let language_codes = serde_json::to_string(&self.language_codes)
                    .map_err(|_| CloudSpeechError::Configuration)?;
                query.append_pair("language_codes", &language_codes);
            }
        }
        let mut request = url
            .as_str()
            .into_client_request()
            .map_err(|_| CloudSpeechError::Configuration)?;
        request
            .headers_mut()
            .insert(AUTHORIZATION, self.authorization.clone());
        request
            .headers_mut()
            .insert("assemblyai-version", HeaderValue::from_static(API_VERSION));
        Ok(request)
    }

    async fn connect(&self) -> Result<Socket, CloudSpeechError> {
        let request = self.request()?;
        let config = WebSocketConfig::default()
            .read_buffer_size(16 * 1024)
            .write_buffer_size(0)
            .max_write_buffer_size(256 * 1024)
            .max_frame_size(Some(MAX_MESSAGE_BYTES))
            .max_message_size(Some(MAX_MESSAGE_BYTES));
        let connector = Connector::Rustls(self.tls.clone());
        time::timeout(OPEN_TIMEOUT, async {
            // Never follow a redirect or resend the credential to another host.
            let (mut socket, _) =
                connect_async_tls_with_config(request, Some(config), false, Some(connector))
                    .await
                    .map_err(classify_socket_error)?;
            match next_server_message(&mut socket).await? {
                ServerMessage::Begin {
                    id,
                    expires_at,
                    configuration,
                } if opaque(&id, 256)
                    && expires_at > 0
                    && configuration.model == self.model_id
                    && configuration
                        .api_version
                        .as_deref()
                        .is_none_or(|version| version == API_VERSION) =>
                {
                    Ok(socket)
                }
                _ => Err(CloudSpeechError::Protocol),
            }
        })
        .await
        .map_err(|_| CloudSpeechError::TimedOut)?
    }

    async fn run(
        &self,
        source: StreamingSpeechSource,
        io: StreamingSpeechIo,
    ) -> Result<(), SttError> {
        let (mut input, output) = io.split();
        let mut next_sequence = 0;
        let mut last_rollover: Option<time::Instant> = None;
        let mut expired_boundary: Option<f64> = None;
        while let Some(frame) = first_audio(&mut input).await {
            if !frame.timestamp.is_finite() {
                return Err(CloudSpeechError::InvalidAudio.into());
            }
            if output.is_cancelled() {
                return Err(SttError::Cancelled);
            }
            let origin = frame.timestamp;
            if let Some(boundary) = expired_boundary.take() {
                // Only the next real frame can bound the interval omitted by the rollover.
                output
                    .publish(TranscriptEvent::Gap(AudioDiscontinuity {
                        source: source.source,
                        stream_epoch: source.stream_epoch,
                        start_time: boundary,
                        end_time: origin.max(boundary),
                        cause: DiscontinuityCause::DecodingFailure,
                        lost_duration: None,
                    }))
                    .await?;
            }
            let socket = self.connect().await?;
            let mut results = Results::new(source, origin);
            let outcome = run_connection(
                socket,
                frame,
                &mut input,
                &output,
                &mut results,
                &mut next_sequence,
            )
            .await;
            if let Some(retraction) = results.retract().filter(|_| !output.is_cancelled()) {
                output.publish(retraction).await?;
            }
            match outcome? {
                ConnectionEnd::InputClosed => break,
                ConnectionEnd::CaptureBoundary => {}
                ConnectionEnd::SessionExpired { written_samples } => {
                    let now = time::Instant::now();
                    // A provider that immediately expires a new session must not cause a redial loop.
                    if last_rollover.is_some_and(|last| now - last < MIN_ROLLOVER_INTERVAL) {
                        return Err(CloudSpeechError::Disconnected.into());
                    }
                    last_rollover = Some(now);
                    expired_boundary =
                        Some((origin + written_samples as f64 / SAMPLE_RATE as f64).max(0.0));
                }
            }
        }
        Ok(())
    }
}

impl StreamingSpeechTranscribing for AssemblyAiRecognizer {
    fn open(&self, source: StreamingSpeechSource, io: StreamingSpeechIo) -> SpeechStreamFuture<'_> {
        Box::pin(self.run(source, io))
    }
}

async fn first_audio(input: &mut mpsc::Receiver<StreamingSpeechInput>) -> Option<CapturedAudio> {
    while let Some(command) = input.recv().await {
        match command {
            StreamingSpeechInput::Audio(frame) if !frame.samples.is_empty() => return Some(frame),
            _ => {}
        }
    }
    None
}

fn opaque(value: &str, max_bytes: usize) -> bool {
    !value.is_empty() && value.len() <= max_bytes && value.bytes().all(|b| b.is_ascii_graphic())
}

fn decode(text: &str) -> Result<ServerMessage, CloudSpeechError> {
    serde_json::from_str(text).map_err(|_| CloudSpeechError::Protocol)
}

async fn next_server_message(socket: &mut Socket) -> Result<ServerMessage, CloudSpeechError> {
    while let Some(message) = socket.next().await {
        match message.map_err(classify_socket_error)? {
            Message::Text(text) => match decode(&text)? {
                ServerMessage::Error {
                    error_code,
                    rate_limit_reason,
                } => return Err(server_error(error_code, rate_limit_reason)),
                message => return Ok(message),
            },
            Message::Ping(_) => socket.flush().await.map_err(classify_socket_error)?,
            Message::Pong(_) => {}
            Message::Close(frame) => return Err(close_error(frame)),
            _ => return Err(CloudSpeechError::Protocol),
        }
    }
    Err(CloudSpeechError::Disconnected)
}

fn server_error(code: Option<u16>, rate_limit_reason: bool) -> CloudSpeechError {
    match code {
        Some(1008) if rate_limit_reason => CloudSpeechError::RateLimited,
        Some(401 | 403 | 1008) => CloudSpeechError::Authentication,
        Some(429 | 3009) => CloudSpeechError::RateLimited,
        Some(1011..=1014 | 3005) => CloudSpeechError::Unavailable,
        Some(3007) => CloudSpeechError::InvalidAudio,
        Some(SESSION_EXPIRED) => CloudSpeechError::Disconnected,
        _ => CloudSpeechError::Rejected,
    }
}

fn close_error(frame: Option<CloseFrame>) -> CloudSpeechError {
    frame.map_or(CloudSpeechError::Disconnected, |frame| {
        match u16::from(frame.code) {
            1000..=1001 => CloudSpeechError::Disconnected,
            code => server_error(
                Some(code),
                frame.reason.as_str() == SESSION_RATE_LIMIT_REASON,
            ),
        }
    })
}

#[derive(Default)]
struct Progress {
    sent_samples: AtomicU64,
    written_samples: AtomicU64,
    ping_sent: AtomicU64,
    ping_received: AtomicU64,
    terminating: AtomicBool,
}

enum ConnectionEnd {
    InputClosed,
    CaptureBoundary,
    SessionExpired { written_samples: u64 },
}

enum ReceiveEnd {
    Terminated,
    SessionExpired,
}

async fn run_connection(
    socket: Socket,
    first: CapturedAudio,
    input: &mut mpsc::Receiver<StreamingSpeechInput>,
    output: &StreamingSpeechOutput,
    results: &mut Results,
    next_sequence: &mut u64,
) -> Result<ConnectionEnd, SttError> {
    let (writer, reader) = socket.split();
    let progress = Progress::default();
    let send = AudioWriter {
        socket: writer,
        progress: &progress,
        output,
        pending: Vec::with_capacity(PACKET_SAMPLES),
        finalize_pending: false,
        last_finalized_cursor: 0,
        next_audio_at: time::Instant::now(),
    }
    .run(first, input);
    let receive = read_results(reader, &progress, output, results, next_sequence);
    tokio::pin!(send, receive);
    tokio::select! {
        biased;
        result = &mut send => match result {
            Ok(end) => {
                if let Ok(drained) = time::timeout(DRAIN_TIMEOUT, receive).await {
                    drained?;
                }
                return Ok(end);
            }
            Err(error) => {
                // The server can signal expiry just before a write fails. Check the
                // reader once without delaying unrelated writer failures.
                if !matches!(&error, SttError::CloudSpeech(CloudSpeechError::Disconnected))
                    || output.is_cancelled()
                    || !matches!(receive.as_mut().now_or_never(), Some(Ok(ReceiveEnd::SessionExpired)))
                {
                    return Err(error);
                }
            }
        },
        result = &mut receive => {
            if matches!(result?, ReceiveEnd::Terminated) {
                return send.await;
            }
        }
    }
    // If the input was already retiring this socket, let the next input
    // decide whether to reopen, without reporting a second boundary.
    if progress.terminating.load(Ordering::Acquire) {
        return Ok(ConnectionEnd::CaptureBoundary);
    }
    Ok(ConnectionEnd::SessionExpired {
        written_samples: progress.written_samples.load(Ordering::Acquire),
    })
}

struct AudioWriter<'a> {
    socket: SocketWriter,
    progress: &'a Progress,
    output: &'a StreamingSpeechOutput,
    pending: Vec<i16>,
    finalize_pending: bool,
    last_finalized_cursor: u64,
    next_audio_at: time::Instant,
}

impl AudioWriter<'_> {
    async fn run(
        mut self,
        first: CapturedAudio,
        input: &mut mpsc::Receiver<StreamingSpeechInput>,
    ) -> Result<ConnectionEnd, SttError> {
        let mut normalizer = AudioNormalizer::new();
        self.audio(&mut normalizer, &first).await?;
        let mut keep_alive = time::interval_at(
            time::Instant::now() + KEEP_ALIVE_INTERVAL,
            KEEP_ALIVE_INTERVAL,
        );
        keep_alive.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                command = input.recv() => match command {
                    Some(StreamingSpeechInput::Audio(frame)) => self.audio(&mut normalizer, &frame).await?,
                    Some(StreamingSpeechInput::Finalize) => self.finalize().await?,
                    end => {
                        // No audio crosses a capture boundary and no buffered frame is replayed.
                        // A short tail below the provider's legal chunk size is not padded.
                        let reset = matches!(end, Some(StreamingSpeechInput::Discontinuity(_)));
                        if !reset && self.pending.len() >= MIN_PACKET_SAMPLES {
                            self.flush_audio().await?;
                        }
                        self.progress.terminating.store(true, Ordering::Release);
                        self.write(Message::Text(TERMINATE.into())).await?;
                        return Ok(if reset {
                            ConnectionEnd::CaptureBoundary
                        } else {
                            ConnectionEnd::InputClosed
                        });
                    }
                },
                _ = keep_alive.tick() => {
                    let pending = self.progress.ping_sent.load(Ordering::Relaxed);
                    if self.progress.ping_received.load(Ordering::Acquire) != pending {
                        return Err(CloudSpeechError::TimedOut.into());
                    }
                    let next = pending.wrapping_add(1);
                    self.progress.ping_sent.store(next, Ordering::Release);
                    self.write(Message::Ping(next.to_le_bytes().to_vec().into())).await?;
                    self.write(Message::Text(KEEP_ALIVE.into())).await?;
                }
            }
        }
    }

    async fn audio(
        &mut self,
        normalizer: &mut AudioNormalizer,
        frame: &CapturedAudio,
    ) -> Result<(), SttError> {
        let mut remaining = normalizer
            .convert_into_scratch(frame)
            .map_err(|_| CloudSpeechError::InvalidAudio)?;
        while !remaining.is_empty() {
            let target = if self.finalize_pending {
                MIN_PACKET_SAMPLES
            } else {
                PACKET_SAMPLES
            };
            let take = (target - self.pending.len()).min(remaining.len());
            self.pending.extend(remaining[..take].iter().map(|&sample| {
                let value = if sample.is_finite() { sample } else { 0.0 };
                (value.clamp(-1.0, 1.0) * 32_768.0).round() as i16
            }));
            remaining = &remaining[take..];
            if self.pending.len() == target {
                self.flush_audio().await?;
                if self.finalize_pending {
                    self.finalize().await?;
                }
            }
        }
        Ok(())
    }

    async fn finalize(&mut self) -> Result<(), SttError> {
        if !self.pending.is_empty() && self.pending.len() < MIN_PACKET_SAMPLES {
            self.finalize_pending = true;
            return Ok(());
        }
        if !self.pending.is_empty() {
            self.flush_audio().await?;
        }
        self.finalize_pending = false;
        let cursor = self.progress.sent_samples.load(Ordering::Relaxed);
        if cursor != self.last_finalized_cursor {
            self.write(Message::Text(FORCE_ENDPOINT.into())).await?;
            self.last_finalized_cursor = cursor;
        }
        Ok(())
    }

    async fn flush_audio(&mut self) -> Result<(), SttError> {
        let size = self.pending.len();
        let mut packet = Vec::with_capacity(size * 2);
        for sample in self.pending.drain(..) {
            packet.extend_from_slice(&sample.to_le_bytes());
        }
        time::sleep_until(self.next_audio_at).await;
        if self.output.is_cancelled() {
            return Err(SttError::Cancelled);
        }
        let packet_start = self
            .progress
            .sent_samples
            .fetch_add(size as u64, Ordering::Release);
        self.write(Message::Binary(packet.into())).await?;
        self.progress
            .written_samples
            .store(packet_start + size as u64, Ordering::Release);
        self.next_audio_at =
            time::Instant::now() + Duration::from_secs_f64(size as f64 / SAMPLE_RATE as f64);
        Ok(())
    }

    async fn write(&mut self, message: Message) -> Result<(), SttError> {
        let output = self.output;
        let send = self.socket.send(message);
        tokio::pin!(send);
        let write = poll_fn(|cx| {
            if output.is_cancelled() {
                return Poll::Ready(Err(SttError::Cancelled));
            }
            send.as_mut()
                .poll(cx)
                .map(|result| result.map_err(|error| classify_socket_error(error).into()))
        });
        time::timeout(WRITE_TIMEOUT, write)
            .await
            .map_err(|_| CloudSpeechError::TimedOut)?
    }
}

async fn read_results(
    mut socket: SocketReader,
    progress: &Progress,
    output: &StreamingSpeechOutput,
    results: &mut Results,
    next_sequence: &mut u64,
) -> Result<ReceiveEnd, SttError> {
    while let Some(message) = socket.next().await {
        match message.map_err(classify_socket_error)? {
            Message::Text(text) => match decode(&text)? {
                ServerMessage::Turn(turn) => {
                    let sent_seconds =
                        progress.sent_samples.load(Ordering::Acquire) as f64 / SAMPLE_RATE as f64;
                    for event in results.receive(turn, sent_seconds, next_sequence)? {
                        output.publish(event).await?;
                    }
                }
                ServerMessage::Termination {
                    audio_duration_seconds,
                    session_duration_seconds,
                } if audio_duration_seconds.is_finite()
                    && audio_duration_seconds >= 0.0
                    && session_duration_seconds.is_finite()
                    && session_duration_seconds >= 0.0 =>
                {
                    if progress.terminating.load(Ordering::Acquire) {
                        return Ok(ReceiveEnd::Terminated);
                    }
                    return Err(CloudSpeechError::Disconnected.into());
                }
                ServerMessage::Error {
                    error_code: Some(SESSION_EXPIRED),
                    ..
                } => {
                    return Ok(ReceiveEnd::SessionExpired);
                }
                ServerMessage::Error {
                    error_code,
                    rate_limit_reason,
                } => return Err(server_error(error_code, rate_limit_reason).into()),
                ServerMessage::Other => {}
                _ => return Err(CloudSpeechError::Protocol.into()),
            },
            Message::Pong(payload) => {
                let pending = progress.ping_sent.load(Ordering::Acquire);
                if payload.as_ref() == pending.to_le_bytes() {
                    progress.ping_received.store(pending, Ordering::Release);
                }
            }
            Message::Ping(_) => {}
            Message::Close(Some(frame)) if u16::from(frame.code) == SESSION_EXPIRED => {
                return Ok(ReceiveEnd::SessionExpired);
            }
            Message::Close(frame) => return Err(close_error(frame).into()),
            _ => return Err(CloudSpeechError::Protocol.into()),
        }
    }
    Err(CloudSpeechError::Disconnected.into())
}
