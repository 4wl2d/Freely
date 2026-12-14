//! Streaming text shared by Messages, GenerateContent and Chat Completions.
//! Responses has its own watchdog and upload/retry policy in `responses_http`.

use super::has_content_type;
use crate::credentials::CredentialFilter;
use crate::jobs::RequestOutput;
use crate::{LlmError, LlmEvent, SseEvent, SseParser};
use reqwest::Response;
use std::time::Duration;
use tokio::time::{timeout_at, Instant};

const IDLE_TIMEOUT: Duration = Duration::from_secs(15);

pub(crate) enum StreamFailure {
    TimedOut,
    Network,
    Malformed,
    ReflectedCredential,
    Job(LlmError),
}

pub(crate) enum FirstOutput {
    By(Instant),
    /// A loopback model may not send even a heartbeat while loading.
    ColdStart(Instant),
}

impl FirstOutput {
    fn next_deadline(&self, visible: bool) -> Instant {
        let idle = Instant::now() + IDLE_TIMEOUT;
        match self {
            _ if visible => idle,
            Self::By(first) => idle.min(*first),
            Self::ColdStart(first) => *first,
        }
    }
}

/// The protocol decoder receives each complete frame, then `None` at EOF.
/// A terminal event ends the read immediately. Only Gemini can complete at EOF,
/// once it has seen an explicit finish reason and any trailing usage.
pub(crate) async fn receive<E>(
    mut response: Response,
    output: &RequestOutput,
    key: &str,
    first: FirstOutput,
    classify: fn(StreamFailure) -> E,
    mut decode: impl FnMut(Option<SseEvent>) -> Result<Vec<LlmEvent>, E>,
) -> Result<(), E> {
    if !has_content_type(&response, "text/event-stream") {
        return Err(classify(StreamFailure::Malformed));
    }

    let mut remaining = super::MAX_STREAM_BYTES;
    let mut parser = SseParser::default();
    let mut secret = CredentialFilter::new(key);
    let mut visible = false;
    loop {
        let chunk = timeout_at(first.next_deadline(visible), response.chunk())
            .await
            .map_err(|_| classify(StreamFailure::TimedOut))?
            .map_err(|error| {
                classify(if error.is_timeout() {
                    StreamFailure::TimedOut
                } else {
                    StreamFailure::Network
                })
            })?;
        output
            .check_cancelled()
            .map_err(|error| classify(StreamFailure::Job(error)))?;
        let Some(chunk) = chunk else {
            parser
                .finish()
                .map_err(|_| classify(StreamFailure::Malformed))?;
            let events = decode(None)?;
            let terminal = publish(output, &mut secret, &mut visible, events).map_err(classify)?;
            return if terminal {
                Ok(())
            } else {
                Err(classify(StreamFailure::Malformed))
            };
        };
        remaining = remaining
            .checked_sub(chunk.len())
            .ok_or_else(|| classify(StreamFailure::Malformed))?;
        for byte in chunk {
            let frame = parser
                .append_byte(byte)
                .map_err(|_| classify(StreamFailure::Malformed))?;
            let Some(frame) = frame else { continue };
            let events = decode(Some(frame))?;
            if publish(output, &mut secret, &mut visible, events).map_err(classify)? {
                return Ok(());
            }
        }
    }
}

fn publish(
    output: &RequestOutput,
    secret: &mut CredentialFilter<'_>,
    visible: &mut bool,
    events: Vec<LlmEvent>,
) -> Result<bool, StreamFailure> {
    let events = secret
        .filter(events)
        .map_err(|_| StreamFailure::ReflectedCredential)?;
    for event in events {
        if let LlmEvent::TextDelta(text) = &event {
            *visible |= !text.trim().is_empty();
        }
        let terminal = matches!(event, LlmEvent::Completed | LlmEvent::Incomplete(_));
        output.emit(event).map_err(StreamFailure::Job)?;
        if terminal {
            return Ok(true);
        }
    }
    Ok(false)
}
