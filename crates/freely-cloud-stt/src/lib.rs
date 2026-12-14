//! Cloud speech adapters for a single, explicitly authorized capture source.
//!
//! Start with [`deepgram`] for a WebSocket stream, [`google_speech`] for a
//! bidirectional RPC or [`chunked`] for completed WAV uploads. Each provider
//! owns its endpoint, configuration and protocol. Streaming providers map
//! remote messages to transcript events in their own `results` module.
//!
//! [`freely_audio::StreamingSpeechTranscribing::open`] owns all work for the
//! source. Dropping its future must release pending network operations. A new
//! connection can receive only fresh audio. Keep the source's sequence counter
//! across connections and reset the provider's clock at capture boundaries.
//!
//! For a new provider, keep its route and credential selection in the desktop
//! `cloud_speech` module. Reuse `websocket`, `grpc` or `http` here for bounded
//! I/O and redacted errors. Exercise the real supervisor with synthetic audio
//! and a loopback recipient using `test_support::Fixture`.

pub mod assemblyai;
pub mod aws_transcribe;
pub mod chunked;
pub mod deepgram;
pub mod elevenlabs;
pub mod google_speech;
pub mod openai_realtime;
pub mod voxtral;
pub mod yandex_speechkit;

mod grpc;
mod http;
mod pcm;
mod transcript;
mod websocket;

#[cfg(test)]
mod test_support;

use freely_audio::StreamingSpeechSource;
use freely_core::{AudioDiscontinuity, DiscontinuityCause, TranscriptEvent};
use freely_stt::CloudSpeechError;
use tokio::time::{Duration, Instant};

enum ConnectionEnd {
    InputClosed,
    CaptureBoundary,
    SessionExpired,
}

impl ConnectionEnd {
    fn should_reopen(self, last_rollover: &mut Option<Instant>) -> Result<bool, CloudSpeechError> {
        match self {
            Self::InputClosed => Ok(false),
            Self::CaptureBoundary => Ok(true),
            Self::SessionExpired => {
                record_rollover(last_rollover)?;
                Ok(true)
            }
        }
    }
}

// Only an explicit provider session limit qualifies. An immediately expired
// replacement must not start a reconnect loop.
fn record_rollover(last_rollover: &mut Option<Instant>) -> Result<(), CloudSpeechError> {
    let now = Instant::now();
    if last_rollover.is_some_and(|last| now - last < Duration::from_secs(60)) {
        return Err(CloudSpeechError::Disconnected);
    }
    *last_rollover = Some(now);
    Ok(())
}

fn decoding_gap(source: StreamingSpeechSource, start_time: f64, end_time: f64) -> TranscriptEvent {
    TranscriptEvent::Gap(AudioDiscontinuity {
        source: source.source,
        stream_epoch: source.stream_epoch,
        start_time,
        end_time,
        cause: DiscontinuityCause::DecodingFailure,
        lost_duration: None,
    })
}
