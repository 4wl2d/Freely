use crate::deepgram::{classify_socket_error, close_probe, system_tls};
use base64::{engine::general_purpose::STANDARD, Engine};
use freely_audio::{
    AudioNormalizer, CapturedAudio, SpeechStreamFuture, StreamingSpeechInput, StreamingSpeechIo,
    StreamingSpeechOutput, StreamingSpeechSource, StreamingSpeechTranscribing,
};
use freely_stt::{CloudSpeechError, SttError};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{
    future::{pending, poll_fn, Future},
    sync::Arc,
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
        Message,
    },
    Connector, MaybeTlsStream, WebSocketStream,
};
use url::Url;

mod results;
#[cfg(test)]
mod tests;

use results::Results;

const ENDPOINT: &str = "wss://api.mistral.ai/v1/audio/transcriptions/realtime";
pub const DEFAULT_MODEL_ID: &str = "voxtral-mini-transcribe-realtime-3-0";
const SAMPLE_RATE: usize = 16_000;
const PCM_CHUNK_SAMPLES: usize = SAMPLE_RATE / 10;
const STREAMING_DELAY_MS: u64 = 480;
const OPEN_TIMEOUT: Duration = Duration::from_secs(8);
const WRITE_TIMEOUT: Duration = Duration::from_secs(4);
const FINAL_TIMEOUT: Duration = Duration::from_secs(6);
const PING_INTERVAL: Duration = Duration::from_secs(10);
const MAX_MESSAGE_BYTES: usize = 128 * 1024;
const FLUSH_AUDIO: &str = r#"{"type":"input_audio.flush"}"#;
const END_AUDIO: &str = r#"{"type":"input_audio.end"}"#;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub struct VoxtralRecognizer {
    model: String,
    language: Option<String>,
    authorization: HeaderValue,
    tls: Arc<rustls::ClientConfig>,
    #[cfg(test)]
    endpoint_override: Option<Url>,
}

impl VoxtralRecognizer {
    /// Configures the official Mistral endpoint without opening a connection or sending audio.
    pub fn new(
        model: String,
        language: Option<String>,
        api_key: &str,
    ) -> Result<Self, CloudSpeechError> {
        if !valid_identifier(&model, 256)
            || language.as_ref().is_some_and(|value| {
                value.len() != 2 || !value.bytes().all(|byte| byte.is_ascii_lowercase())
            })
        {
            return Err(CloudSpeechError::Configuration);
        }
        if !valid_identifier(api_key, 4096) {
            return Err(CloudSpeechError::Authentication);
        }
        let mut authorization = HeaderValue::from_str(&format!("Bearer {api_key}"))
            .map_err(|_| CloudSpeechError::Authentication)?;
        authorization.set_sensitive(true);
        Ok(Self {
            model,
            language,
            authorization,
            tls: system_tls()?,
            #[cfg(test)]
            endpoint_override: None,
        })
    }

