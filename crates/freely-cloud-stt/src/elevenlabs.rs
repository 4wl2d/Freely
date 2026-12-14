//! API-key speech transcription over the explicitly selected ElevenLabs Scribe region.

use crate::pcm::{self, first_audio, SAMPLE_RATE};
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
use freely_stt::{CloudSpeechError, SttError};
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use std::{sync::Arc, time::Duration};
use tokio::{sync::mpsc, time};
use tokio_tungstenite::tungstenite::{
    client::IntoClientRequest,
    http::{HeaderValue, Request},
    Message,
};
use url::Url;

mod results;
#[cfg(test)]
mod tests;
use results::{Event, Results};

pub const DEFAULT_MODEL_ID: &str = "scribe_v2_realtime";
pub const SCRIBE_V3_LIVE: &str = "scribe_v3_live";
const AUDIO_FORMAT: &str = "pcm_16000";
const PACKET_SAMPLES: usize = SAMPLE_RATE as usize / 10;
const MIN_UNCOMMITTED_SAMPLES: u64 = (SAMPLE_RATE / 2) as u64;
const COMMIT_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_MESSAGE_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElevenLabsRegion {
    Global,
    UnitedStates,
    EuropeanUnion,
    India,
    Singapore,
}

impl ElevenLabsRegion {
    /// The endpoint identifies the audio recipient for the meeting's consent.
    pub const fn endpoint(self) -> &'static str {
        match self {
            Self::Global => "wss://api.elevenlabs.io/v1/speech-to-text/realtime",
            Self::UnitedStates => "wss://api.us.elevenlabs.io/v1/speech-to-text/realtime",
            Self::EuropeanUnion => {
                "wss://api.eu.residency.elevenlabs.io/v1/speech-to-text/realtime"
            }
            Self::India => "wss://api.in.residency.elevenlabs.io/v1/speech-to-text/realtime",
            Self::Singapore => "wss://api.sg.residency.elevenlabs.io/v1/speech-to-text/realtime",
        }
    }
}

pub struct ElevenLabsRecognizer {
    region: ElevenLabsRegion,
    model_id: String,
    language: Option<String>,
    authorization: HeaderValue,
    tls: Arc<rustls::ClientConfig>,
    #[cfg(test)]
    endpoint_override: Option<Url>,
}

impl ElevenLabsRecognizer {
    /// Builds an independently billed speech recipient. Starting a source requires
    /// the caller to obtain separate consent for this exact recipient and audio scope.
    pub fn new(
        region: ElevenLabsRegion,
        model_id: String,
        language: Option<String>,
        api_key: &str,
    ) -> Result<Self, CloudSpeechError> {
        if !matches!(model_id.as_str(), DEFAULT_MODEL_ID | SCRIBE_V3_LIVE)
            || language.as_deref().is_some_and(|code| {
                !(2..=3).contains(&code.len())
                    || !code.bytes().all(|byte| byte.is_ascii_lowercase())
            })
        {
            return Err(CloudSpeechError::Configuration);
        }
        let authorization = crate::http::api_key_header("", api_key)?;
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

    pub const fn region(&self) -> ElevenLabsRegion {
        self.region
    }

    pub const fn endpoint(&self) -> &'static str {
        self.region.endpoint()
    }

    pub fn model_id(&self) -> &str {
        &self.model_id
    }

    pub fn language(&self) -> Option<&str> {
        self.language.as_deref()
    }

    /// Verifies the session configuration and closes the socket without audio.
    pub async fn verify_connection(&self) -> Result<(), CloudSpeechError> {
        close_probe(self.connect().await?).await
    }

    #[cfg(test)]
    fn with_endpoint(mut self, endpoint: Url) -> Self {
        self.endpoint_override = Some(endpoint);
        self
    }

