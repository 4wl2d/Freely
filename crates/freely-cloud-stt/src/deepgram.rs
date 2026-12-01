use freely_audio::{
    AudioNormalizer, CapturedAudio, SpeechStreamFuture, StreamingSpeechInput, StreamingSpeechIo,
    StreamingSpeechOutput, StreamingSpeechSource, StreamingSpeechTranscribing,
};
use freely_stt::{CloudSpeechError, SttError};
use futures_util::{stream::SplitSink, stream::SplitStream, SinkExt, StreamExt};
use std::{
    future::{poll_fn, Future},
    sync::{
        atomic::{AtomicU64, Ordering},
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
        protocol::WebSocketConfig,
        Error as WebSocketError, Message,
    },
    Connector, MaybeTlsStream, WebSocketStream,
};
use url::Url;

mod results;
#[cfg(test)]
mod tests;
use results::Results;

const SAMPLE_RATE: u64 = 16_000;
const OPEN_TIMEOUT: Duration = Duration::from_secs(8);
const WRITE_TIMEOUT: Duration = Duration::from_secs(4);
const KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(3);
const PING_INTERVAL: Duration = Duration::from_secs(10);
const RESET_DRAIN_TIMEOUT: Duration = Duration::from_millis(750);
const MAX_RESULT_BYTES: usize = 128 * 1024;
const MAX_WRITE_BUFFER_BYTES: usize = 256 * 1024;

const FINALIZE: &str = r#"{"type":"Finalize"}"#;
const KEEP_ALIVE: &str = r#"{"type":"KeepAlive"}"#;
const CLOSE_STREAM: &str = r#"{"type":"CloseStream"}"#;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
type SocketWriter = SplitSink<Socket, Message>;
type SocketReader = SplitStream<Socket>;

// Tungstenite's Debug/Trace logging includes peer text, audio and serialized headers.
const _: () = assert!(log::STATIC_MAX_LEVEL as usize <= log::LevelFilter::Info as usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeepgramRegion {
    Global,
    EuropeanUnion,
}

impl DeepgramRegion {
    /// Region-specific origin displayed when requesting consent for these audio sources.
    pub const fn endpoint(self) -> &'static str {
        match self {
            Self::Global => "wss://api.deepgram.com/v1/listen",
            Self::EuropeanUnion => "wss://api.eu.deepgram.com/v1/listen",
        }
    }
}

pub struct DeepgramRecognizer {
    region: DeepgramRegion,
    model_id: String,
    language: String,
    authorization: HeaderValue,
    tls: Arc<rustls::ClientConfig>,
    #[cfg(test)]
    endpoint_override: Option<Url>,
}

impl DeepgramRecognizer {
    /// Builds a pinned recipient. The app authorizes this recipient and its audio sources
    /// before starting a pipeline. Construction never opens a connection.
    pub fn new(
        region: DeepgramRegion,
        model_id: String,
        language: String,
        api_key: &str,
    ) -> Result<Self, CloudSpeechError> {
        if !valid_setting(&model_id, 256) || !valid_setting(&language, 32) {
            return Err(CloudSpeechError::Configuration);
        }
        if api_key.is_empty()
            || api_key.len() > 4096
            || !api_key.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(CloudSpeechError::Authentication);
        }
        let mut authorization = HeaderValue::from_str(&format!("Token {api_key}"))
            .map_err(|_| CloudSpeechError::Authentication)?;
        authorization.set_sensitive(true);
        Ok(Self {
            region,
            model_id,
            language,
            authorization,
            tls: system_tls()?,
            #[cfg(test)]
            endpoint_override: None,
        })
    }

    pub const fn region(&self) -> DeepgramRegion {
        self.region
    }

    pub fn model_id(&self) -> &str {
        &self.model_id
    }

    pub fn language(&self) -> &str {
        &self.language
    }

    /// Checks admission to the configured WebSocket and closes it without sending audio.
    pub async fn verify_connection(&self) -> Result<(), CloudSpeechError> {
        close_probe(self.connect().await?).await
    }

    fn request(&self) -> Result<Request<()>, CloudSpeechError> {
        let mut endpoint =
            Url::parse(self.region.endpoint()).map_err(|_| CloudSpeechError::Configuration)?;
        #[cfg(test)]
        if let Some(local) = &self.endpoint_override {
            endpoint = local.clone();
        }
        endpoint.query_pairs_mut().extend_pairs([
            ("model", self.model_id.as_str()),
            ("language", self.language.as_str()),
            ("encoding", "linear16"),
            ("sample_rate", "16000"),
            ("channels", "1"),
            ("interim_results", "true"),
            ("endpointing", "300"),
            ("punctuate", "true"),
        ]);
        let mut request = endpoint
            .as_str()
            .into_client_request()
            .map_err(|_| CloudSpeechError::Configuration)?;
        request
            .headers_mut()
            .insert(AUTHORIZATION, self.authorization.clone());
        Ok(request)
    }

    async fn connect(&self) -> Result<Socket, CloudSpeechError> {
        let request = self.request()?;
        let config = WebSocketConfig::default()
            .read_buffer_size(16 * 1024)
            .write_buffer_size(0)
            .max_write_buffer_size(MAX_WRITE_BUFFER_BYTES)
            .max_frame_size(Some(MAX_RESULT_BYTES))
            .max_message_size(Some(MAX_RESULT_BYTES));
        let connector = Connector::Rustls(Arc::clone(&self.tls));
        // This upgrade is single-hop. Do not follow redirects or export the request on error.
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
            let Some((origin, first_packet)) = wait_for_audio(&mut input, &mut normalizer).await?
            else {
                return Ok(());
            };
            if output.is_cancelled() {
                return Err(SttError::Cancelled);
            }
            let socket = self.connect().await?;
            let mut results = Results::new(source, origin);
            let reset = run_connection(
                socket,
                first_packet,
                normalizer,
                &mut input,
                &output,
                &mut results,
                &mut next_sequence,
            )
            .await?;
            if let Some(retraction) = results.retract() {
                output.publish(retraction).await?;
            }
            if !reset {
                return Ok(());
            }
        }
    }
}