    pub const fn endpoint(&self) -> &'static str {
        ENDPOINT
    }

    pub fn model_id(&self) -> &str {
        &self.model
    }

    pub fn language(&self) -> Option<&str> {
        self.language.as_deref()
    }

    /// Completes the authenticated setup and then closes without sending audio.
    pub async fn verify_connection(&self) -> Result<(), CloudSpeechError> {
        let socket = self.connect(None).await.map_err(|error| match error {
            SttError::CloudSpeech(error) => error,
            _ => CloudSpeechError::Disconnected,
        })?;
        close_probe(socket).await
    }

    fn request(&self) -> Result<Request<()>, CloudSpeechError> {
        let mut url = Url::parse(ENDPOINT).map_err(|_| CloudSpeechError::Configuration)?;
        #[cfg(test)]
        if let Some(local) = &self.endpoint_override {
            url = local.clone();
        }
        url.query_pairs_mut().append_pair("model", &self.model);
        let mut request = url
            .as_str()
            .into_client_request()
            .map_err(|_| CloudSpeechError::Configuration)?;
        request
            .headers_mut()
            .insert(AUTHORIZATION, self.authorization.clone());
        Ok(request)
    }

    fn session_settings(&self) -> Value {
        let mut session = json!({
            "audio_format": {"encoding": "pcm_s16le", "sample_rate": SAMPLE_RATE},
            "target_streaming_delay_ms": STREAMING_DELAY_MS,
            "turn_detection": {},
        });
        if let Some(language) = &self.language {
            session["language"] = json!(language);
        }
        json!({"type": "session.update", "session": session})
    }

    async fn connect(&self, output: Option<&StreamingSpeechOutput>) -> Result<Socket, SttError> {
        ensure_active(output)?;
        let config = WebSocketConfig::default()
            .read_buffer_size(16 * 1024)
            .write_buffer_size(0)
            .max_write_buffer_size(256 * 1024)
            .max_frame_size(Some(MAX_MESSAGE_BYTES))
            .max_message_size(Some(MAX_MESSAGE_BYTES));
        let connector = Connector::Rustls(self.tls.clone());
        let (mut socket, _) = time::timeout(
            OPEN_TIMEOUT,
            connect_async_tls_with_config(self.request()?, Some(config), false, Some(connector)),
        )
        .await
        .map_err(|_| CloudSpeechError::TimedOut)?
        .map_err(classify_socket_error)?;
        time::timeout(OPEN_TIMEOUT, async {
            let created = wait_for_session(&mut socket, "session.created", output).await?;
            let id = created["request_id"]
                .as_str()
                .filter(|id| valid_identifier(id, 256))
                .ok_or(CloudSpeechError::Protocol)?;
            if !matches_model(&self.model, created["model"].as_str()) {
                return Err(CloudSpeechError::Protocol.into());
            }
            write_message(
                &mut socket,
                Message::Text(self.session_settings().to_string().into()),
                output,
            )
            .await?;
            let updated = wait_for_session(&mut socket, "session.updated", output).await?;
            if updated["request_id"].as_str() != Some(id)
                || !matches_model(&self.model, updated["model"].as_str())
                || updated["audio_format"]["encoding"].as_str() != Some("pcm_s16le")
                || updated["audio_format"]["sample_rate"].as_u64() != Some(SAMPLE_RATE as u64)
                || updated["target_streaming_delay_ms"].as_u64() != Some(STREAMING_DELAY_MS)
                || updated["language"].as_str() != self.language.as_deref()
                || !updated["turn_detection"].is_object()
                || updated["diarize"].as_bool() == Some(true)
            {
                return Err(CloudSpeechError::Protocol.into());
            }
            Ok::<(), SttError>(())
        })
        .await
        .map_err(|_| CloudSpeechError::TimedOut)??;
        Ok(socket)
    }

    async fn run(
        &self,
        source: StreamingSpeechSource,
        io: StreamingSpeechIo,
    ) -> Result<(), SttError> {
        let (mut input, output) = io.split();
        let mut sequence = 0;
        while let Some(frame) = first_audio(&mut input).await {
            if !frame.timestamp.is_finite() || frame.timestamp < 0.0 {
                return Err(CloudSpeechError::InvalidAudio.into());
            }
            let socket = self.connect(Some(&output)).await?;
            let mut results = Results::new(source, frame.timestamp);
            let mut connection = Connection {
                socket,
                normalizer: AudioNormalizer::new(),
                sent_samples: 0,
            };
            let outcome = connection
                .drive(frame, &mut input, &output, &mut results, &mut sequence)
                .await;
            drop(connection);
            if !output.is_cancelled() {
                if let Some(event) = results.retract() {
                    output.publish(event).await?;
                }
            }
            if !outcome? {
                return Ok(());
            }
        }
        Ok(())
    }
}

impl StreamingSpeechTranscribing for VoxtralRecognizer {
    fn open(&self, source: StreamingSpeechSource, io: StreamingSpeechIo) -> SpeechStreamFuture<'_> {
        Box::pin(self.run(source, io))
    }
}

fn valid_identifier(value: &str, max_bytes: usize) -> bool {
    !value.is_empty()
        && value.len() <= max_bytes
        && value.bytes().all(|byte| byte.is_ascii_graphic())
}

