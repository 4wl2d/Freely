//! Region-bound AWS Transcribe streaming over its authenticated WebSocket.

mod event_stream;
mod results;
mod signing;
#[cfg(test)]
mod tests;

use crate::pcm::{PcmPackets, CHUNK_BYTES, SAMPLE_RATE};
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
use results::Results;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, http::Request, Message};
use zeroize::Zeroizing;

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
        if access_key_id.is_empty()
            || access_key_id.len() > 128
            || !access_key_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric())
            || !crate::http::valid_identifier(secret_access_key, 128)
            || session_token.is_some_and(|token| !crate::http::valid_identifier(token, 16 * 1024))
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
        websocket::connect(self.request()?, &self.tls, event_stream::MAX_FRAME_BYTES).await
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
            let Some((origin, first_pcm)) = packets.first_packet(&mut input, &output).await? else {
                return Ok(());
            };
            let (writer, reader) = self.connect().await?.split();
            let progress = BinaryStream::default();
            let mut results = Results::new(source, origin);
            let send = send_audio(writer, first_pcm, packets, &progress, &mut input, &output);
            let receive =
                receive_results(reader, &progress, &output, &mut results, &mut next_sequence);
            let restart = websocket::send_and_drain(send, receive, END_DRAIN_TIMEOUT).await;
            if let Some(retraction) = results.retract() {
                output.publish(retraction).await?;
            }
            if !restart? {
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

async fn send_audio(
    mut writer: SocketWriter,
    mut bytes: Vec<u8>,
    mut packets: PcmPackets,
    progress: &BinaryStream,
    input: &mut mpsc::Receiver<StreamingSpeechInput>,
    output: &StreamingSpeechOutput,
) -> Result<bool, SttError> {
    let mut chunk = Vec::with_capacity(CHUNK_BYTES);
    append_audio(&mut writer, &mut chunk, &bytes, progress, output).await?;
    let mut ping = Heartbeat::interval();
    loop {
        tokio::select! {
            event = input.recv() => match event {
                Some(StreamingSpeechInput::Audio(frame)) => {
                    packets.encode_into(&frame, &mut bytes)?;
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
                write_message(&mut writer, progress.heartbeat.ping()?, Some(output)).await?;
            }
        }
    }
}

async fn append_audio(
    writer: &mut SocketWriter,
    chunk: &mut Vec<u8>,
    mut pcm: &[u8],
    progress: &BinaryStream,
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
    progress: &BinaryStream,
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
    progress: &BinaryStream,
    output: &StreamingSpeechOutput,
) -> Result<(), SttError> {
    let encoded = event_stream::encode_audio(pcm).map_err(|_| CloudSpeechError::InvalidAudio)?;
    progress.write(writer, pcm.len() / 2, encoded, output).await
}

async fn receive_results(
    mut reader: SocketReader,
    progress: &BinaryStream,
    output: &StreamingSpeechOutput,
    results: &mut Results,
    next_sequence: &mut u64,
) -> Result<(), SttError> {
    while let Some(message) = reader.next().await {
        match message.map_err(classify_socket_error)? {
            Message::Binary(frame) => {
                match event_stream::decode(&frame).map_err(|_| CloudSpeechError::Protocol)? {
                    event_stream::Event::Transcript(payload) => {
                        for event in
                            results.receive(payload, progress.sent_seconds(), next_sequence)?
                        {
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
            Message::Pong(payload) => progress.heartbeat.pong(&payload),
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