impl StreamingSpeechTranscribing for DeepgramRecognizer {
    fn open(&self, source: StreamingSpeechSource, io: StreamingSpeechIo) -> SpeechStreamFuture<'_> {
        Box::pin(self.run(source, io))
    }
}

fn valid_setting(value: &str, max_bytes: usize) -> bool {
    !value.is_empty()
        && value.len() <= max_bytes
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

pub(crate) fn system_tls() -> Result<Arc<rustls::ClientConfig>, CloudSpeechError> {
    let mut roots = rustls::RootCertStore::empty();
    let (loaded, _) =
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    if loaded == 0 {
        return Err(CloudSpeechError::Unavailable);
    }
    // Reqwest and GPUI can enable different Rustls providers in the same binary.
    // Select the workspace's AWS-LC implementation explicitly for this connector.
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|_| CloudSpeechError::Configuration)?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(Arc::new(tls))
}

pub(crate) fn classify_socket_error(error: WebSocketError) -> CloudSpeechError {
    match error {
        WebSocketError::Http(response) => match response.status().as_u16() {
            300..=399 => CloudSpeechError::RedirectDenied,
            401 | 403 => CloudSpeechError::Authentication,
            408 => CloudSpeechError::TimedOut,
            429 => CloudSpeechError::RateLimited,
            500..=599 => CloudSpeechError::Unavailable,
            _ => CloudSpeechError::Rejected,
        },
        WebSocketError::Protocol(_) | WebSocketError::Capacity(_) | WebSocketError::Utf8(_) => {
            CloudSpeechError::Protocol
        }
        WebSocketError::Io(ref e) if e.kind() == std::io::ErrorKind::TimedOut => {
            CloudSpeechError::TimedOut
        }
        WebSocketError::Tls(_) => CloudSpeechError::Unavailable,
        _ => CloudSpeechError::Disconnected,
    }
}

pub(crate) async fn close_probe(mut socket: Socket) -> Result<(), CloudSpeechError> {
    time::timeout(WRITE_TIMEOUT, socket.close(None))
        .await
        .map_err(|_| CloudSpeechError::TimedOut)?
        .map_err(classify_socket_error)
}

fn encode_pcm(
    normalizer: &mut AudioNormalizer,
    frame: &CapturedAudio,
) -> Result<Vec<u8>, CloudSpeechError> {
    let samples = normalizer
        .convert_into_scratch(frame)
        .map_err(|_| CloudSpeechError::InvalidAudio)?;
    let mut packet = Vec::with_capacity(samples.len() * 2);
    for &sample in samples {
        let sample = if sample.is_finite() { sample } else { 0.0 };
        let scaled = (sample.clamp(-1.0, 1.0) * 32_768.0).round() as i16;
        packet.extend_from_slice(&scaled.to_le_bytes());
    }
    Ok(packet)
}

async fn wait_for_audio(
    input: &mut mpsc::Receiver<StreamingSpeechInput>,
    normalizer: &mut AudioNormalizer,
) -> Result<Option<(f64, Vec<u8>)>, CloudSpeechError> {
    while let Some(command) = input.recv().await {
        match command {
            StreamingSpeechInput::Audio(frame) => {
                let packet = encode_pcm(normalizer, &frame)?;
                if !packet.is_empty() {
                    return Ok(Some((frame.timestamp.max(0.0), packet)));
                }
            }
            StreamingSpeechInput::Discontinuity(_) => normalizer.reset(),
            StreamingSpeechInput::Finalize => {}
        }
    }
    Ok(None)
}

async fn run_connection(
    socket: Socket,
    first_packet: Vec<u8>,
    normalizer: AudioNormalizer,
    input: &mut mpsc::Receiver<StreamingSpeechInput>,
    output: &StreamingSpeechOutput,
    results: &mut Results,
    next_sequence: &mut u64,
) -> Result<bool, SttError> {
    let (writer, reader) = socket.split();
    let progress = ConnectionProgress::default();
    let send = write_audio(writer, first_packet, normalizer, &progress, input, output);
    let receive = read_results(reader, &progress, output, results, next_sequence);
    tokio::pin!(send, receive);
    tokio::select! {
        biased;
        result = &mut send => {
            let reset = result?;
            // A local capture break closes the prior provider timeline. Drain any old final
            // results within a bounded window before starting the next clean timeline.
            if let Ok(result) = time::timeout(RESET_DRAIN_TIMEOUT, &mut receive).await {
                result?;
            }
            Ok(reset)
        }
        result = &mut receive => {
            result?;
            Err(CloudSpeechError::Disconnected.into())
        }
    }
}