fn matches_model(requested: &str, actual: Option<&str>) -> bool {
    actual == Some(requested)
        || (actual == Some(DEFAULT_MODEL_ID)
            && matches!(
                requested,
                "voxtral-mini-transcribe-realtime-3" | "voxtral-mini-transcribe-realtime-latest"
            ))
}

fn ensure_active(output: Option<&StreamingSpeechOutput>) -> Result<(), SttError> {
    if output.is_some_and(StreamingSpeechOutput::is_cancelled) {
        Err(SttError::Cancelled)
    } else {
        Ok(())
    }
}

async fn write_message(
    socket: &mut Socket,
    message: Message,
    output: Option<&StreamingSpeechOutput>,
) -> Result<(), SttError> {
    let send = socket.send(message);
    tokio::pin!(send);
    time::timeout(
        WRITE_TIMEOUT,
        poll_fn(|cx| {
            if let Err(error) = ensure_active(output) {
                return Poll::Ready(Err(error));
            }
            send.as_mut()
                .poll(cx)
                .map(|result| result.map_err(|error| classify_socket_error(error).into()))
        }),
    )
    .await
    .map_err(|_| CloudSpeechError::TimedOut)?
}

async fn flush_pong(
    socket: &mut Socket,
    output: Option<&StreamingSpeechOutput>,
) -> Result<(), SttError> {
    ensure_active(output)?;
    time::timeout(WRITE_TIMEOUT, socket.flush())
        .await
        .map_err(|_| CloudSpeechError::TimedOut)?
        .map_err(classify_socket_error)?;
    Ok(())
}

async fn wait_for_session(
    socket: &mut Socket,
    expected: &str,
    output: Option<&StreamingSpeechOutput>,
) -> Result<Value, SttError> {
    while let Some(message) = socket.next().await {
        ensure_active(output)?;
        match message.map_err(classify_socket_error)? {
            Message::Text(text) => {
                let mut event: Value =
                    serde_json::from_str(&text).map_err(|_| CloudSpeechError::Protocol)?;
                return match event["type"].as_str() {
                    Some(kind) if kind == expected && event["session"].is_object() => {
                        Ok(event["session"].take())
                    }
                    Some("error") => {
                        Err(results::classify_error_code(event["error"].get("code")).into())
                    }
                    _ => Err(CloudSpeechError::Protocol.into()),
                };
            }
            Message::Ping(_) => flush_pong(socket, output).await?,
            Message::Pong(_) => {}
            Message::Close(_) => break,
            _ => return Err(CloudSpeechError::Protocol.into()),
        }
    }
    Err(CloudSpeechError::Disconnected.into())
}

async fn first_audio(input: &mut mpsc::Receiver<StreamingSpeechInput>) -> Option<CapturedAudio> {
    while let Some(command) = input.recv().await {
        if let StreamingSpeechInput::Audio(frame) = command {
            if !frame.samples.is_empty() {
                return Some(frame);
            }
        }
    }
    None
}

async fn wait_deadline(deadline: Option<time::Instant>) {
    match deadline {
        Some(deadline) => time::sleep_until(deadline).await,
        None => pending::<()>().await,
    }
}

struct Connection {
    socket: Socket,
    normalizer: AudioNormalizer,
    sent_samples: u64,
}

impl Connection {
    async fn send_audio(
        &mut self,
        frame: CapturedAudio,
        output: &StreamingSpeechOutput,
    ) -> Result<(), SttError> {
        let samples = self
            .normalizer
            .convert_into_scratch(&frame)
            .map_err(|_| CloudSpeechError::InvalidAudio)?;
        for chunk in samples.chunks(PCM_CHUNK_SAMPLES) {
            let mut pcm = Vec::with_capacity(chunk.len() * 2);
            for &sample in chunk {
                let sample = if sample.is_finite() {
                    f64::from(sample.clamp(-1.0, 1.0))
                } else {
                    0.0
                };
                pcm.extend_from_slice(&((sample * 32_768.0).round() as i16).to_le_bytes());
            }
            let append = json!({"type": "input_audio.append", "audio": STANDARD.encode(pcm)});
            write_message(
                &mut self.socket,
                Message::Text(append.to_string().into()),
                Some(output),
            )
            .await?;
            self.sent_samples = self
                .sent_samples
                .checked_add(chunk.len() as u64)
                .ok_or(CloudSpeechError::Protocol)?;
        }
        Ok(())
    }

