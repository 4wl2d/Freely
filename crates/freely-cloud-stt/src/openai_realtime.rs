//! OpenAI Realtime controls its own 24 kHz audio clock and commit ledger.

use crate::http::valid_identifier;
use crate::pcm::{self, first_audio};
use crate::websocket::{
    self, classify_socket_error, close_probe, ensure_active, flush_pong, system_tls, wait_deadline,
    write_message, Heartbeat, Socket, OPEN_TIMEOUT,
};
use crate::ConnectionEnd;
use base64::{engine::general_purpose::STANDARD, Engine};
use freely_audio::{
    AudioNormalizer, CapturedAudio, SpeechStreamFuture, StreamingSpeechInput, StreamingSpeechIo,
    StreamingSpeechOutput, StreamingSpeechSource, StreamingSpeechTranscribing,
};
use freely_core::AudioSource;
use freely_stt::{CloudSpeechError, SttError};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio::{sync::mpsc, time};
use tokio_tungstenite::tungstenite::{
    client::IntoClientRequest,
    http::{header::AUTHORIZATION, HeaderValue, Request},
    Message,
};

mod events;
mod results;
#[cfg(test)]
mod tests;
pub(crate) use events::ServerError;
use results::{Response, TurnLedger};

const ENDPOINT: &str = "wss://api.openai.com/v1/realtime?intent=transcription";
pub const DEFAULT_MODEL_ID: &str = "gpt-live-transcribe";

const SAMPLE_RATE: usize = 24_000;
const PACKET_SAMPLES: usize = SAMPLE_RATE / 10;
const MIN_COMMIT_SAMPLES: u64 = PACKET_SAMPLES as u64;
const END_SILENCE_SAMPLES: u64 = SAMPLE_RATE as u64 * 450 / 1_000;
const MAX_TURN_SAMPLES: u64 = SAMPLE_RATE as u64 * 8;
const FINAL_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_MESSAGE_BYTES: usize = 128 * 1_024;

const COMMIT: &str = r#"{"type":"input_audio_buffer.commit"}"#;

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
        let authorization = crate::http::api_key_header("Bearer ", api_key)?;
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
        let mut socket = websocket::connect(self.request()?, &self.tls, MAX_MESSAGE_BYTES).await?;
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
        while let Some(frame) = first_audio(&mut input).await? {
            let origin = frame.timestamp;
            let socket = self.connect(Some(&output)).await?;
            let mut connection = Connection::new(socket, source, origin);
            let outcome = connection
                .drive(frame, &mut input, &output, &mut next_sequence)
                .await;
            let events = match outcome {
                Ok(ConnectionEnd::SessionExpired) => connection.turns.expire(),
                _ => connection.turns.retire(),
            };
            drop(connection);
            // A revoked source may no longer publish even previously completed text.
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

async fn session_event(
    socket: &mut Socket,
    expected: &str,
    output: Option<&StreamingSpeechOutput>,
) -> Result<Value, SttError> {
    while let Some(message) = socket.next().await {
        match message.map_err(classify_socket_error)? {
            Message::Text(text) => {
                if let Some(session) = events::session_reply(&text, expected)? {
                    return Ok(session);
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
    turns: TurnLedger,
    normalizer: AudioNormalizer,
    speech_seen: bool,
    quiet_samples: u64,
}

impl Connection {
    fn new(socket: Socket, source: StreamingSpeechSource, origin: f64) -> Self {
        Self {
            socket,
            source: source.source,
            turns: TurnLedger::new(source, origin),
            normalizer: AudioNormalizer::for_24khz(),
            speech_seen: false,
            quiet_samples: 0,
        }
    }

    async fn drive(
        &mut self,
        first_frame: CapturedAudio,
        input: &mut mpsc::Receiver<StreamingSpeechInput>,
        output: &StreamingSpeechOutput,
        next_sequence: &mut u64,
    ) -> Result<ConnectionEnd, SttError> {
        self.send_audio(first_frame, output).await?;
        let mut ping = Heartbeat::interval();
        let heartbeat = Heartbeat::default();
        loop {
            let oldest_deadline = self.turns.oldest_commit().map(|sent| sent + FINAL_TIMEOUT);
            tokio::select! {
                message = self.socket.next() => match message.transpose().map_err(classify_socket_error)? {
                    Some(Message::Text(text)) => {
                        let Response::Events(events) = self.turns.receive(&text, next_sequence)? else {
                            return Ok(ConnectionEnd::SessionExpired);
                        };
                        for event in events {
                            output.publish(event).await?;
                        }
                    }
                    Some(Message::Ping(_)) => flush_pong(&mut self.socket, Some(output)).await?,
                    Some(Message::Pong(data)) => heartbeat.pong(&data),
                    Some(Message::Close(_)) | None => return Err(CloudSpeechError::Disconnected.into()),
                    _ => return Err(CloudSpeechError::Protocol.into()),
                },
                command = input.recv() => match command {
                    Some(StreamingSpeechInput::Audio(frame)) => self.send_audio(frame, output).await?,
                    Some(StreamingSpeechInput::Finalize) => {
                        commit_turn(&mut self.socket, &mut self.turns, output).await?;
                        if self.turns.uncommitted_samples() == 0 {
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
                    write_message(&mut self.socket, heartbeat.ping()?, Some(output)).await?;
                }
            }
        }
    }

    async fn send_audio(
        &mut self,
        frame: CapturedAudio,
        output: &StreamingSpeechOutput,
    ) -> Result<(), SttError> {
        let samples = pcm::normalize(&mut self.normalizer, &frame)?;
        let floor = match self.source {
            AudioSource::LocalUser => 0.004,
            AudioSource::SystemAudio => 0.001,
        };
        let mut pcm = Vec::with_capacity(samples.len().min(PACKET_SAMPLES) * 2);
        for chunk in samples.chunks(PACKET_SAMPLES) {
            let mut energy = 0.0;
            pcm.clear();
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
                "audio": STANDARD.encode(&pcm)
            });
            write_message(
                &mut self.socket,
                Message::Text(append.to_string().into()),
                Some(output),
            )
            .await?;
            let count = chunk.len() as u64;
            self.turns.record_audio(count)?;
            if energy >= floor * floor * count as f64 {
                self.speech_seen = true;
                self.quiet_samples = 0;
            } else {
                self.quiet_samples += count;
            }
            if self.turns.uncommitted_samples() >= MAX_TURN_SAMPLES
                || (self.speech_seen && self.quiet_samples >= END_SILENCE_SAMPLES)
            {
                commit_turn(&mut self.socket, &mut self.turns, output).await?;
                self.speech_seen = false;
                self.quiet_samples = 0;
            }
        }
        Ok(())
    }
}

async fn commit_turn(
    socket: &mut Socket,
    turns: &mut TurnLedger,
    output: &StreamingSpeechOutput,
) -> Result<(), SttError> {
    if turns.uncommitted_samples() < MIN_COMMIT_SAMPLES {
        return Ok(());
    }
    if turns.commits_full() {
        return Err(CloudSpeechError::TimedOut.into());
    }
    write_message(socket, Message::Text(COMMIT.into()), Some(output)).await?;
    turns.record_commit(time::Instant::now());
    Ok(())
}
