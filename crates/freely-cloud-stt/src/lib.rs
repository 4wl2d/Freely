pub mod assemblyai;
pub mod aws_transcribe;
pub mod chunked;
pub mod deepgram;
pub mod elevenlabs;
pub mod google_speech;
pub mod openai_realtime;
pub mod voxtral;
pub mod yandex_speechkit;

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
