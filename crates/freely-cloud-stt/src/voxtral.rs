//! Mistral Voxtral transcribes an append-only stream with delayed turn boundaries.

use crate::http::valid_identifier;
use crate::pcm::{self, first_audio};
use crate::websocket::{
    self, classify_socket_error, close_probe, ensure_active, flush_pong, system_tls, wait_deadline,
    write_message, Heartbeat, Socket, OPEN_TIMEOUT,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use freely_audio::{
    AudioNormalizer, CapturedAudio, SpeechStreamFuture, StreamingSpeechInput, StreamingSpeechIo,
    StreamingSpeechOutput, StreamingSpeechSource, StreamingSpeechTranscribing,
};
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
use url::Url;

mod results;
#[cfg(test)]
mod tests;

use results::Results;

const ENDPOINT: &str = "wss://api.mistral.ai/v1/audio/transcriptions/realtime";
pub const DEFAULT_MODEL_ID: &str = "voxtral-mini-transcribe-realtime-3-0";
const SAMPLE_RATE: usize = pcm::SAMPLE_RATE as usize;
const PCM_CHUNK_SAMPLES: usize = SAMPLE_RATE / 10;
const STREAMING_DELAY_MS: u64 = 480;
const FINAL_TIMEOUT: Duration = Duration::from_secs(6);
const MAX_MESSAGE_BYTES: usize = 128 * 1024;
const FLUSH_AUDIO: &str = r#"{"type":"input_audio.flush"}"#;
const END_AUDIO: &str = r#"{"type":"input_audio.end"}"#;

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
        let mut socket = websocket::connect(self.request()?, &self.tls, MAX_MESSAGE_BYTES).await?;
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
        while let Some(frame) = first_audio(&mut input).await? {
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

fn matches_model(requested: &str, actual: Option<&str>) -> bool {
    actual == Some(requested)
        || (actual == Some(DEFAULT_MODEL_ID)
            && matches!(
                requested,
                "voxtral-mini-transcribe-realtime-3" | "voxtral-mini-transcribe-realtime-latest"
            ))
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
        let samples = pcm::normalize(&mut self.normalizer, &frame)?;
        let mut pcm = Vec::with_capacity(PCM_CHUNK_SAMPLES * 2);
        for chunk in samples.chunks(PCM_CHUNK_SAMPLES) {
            pcm.clear();
            pcm::append(&mut pcm, chunk);
            let append = json!({"type": "input_audio.append", "audio": STANDARD.encode(&pcm)});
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
        let mut ping = Heartbeat::interval();
        let heartbeat = Heartbeat::default();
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
                    Some(Message::Pong(data)) => heartbeat.pong(&data),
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
                    write_message(&mut self.socket, heartbeat.ping()?, Some(output)).await?;
                }
            }
        }
    }
}