    fn request(&self) -> Result<Request<()>, CloudSpeechError> {
        let endpoint = Url::parse(self.endpoint()).map_err(|_| CloudSpeechError::Configuration)?;
        #[cfg(test)]
        let endpoint = self.endpoint_override.clone().unwrap_or(endpoint);
        let mut endpoint = endpoint;
        let mut query = endpoint.query_pairs_mut();
        query.extend_pairs([
            ("model_id", self.model_id.as_str()),
            ("audio_format", AUDIO_FORMAT),
            ("commit_strategy", "vad"),
            ("vad_silence_threshold_secs", "0.5"),
            ("include_timestamps", "true"),
        ]);
        if let Some(language) = &self.language {
            query.append_pair("language_code", language);
        }
        drop(query);
        let mut request = endpoint
            .as_str()
            .into_client_request()
            .map_err(|_| CloudSpeechError::Configuration)?;
        request
            .headers_mut()
            .insert("xi-api-key", self.authorization.clone());
        Ok(request)
    }

    async fn connect(&self) -> Result<Socket, CloudSpeechError> {
        let request = self.request()?;
        time::timeout(OPEN_TIMEOUT, async {
            let mut socket = websocket::connect(request, &self.tls, MAX_MESSAGE_BYTES).await?;
            loop {
                match socket
                    .next()
                    .await
                    .transpose()
                    .map_err(classify_socket_error)?
                {
                    Some(Message::Text(text)) => match Event::parse(&text)? {
                        Event::SessionStarted { session_id, config }
                            if !session_id.is_empty()
                                && session_id.len() <= 256
                                && config.model_id == self.model_id
                                && config.audio_format == AUDIO_FORMAT
                                && config.sample_rate == SAMPLE_RATE
                                && config.language_code == self.language
                                && config.commit_strategy.as_deref().is_none_or(|v| v == "vad")
                                && config.include_timestamps != Some(false) =>
                        {
                            return Ok(socket);
                        }
                        Event::SessionStarted { .. } => return Err(CloudSpeechError::Protocol),
                        Event::SessionTimeLimitExceeded => {
                            return Err(CloudSpeechError::Disconnected)
                        }
                        Event::Ignored => {}
                        _ => return Err(CloudSpeechError::Protocol),
                    },
                    Some(Message::Ping(_)) => {
                        socket.flush().await.map_err(classify_socket_error)?
                    }
                    Some(Message::Pong(_)) => {}
                    Some(Message::Close(_)) | None => return Err(CloudSpeechError::Disconnected),
                    _ => return Err(CloudSpeechError::Protocol),
                }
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
        let mut last_rollover = None;
        while let Some(frame) = first_audio(&mut input).await? {
            ensure_active(Some(&output))?;
            let mut socket = self.connect().await?;
            let mut results = Results::new(source, frame.timestamp);
            let mut connection = Connection::default();
            let outcome = connection
                .drive(
                    &mut socket,
                    frame,
                    &mut input,
                    &output,
                    &mut results,
                    &mut next_sequence,
                )
                .await;
            drop(socket);
            if !output.is_cancelled() {
                let expired_at = matches!(outcome, Ok(ConnectionEnd::SessionExpired))
                    .then_some(connection.sent_samples);
                for event in results.finish(expired_at) {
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

impl StreamingSpeechTranscribing for ElevenLabsRecognizer {
    fn open(&self, source: StreamingSpeechSource, io: StreamingSpeechIo) -> SpeechStreamFuture<'_> {
        Box::pin(self.run(source, io))
    }
}

#[derive(Default)]
struct Connection {
    normalizer: AudioNormalizer,
    sent_samples: u64,
    // Used only for commit throttling. The server may be reporting an earlier turn.
    last_commit_cursor: u64,
    commit_deadline: Option<time::Instant>,
}

impl Connection {
    async fn drive(
        &mut self,
        socket: &mut Socket,
        first_frame: CapturedAudio,
        input: &mut mpsc::Receiver<StreamingSpeechInput>,
        output: &StreamingSpeechOutput,
        results: &mut Results,
        next_sequence: &mut u64,
    ) -> Result<ConnectionEnd, SttError> {
        self.send_audio(socket, first_frame, output).await?;
        let mut ping = Heartbeat::interval();
        let heartbeat = Heartbeat::default();
        loop {
            let timestamp_deadline = results.deadline();
            let commit_deadline = self.commit_deadline;
            tokio::select! {
                message = socket.next() => match message.transpose().map_err(classify_socket_error)? {
                    Some(Message::Text(text)) => {
                        let event = Event::parse(&text)?;
                        if matches!(event, Event::SessionTimeLimitExceeded) {
                            return Ok(ConnectionEnd::SessionExpired);
                        }
                        if matches!(&event, Event::CommittedTranscript { .. }) {
                            self.last_commit_cursor = self.sent_samples;
                            self.commit_deadline = None;
                        }
                        for update in results.receive(event, self.sent_samples, next_sequence)? {
                            output.publish(update).await?;
                        }
                    }
                    Some(Message::Ping(_)) => flush_pong(socket, Some(output)).await?,
                    Some(Message::Pong(data)) => heartbeat.pong(&data),
                    Some(Message::Close(_)) | None => return Err(CloudSpeechError::Disconnected.into()),
                    _ => return Err(CloudSpeechError::Protocol.into()),
                },
                command = input.recv() => match command {
                    Some(StreamingSpeechInput::Audio(frame)) => self.send_audio(socket, frame, output).await?,
                    Some(StreamingSpeechInput::Finalize) => {
                        // The API throttles closely spaced commits. VAD handles short residuals
                        // and any utterance with an explicit commit already outstanding.
                        if self.commit_deadline.is_none()
                            && self.sent_samples - self.last_commit_cursor >= MIN_UNCOMMITTED_SAMPLES
                        {
                            send_chunk(socket, output, &[], true).await?;
                            self.commit_deadline = Some(time::Instant::now() + COMMIT_TIMEOUT);
                        }
                    }
                    // Retire the old socket before rebasing from a new native capture frame.
                    Some(StreamingSpeechInput::Discontinuity(_)) => return Ok(ConnectionEnd::CaptureBoundary),
                    None => return Ok(ConnectionEnd::InputClosed),
                },
                () = wait_deadline(timestamp_deadline) => {
                    for update in results.expire_timestamps() {
                        output.publish(update).await?;
                    }
                }
                () = wait_deadline(commit_deadline) => return Err(CloudSpeechError::TimedOut.into()),
                _ = ping.tick() => {
                    write_message(socket, heartbeat.ping()?, Some(output)).await?;
                }
            }
        }
    }

    async fn send_audio(
        &mut self,
        socket: &mut Socket,
        frame: CapturedAudio,
        output: &StreamingSpeechOutput,
    ) -> Result<(), SttError> {
        ensure_active(Some(output))?;
        let samples = pcm::normalize(&mut self.normalizer, &frame)?;
        let mut pcm = Vec::with_capacity(PACKET_SAMPLES * 2);
        for chunk in samples.chunks(PACKET_SAMPLES) {
            pcm.clear();
            pcm::append(&mut pcm, chunk);
            send_chunk(socket, output, &pcm, false).await?;
            self.sent_samples = self
                .sent_samples
                .checked_add(chunk.len() as u64)
                .ok_or(CloudSpeechError::InvalidAudio)?;
        }
        Ok(())
    }
}

#[derive(Serialize)]
struct AudioChunk {
    message_type: &'static str,
    audio_base_64: String,
    sample_rate: u32,
    commit: bool,
}

async fn send_chunk(
    socket: &mut Socket,
    output: &StreamingSpeechOutput,
    pcm: &[u8],
    commit: bool,
) -> Result<(), SttError> {
    ensure_active(Some(output))?;
    let message = serde_json::to_string(&AudioChunk {
        message_type: "input_audio_chunk",
        audio_base_64: STANDARD.encode(pcm),
        sample_rate: SAMPLE_RATE,
        commit,
    })
    .map_err(|_| CloudSpeechError::Protocol)?;
    write_message(socket, Message::Text(message.into()), Some(output)).await
}
