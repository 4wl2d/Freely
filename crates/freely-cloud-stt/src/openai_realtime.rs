use crate::deepgram::{classify_socket_error, close_probe, system_tls};
use crate::ConnectionEnd;
use base64::{engine::general_purpose::STANDARD, Engine};
use freely_audio::{
    AudioNormalizer, CapturedAudio, SpeechStreamFuture, StreamingSpeechInput, StreamingSpeechIo,
    StreamingSpeechOutput, StreamingSpeechSource, StreamingSpeechTranscribing,
};
use freely_core::AudioSource;
use freely_stt::{CloudSpeechError, SttError};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{collections::VecDeque, future::pending, sync::Arc, time::Duration};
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

mod results;
#[cfg(test)]
mod tests;
use results::{server_error, AudioClock, Response, Results, MAX_PENDING_ITEMS};

const ENDPOINT: &str = "wss://api.openai.com/v1/realtime?intent=transcription";
pub const DEFAULT_MODEL_ID: &str = "gpt-live-transcribe";

const SAMPLE_RATE: usize = 24_000;
const PACKET_SAMPLES: usize = SAMPLE_RATE / 10;
const MIN_COMMIT_SAMPLES: u64 = PACKET_SAMPLES as u64;
const END_SILENCE_SAMPLES: u64 = SAMPLE_RATE as u64 * 450 / 1_000;
const MAX_TURN_SAMPLES: u64 = SAMPLE_RATE as u64 * 8;
const OPEN_TIMEOUT: Duration = Duration::from_secs(8);
const WRITE_TIMEOUT: Duration = Duration::from_secs(4);
const FINAL_TIMEOUT: Duration = Duration::from_secs(20);
const PING_INTERVAL: Duration = Duration::from_secs(10);
const MAX_MESSAGE_BYTES: usize = 128 * 1_024;

const COMMIT: &str = r#"{"type":"input_audio_buffer.commit"}"#;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

// Tungstenite trace logs include serialized authorization headers and audio.
const _: () = assert!(log::STATIC_MAX_LEVEL as usize <= log::LevelFilter::Info as usize);

pub struct OpenAiRealtimeRecognizer {
    model: String,
    language: Option<String>,
    authorization: HeaderValue,
    tls: Arc<rustls::ClientConfig>,
    #[cfg(test)]
    endpoint_override: Option<url::Url>,
}