#[derive(Default)]
struct ConnectionProgress {
    sent_samples: AtomicU64,
    pending_ping: AtomicU64,
    acknowledged_ping: AtomicU64,
}

async fn write_audio(
    mut socket: SocketWriter,
    first_packet: Vec<u8>,
    mut normalizer: AudioNormalizer,
    progress: &ConnectionProgress,
    input: &mut mpsc::Receiver<StreamingSpeechInput>,
    output: &StreamingSpeechOutput,
) -> Result<bool, SttError> {
    write_packet(&mut socket, first_packet, progress, output).await?;
    let idle = time::sleep(KEEP_ALIVE_INTERVAL);
    tokio::pin!(idle);
    let mut ping = time::interval_at(time::Instant::now() + PING_INTERVAL, PING_INTERVAL);
    ping.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            command = input.recv() => match command {
                Some(StreamingSpeechInput::Audio(frame)) => {
                    let packet = encode_pcm(&mut normalizer, &frame)?;
                    if !packet.is_empty() {
                        write_packet(&mut socket, packet, progress, output).await?;
                        idle.as_mut().reset(time::Instant::now() + KEEP_ALIVE_INTERVAL);
                    }
                }
                Some(StreamingSpeechInput::Finalize) => {
                    write_message(&mut socket, Message::Text(FINALIZE.into()), output).await?;
                    idle.as_mut().reset(time::Instant::now() + KEEP_ALIVE_INTERVAL);
                }
                event => {
                    write_message(&mut socket, Message::Text(CLOSE_STREAM.into()), output).await?;
                    return Ok(matches!(event, Some(StreamingSpeechInput::Discontinuity(_))));
                }
            },
            () = &mut idle => {
                write_message(&mut socket, Message::Text(KEEP_ALIVE.into()), output).await?;
                idle.as_mut().reset(time::Instant::now() + KEEP_ALIVE_INTERVAL);
            }
            _ = ping.tick() => {
                let pending = progress.pending_ping.load(Ordering::Relaxed);
                if progress.acknowledged_ping.load(Ordering::Acquire) != pending {
                    return Err(CloudSpeechError::TimedOut.into());
                }
                let next = pending.wrapping_add(1);
                progress.pending_ping.store(next, Ordering::Release);
                write_message(&mut socket, Message::Ping(next.to_le_bytes().to_vec().into()), output).await?;
            }
        }
    }
}

async fn write_packet(
    socket: &mut SocketWriter,
    packet: Vec<u8>,
    progress: &ConnectionProgress,
    output: &StreamingSpeechOutput,
) -> Result<(), SttError> {
    progress
        .sent_samples
        .fetch_add((packet.len() / 2) as u64, Ordering::Release);
    write_message(socket, Message::Binary(packet.into()), output).await
}

async fn write_message(
    socket: &mut SocketWriter,
    message: Message,
    output: &StreamingSpeechOutput,
) -> Result<(), SttError> {
    let send = socket.send(message);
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

async fn read_results(
    mut socket: SocketReader,
    progress: &ConnectionProgress,
    output: &StreamingSpeechOutput,
    results: &mut Results,
    next_sequence: &mut u64,
) -> Result<(), SttError> {
    while let Some(message) = socket.next().await {
        match message.map_err(classify_socket_error)? {
            Message::Text(text) => {
                let latest_sent =
                    progress.sent_samples.load(Ordering::Acquire) as f64 / SAMPLE_RATE as f64;
                for event in results.receive(text.as_str(), latest_sent, next_sequence)? {
                    output.publish(event).await?;
                }
            }
            Message::Close(Some(frame)) => {
                let failure = match u16::from(frame.code) {
                    1000 | 1001 => return Ok(()),
                    1008 if frame.reason.as_str().starts_with("DATA-0000") => {
                        CloudSpeechError::InvalidAudio
                    }
                    1008 => CloudSpeechError::Rejected,
                    1011 if frame.reason.as_str().starts_with("NET-000") => {
                        CloudSpeechError::TimedOut
                    }
                    1011..=1014 => CloudSpeechError::Unavailable,
                    _ => CloudSpeechError::Disconnected,
                };
                return Err(failure.into());
            }
            Message::Close(None) => return Ok(()),
            Message::Pong(payload) => {
                let pending = progress.pending_ping.load(Ordering::Acquire);
                if payload.as_ref() == pending.to_le_bytes() {
                    progress.acknowledged_ping.store(pending, Ordering::Release);
                }
            }
            Message::Ping(_) => {}
            Message::Binary(_) | Message::Frame(_) => return Err(CloudSpeechError::Protocol.into()),
        }
    }
    Ok(())
}
