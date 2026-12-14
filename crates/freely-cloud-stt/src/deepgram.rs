//! Deepgram Nova sends raw PCM packets and explicit finalization controls.

use crate::pcm::PcmPackets;
use crate::websocket::{
    self, classify_socket_error, close_probe, system_tls, write_message, BinaryStream, Heartbeat,
    Socket, SocketReader, SocketWriter,
};
use freely_audio::{
    SpeechStreamFuture, StreamingSpeechInput, StreamingSpeechIo, StreamingSpeechOutput,
    StreamingSpeechSource, StreamingSpeechTranscribing,
};
use freely_stt::{CloudSpeechError, SttError};
use futures_util::StreamExt;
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

const KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(3);
const RESET_DRAIN_TIMEOUT: Duration = Duration::from_millis(750);
const MAX_MESSAGE_BYTES: usize = 128 * 1024;

const FINALIZE: &str = r#"{"type":"Finalize"}"#;
const KEEP_ALIVE: &str = r#"{"type":"KeepAlive"}"#;
const CLOSE_STREAM: &str = r#"{"type":"CloseStream"}"#;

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
        let authorization = crate::http::api_key_header("Token ", api_key)?;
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
        websocket::connect(self.request()?, &self.tls, MAX_MESSAGE_BYTES).await
    }

    async fn run(
        &self,
        source: StreamingSpeechSource,
        io: StreamingSpeechIo,
    ) -> Result<(), SttError> {
        let (mut input, output) = io.split();
        let mut next_sequence = 0;
        loop {
            let mut packets = PcmPackets::new(MAX_MESSAGE_BYTES / 2);
            let Some((origin, first_packet)) = packets.first_packet(&mut input, &output).await?
            else {
                return Ok(());
            };
            let (writer, reader) = self.connect().await?.split();
            let progress = BinaryStream::default();
            let mut results = Results::new(source, origin);
            let send = write_audio(
                writer,
                first_packet,
                packets,
                &progress,
                &mut input,
                &output,
            );
            let receive =
                read_results(reader, &progress, &output, &mut results, &mut next_sequence);
            let restart = websocket::send_and_drain(send, receive, RESET_DRAIN_TIMEOUT).await;
            if let Some(retraction) = results.retract().filter(|_| !output.is_cancelled()) {
                output.publish(retraction).await?;
            }
            if !restart? {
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

async fn write_audio(
    mut socket: SocketWriter,
    first_packet: Vec<u8>,
    mut packets: PcmPackets,
    progress: &BinaryStream,
    input: &mut mpsc::Receiver<StreamingSpeechInput>,
    output: &StreamingSpeechOutput,
) -> Result<bool, SttError> {
    progress
        .write(&mut socket, first_packet.len() / 2, first_packet, output)
        .await?;
    let idle = time::sleep(KEEP_ALIVE_INTERVAL);
    tokio::pin!(idle);
    let mut ping = Heartbeat::interval();
    loop {
        tokio::select! {
            command = input.recv() => match command {
                Some(StreamingSpeechInput::Audio(frame)) => {
                    let mut packet = Vec::new();
                    packets.encode_into(&frame, &mut packet)?;
                    if !packet.is_empty() {
                        progress.write(&mut socket, packet.len()/2, packet, output).await?;
                        idle.as_mut().reset(time::Instant::now() + KEEP_ALIVE_INTERVAL);
                    }
                }
                Some(StreamingSpeechInput::Finalize) => {
                    write_message(&mut socket, Message::Text(FINALIZE.into()), Some(output)).await?;
                    idle.as_mut().reset(time::Instant::now() + KEEP_ALIVE_INTERVAL);
                }
                event => {
                    write_message(&mut socket, Message::Text(CLOSE_STREAM.into()), Some(output)).await?;
                    return Ok(matches!(event, Some(StreamingSpeechInput::Discontinuity(_))));
                }
            },
            () = &mut idle => {
                write_message(&mut socket, Message::Text(KEEP_ALIVE.into()), Some(output)).await?;
                idle.as_mut().reset(time::Instant::now() + KEEP_ALIVE_INTERVAL);
            }
            _ = ping.tick() => {
                write_message(&mut socket, progress.heartbeat.ping()?, Some(output)).await?;
            }
        }
    }
}

async fn read_results(
    mut socket: SocketReader,
    progress: &BinaryStream,
    output: &StreamingSpeechOutput,
    results: &mut Results,
    next_sequence: &mut u64,
) -> Result<(), SttError> {
    while let Some(message) = socket.next().await {
        match message.map_err(classify_socket_error)? {
            Message::Text(text) => {
                for event in
                    results.receive(text.as_str(), progress.sent_seconds(), next_sequence)?
                {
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
            Message::Pong(payload) => progress.heartbeat.pong(&payload),
            Message::Ping(_) => {}
            Message::Binary(_) | Message::Frame(_) => return Err(CloudSpeechError::Protocol.into()),
        }
    }
    Ok(())
}