impl OpenAiRealtimeRecognizer {
    /// A pinned API-key recipient. The caller must authorize the selected source
    /// before opening its pipeline. Construction does not open a socket.
    pub fn new(
        model: String,
        language: Option<String>,
        api_key: &str,
    ) -> Result<Self, CloudSpeechError> {
        if !valid_identifier(&model, 256)
            || language.as_deref().is_some_and(|value| {
                !(matches!(value, "zh-cn" | "zh-tw" | "zh-hk")
                    || (2..=3).contains(&value.len())
                        && value.bytes().all(|byte| byte.is_ascii_lowercase()))
            })
        {
            return Err(CloudSpeechError::Configuration);
        }
        if api_key.is_empty()
            || api_key.len() > 4_096
            || !api_key.bytes().all(|byte| byte.is_ascii_graphic())
        {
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

    /// Checks admission and the effective transcription settings without sending audio.
    pub async fn verify_connection(&self) -> Result<(), CloudSpeechError> {
        let socket = self.connect(None).await.map_err(|error| match error {
            SttError::CloudSpeech(error) => error,
            _ => CloudSpeechError::Disconnected,
        })?;
        close_probe(socket).await
    }

    fn request(&self) -> Result<Request<()>, CloudSpeechError> {
        let endpoint = ENDPOINT;
        #[cfg(test)]
        let endpoint = self
            .endpoint_override
            .as_ref()
            .map_or(endpoint, url::Url::as_str);
        let mut request = endpoint
            .into_client_request()
            .map_err(|_| CloudSpeechError::Configuration)?;
        request
            .headers_mut()
            .insert(AUTHORIZATION, self.authorization.clone());
        Ok(request)
    }

    fn session_settings(&self) -> Value {
        let mut transcription = json!({"model": self.model});
        if let Some(language) = &self.language {
            if self.model.starts_with(DEFAULT_MODEL_ID) {
                transcription["languages"] = json!([language]);
            } else {
                transcription["language"] = json!(language);
            }
        }
        json!({
            "type": "session.update",
            "session": {
                "type": "transcription",
                "audio": {
                    "input": {
                        "format": { "type": "audio/pcm", "rate": SAMPLE_RATE },
                        "transcription": transcription,
                        "turn_detection": null
                    }
                }
            }
        })
    }

    async fn connect(&self, output: Option<&StreamingSpeechOutput>) -> Result<Socket, SttError> {
        ensure_active(output)?;
        let config = WebSocketConfig::default()
            .read_buffer_size(16 * 1_024)
            .write_buffer_size(0)
            .max_write_buffer_size(256 * 1_024)
            .max_frame_size(Some(MAX_MESSAGE_BYTES))
            .max_message_size(Some(MAX_MESSAGE_BYTES));
        let connector = Connector::Rustls(Arc::clone(&self.tls));
        let (mut socket, _) = time::timeout(
            OPEN_TIMEOUT,
            connect_async_tls_with_config(self.request()?, Some(config), false, Some(connector)),
        )
        .await
        .map_err(|_| CloudSpeechError::TimedOut)?
        .map_err(classify_socket_error)?;
        time::timeout(OPEN_TIMEOUT, async {
            let created = session_event(&mut socket, "session.created", output).await?;
            let session_id = checked_session_id(&created)?;
            write_message(
                &mut socket,
                Message::Text(self.session_settings().to_string().into()),
                output,
            )
            .await?;
            let updated = session_event(&mut socket, "session.updated", output).await?;
            if checked_session_id(&updated)? != session_id || !self.settings_acknowledged(&updated)
            {
                return Err(CloudSpeechError::Protocol.into());
            }
            Ok::<(), SttError>(())
        })
        .await
        .map_err(|_| CloudSpeechError::TimedOut)??;
        Ok(socket)
    }

    fn settings_acknowledged(&self, session: &Value) -> bool {
        let input = &session["audio"]["input"];
        let transcription = &input["transcription"];
        input["format"]["type"].as_str() == Some("audio/pcm")
            && input["format"]["rate"].as_u64() == Some(SAMPLE_RATE as u64)
            && input.get("turn_detection") == Some(&Value::Null)
            && transcription["model"].as_str() == Some(self.model.as_str())
            && self.language.as_deref().is_none_or(|language| {
                let singular = transcription["language"].as_str();
                let plural = transcription["languages"].as_array();
                let singular_matches = singular == Some(language);
                let plural_matches = plural
                    .is_some_and(|codes| codes.len() == 1 && codes[0].as_str() == Some(language));
                (singular_matches || plural_matches)
                    && singular.is_none_or(|code| code == language)
                    && (plural.is_none() || plural_matches)
            })
    }

    async fn run(
        &self,
        source: StreamingSpeechSource,
        io: StreamingSpeechIo,
    ) -> Result<(), SttError> {
        let (mut input, output) = io.split();
        let mut next_sequence = 0;
        let mut last_rollover = None;
        while let Some(frame) = first_audio(&mut input).await {
            let origin = frame.timestamp;
            if !origin.is_finite() || origin < 0.0 {
                return Err(CloudSpeechError::InvalidAudio.into());
            }
            let socket = self.connect(Some(&output)).await?;
            let mut results = Results::new(source, origin);
            let mut connection = Connection::new(socket, source.source);
            let outcome = connection
                .drive(frame, &mut input, &output, &mut results, &mut next_sequence)
                .await;
            let events = match outcome {
                Ok(ConnectionEnd::SessionExpired) => results.expire(&connection.clock),
                _ => results.retract(),
            };
            drop(connection);
            // Clear visible intermediates while the source is still active.
            if !output.is_cancelled() {
                for event in events {
                    output.publish(event).await?;
                }
            }
            if !outcome?.should_reopen(&mut last_rollover)? {
                return Ok(());
            }
        }
        Ok(())
    }
}

impl StreamingSpeechTranscribing for OpenAiRealtimeRecognizer {
    fn open(&self, source: StreamingSpeechSource, io: StreamingSpeechIo) -> SpeechStreamFuture<'_> {
        Box::pin(self.run(source, io))
    }
}

fn valid_identifier(value: &str, max_bytes: usize) -> bool {
    !value.is_empty() && value.len() <= max_bytes && value.bytes().all(|b| b.is_ascii_graphic())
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

fn ensure_active(output: Option<&StreamingSpeechOutput>) -> Result<(), SttError> {
    if output.is_some_and(StreamingSpeechOutput::is_cancelled) {
        return Err(SttError::Cancelled);
    }
    Ok(())
}

async fn write_message(
    socket: &mut Socket,
    message: Message,
    output: Option<&StreamingSpeechOutput>,
) -> Result<(), SttError> {
    ensure_active(output)?;
    time::timeout(WRITE_TIMEOUT, socket.send(message))
        .await
        .map_err(|_| CloudSpeechError::TimedOut)?
        .map_err(classify_socket_error)?;
    Ok(())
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

async fn session_event(
    socket: &mut Socket,
    expected: &str,
    output: Option<&StreamingSpeechOutput>,
) -> Result<Value, SttError> {
    while let Some(message) = socket.next().await {
        match message.map_err(classify_socket_error)? {
            Message::Text(text) => {
                let mut event: Value =
                    serde_json::from_str(&text).map_err(|_| CloudSpeechError::Protocol)?;
                match event["type"].as_str() {
                    Some(kind) if kind == expected => return Ok(event["session"].take()),
                    Some("error") => {
                        return Err(server_error(&text)?
                            .unwrap_or(CloudSpeechError::Rejected)
                            .into())
                    }
                    Some("session.created" | "session.updated") | None => {
                        return Err(CloudSpeechError::Protocol.into());
                    }
                    _ => {}
                }
            }
            Message::Ping(_) => flush_pong(socket, output).await?,
            Message::Pong(_) => {}
            Message::Close(_) => break,
            _ => return Err(CloudSpeechError::Protocol.into()),
        }
    }
    Err(CloudSpeechError::Disconnected.into())
}

fn checked_session_id(session: &Value) -> Result<&str, CloudSpeechError> {
    session["id"]
        .as_str()
        .filter(|id| valid_identifier(id, 256) && session["type"].as_str() == Some("transcription"))
        .ok_or(CloudSpeechError::Protocol)
}

struct Connection {
    socket: Socket,
    source: AudioSource,
    clock: AudioClock,
    normalizer: AudioNormalizer,
    commit_times: VecDeque<time::Instant>,
    speech_seen: bool,
    quiet_samples: u64,
}

impl Connection {
    fn new(socket: Socket, source: AudioSource) -> Self {
        Self {
            socket,
            source,
            clock: AudioClock::default(),
            normalizer: AudioNormalizer::for_24khz(),
            commit_times: VecDeque::new(),
            speech_seen: false,
            quiet_samples: 0,
        }
    }

    async fn drive(
        &mut self,
        first_frame: CapturedAudio,
        input: &mut mpsc::Receiver<StreamingSpeechInput>,
        output: &StreamingSpeechOutput,
        results: &mut Results,
        next_sequence: &mut u64,
    ) -> Result<ConnectionEnd, SttError> {
        self.send_audio(first_frame, output).await?;
        let mut ping = time::interval_at(time::Instant::now() + PING_INTERVAL, PING_INTERVAL);
        ping.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
        let mut ping_nonce = 0u64;
        let mut outstanding_ping = None;
        loop {
            let oldest_deadline = self.commit_times.front().map(|sent| *sent + FINAL_TIMEOUT);
            tokio::select! {
                message = self.socket.next() => match message.transpose().map_err(classify_socket_error)? {
                    Some(Message::Text(text)) => {
                        let Response::Events(events) = results.receive(&text, &mut self.clock, next_sequence)? else {
                            return Ok(ConnectionEnd::SessionExpired);
                        };
                        for event in events {
                            output.publish(event).await?;
                        }
                        let pending_count = self.clock.awaiting_ack.len() + results.pending_commits();
                        while self.commit_times.len() > pending_count {
                            self.commit_times.pop_front();
                        }
                    }
                    Some(Message::Ping(_)) => flush_pong(&mut self.socket, Some(output)).await?,
                    Some(Message::Pong(data)) => {
                        if outstanding_ping.as_ref().is_some_and(|id: &[u8; 8]| data.as_ref() == id) {
                            outstanding_ping = None;
                        }
                    }
                    Some(Message::Close(_)) | None => return Err(CloudSpeechError::Disconnected.into()),
                    _ => return Err(CloudSpeechError::Protocol.into()),
                },
                command = input.recv() => match command {
                    Some(StreamingSpeechInput::Audio(frame)) => self.send_audio(frame, output).await?,
                    Some(StreamingSpeechInput::Finalize) => {
                        commit_turn(&mut self.socket, &mut self.clock, &mut self.commit_times, output).await?;
                        if self.clock.sent_samples == self.clock.turn_start {
                            self.speech_seen = false;
                            self.quiet_samples = 0;
                        }
                    }
                    // Drop the old transport at a capture boundary. Never replay audio or accept
                    // results from it after a new timeline starts.
                    Some(StreamingSpeechInput::Discontinuity(_)) => return Ok(ConnectionEnd::CaptureBoundary),
                    None => return Ok(ConnectionEnd::InputClosed),
                },
                () = wait_deadline(oldest_deadline) => {
                    return Err(CloudSpeechError::TimedOut.into());
                }
                _ = ping.tick() => {
                    if outstanding_ping.is_some() {
                        return Err(CloudSpeechError::TimedOut.into());
                    }
                    ping_nonce = ping_nonce.wrapping_add(1);
                    let marker = ping_nonce.to_le_bytes();
                    write_message(&mut self.socket, Message::Ping(marker.to_vec().into()), Some(output)).await?;
                    outstanding_ping = Some(marker);
                }
            }
        }
    }

    async fn send_audio(
        &mut self,
        frame: CapturedAudio,
        output: &StreamingSpeechOutput,
    ) -> Result<(), SttError> {
        let samples = self
            .normalizer
            .convert_into_scratch(&frame)
            .map_err(|_| CloudSpeechError::InvalidAudio)?;
        let floor = match self.source {
            AudioSource::LocalUser => 0.004,
            AudioSource::SystemAudio => 0.001,
        };
        for chunk in samples.chunks(PACKET_SAMPLES) {
            let mut energy = 0.0;
            let mut pcm = Vec::with_capacity(chunk.len() * 2);
            for sample in chunk {
                let sample = if sample.is_finite() {
                    f64::from(sample.clamp(-1.0, 1.0))
                } else {
                    0.0
                };
                energy += sample * sample;
                let scaled = (sample * 32_768.0).round() as i16;
                pcm.extend_from_slice(&scaled.to_le_bytes());
            }
            let append = json!({
                "type": "input_audio_buffer.append",
                "audio": STANDARD.encode(pcm)
            });
            write_message(
                &mut self.socket,
                Message::Text(append.to_string().into()),
                Some(output),
            )
            .await?;
            let count = chunk.len() as u64;
            self.clock.sent_samples = self
                .clock
                .sent_samples
                .checked_add(count)
                .ok_or(CloudSpeechError::Protocol)?;
            if energy >= floor * floor * count as f64 {
                self.speech_seen = true;
                self.quiet_samples = 0;
            } else {
                self.quiet_samples += count;
            }
            if self.clock.sent_samples - self.clock.turn_start >= MAX_TURN_SAMPLES
                || (self.speech_seen && self.quiet_samples >= END_SILENCE_SAMPLES)
            {
                commit_turn(
                    &mut self.socket,
                    &mut self.clock,
                    &mut self.commit_times,
                    output,
                )
                .await?;
                self.speech_seen = false;
                self.quiet_samples = 0;
            }
        }
        Ok(())
    }
}

async fn commit_turn(
    socket: &mut Socket,
    clock: &mut AudioClock,
    outstanding: &mut VecDeque<time::Instant>,
    output: &StreamingSpeechOutput,
) -> Result<(), SttError> {
    let range = clock.turn_start..clock.sent_samples;
    if range.end - range.start < MIN_COMMIT_SAMPLES {
        return Ok(());
    }
    if outstanding.len() >= MAX_PENDING_ITEMS {
        return Err(CloudSpeechError::TimedOut.into());
    }
    write_message(socket, Message::Text(COMMIT.into()), Some(output)).await?;
    clock.turn_start = range.end;
    clock.awaiting_ack.push_back(range);
    outstanding.push_back(time::Instant::now());
    Ok(())
}

async fn wait_deadline(deadline: Option<time::Instant>) {
    match deadline {
        Some(deadline) => time::sleep_until(deadline).await,
        None => pending::<()>().await,
    }
}