    async fn drive(
        &mut self,
        first: CapturedAudio,
        input: &mut mpsc::Receiver<StreamingSpeechInput>,
        output: &StreamingSpeechOutput,
        results: &mut Results,
        sequence: &mut u64,
    ) -> Result<bool, SttError> {
        self.send_audio(first, output).await?;
        let mut ping = time::interval_at(time::Instant::now() + PING_INTERVAL, PING_INTERVAL);
        ping.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
        let mut ping_nonce = 0u64;
        let mut outstanding_ping = None;
        let mut final_deadline = None;
        let mut flushed_samples = 0;
        let mut received_done_while_ending = false;
        loop {
            let turn_deadline = results.deadline();
            tokio::select! {
                message = self.socket.next() => match message.transpose().map_err(classify_socket_error)? {
                    Some(Message::Text(text)) => {
                        let received = results.receive(
                            &text, self.sent_samples as f64 / SAMPLE_RATE as f64, sequence,
                        )?;
                        for event in received.events {
                            output.publish(event).await?;
                        }
                        if received.done {
                            if final_deadline.is_some() {
                                received_done_while_ending = true;
                                if flushed_samples == 0 || flushed_samples == self.sent_samples {
                                    return Ok(false);
                                }
                                // The SDK does not correlate a standalone flush with an
                                // acknowledgement. Drain within the End deadline if there
                                // is newer audio beyond a preceding flush.
                            } else if flushed_samples == 0 {
                                return Err(CloudSpeechError::Disconnected.into());
                            }
                        }
                    }
                    Some(Message::Ping(_)) => flush_pong(&mut self.socket, Some(output)).await?,
                    Some(Message::Pong(data)) => {
                        if outstanding_ping.as_ref().is_some_and(|id: &[u8; 8]| data.as_ref() == id) {
                            outstanding_ping = None;
                        }
                    }
                    Some(Message::Close(_)) | None if received_done_while_ending => return Ok(false),
                    Some(Message::Close(_)) | None => return Err(CloudSpeechError::Disconnected.into()),
                    _ => return Err(CloudSpeechError::Protocol.into()),
                },
                command = input.recv(), if final_deadline.is_none() => match command {
                    Some(StreamingSpeechInput::Audio(frame)) => self.send_audio(frame, output).await?,
                    Some(StreamingSpeechInput::Finalize) => {
                        if self.sent_samples != flushed_samples {
                            write_message(
                                &mut self.socket, Message::Text(FLUSH_AUDIO.into()), Some(output),
                            ).await?;
                            flushed_samples = self.sent_samples;
                        }
                    }
                    // The next real frame starts a new socket and clock, without retransmitting any audio.
                    Some(StreamingSpeechInput::Discontinuity(_)) => return Ok(true),
                    None => {
                        if self.sent_samples == 0 {
                            return Ok(false);
                        }
                        write_message(
                            &mut self.socket, Message::Text(END_AUDIO.into()), Some(output),
                        ).await?;
                        final_deadline = Some(time::Instant::now() + FINAL_TIMEOUT);
                    }
                },
                () = wait_deadline(turn_deadline) => {
                    if let Some(event) = results.finalize_due() {
                        output.publish(event).await?;
                    }
                }
                () = wait_deadline(final_deadline) => {
                    return if received_done_while_ending {
                        Ok(false)
                    } else {
                        Err(CloudSpeechError::TimedOut.into())
                    };
                }
                _ = ping.tick() => {
                    if outstanding_ping.is_some() {
                        return Err(CloudSpeechError::TimedOut.into());
                    }
                    ping_nonce = ping_nonce.wrapping_add(1);
                    let marker = ping_nonce.to_le_bytes();
                    write_message(
                        &mut self.socket, Message::Ping(marker.to_vec().into()), Some(output),
                    ).await?;
                    outstanding_ping = Some(marker);
                }
            }
        }
    }
}
