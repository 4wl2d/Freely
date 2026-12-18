//! One Responses attempt. Distinguish any emitted text (no automatic retry)
//! from visible text (satisfies the first-output deadline).

use super::{ResponsesHttpConfiguration, ResponsesOutput, ResponsesOutputGate};
use crate::{
    credentials::CredentialFilter, LlmError, LlmEvent, ResponsesStreamDecoder, SseParser, XaiError,
};
use tokio::time::Instant;

pub(super) struct StreamProgress<'a> {
    secret: CredentialFilter<'a>,
    began: Instant,
    last_activity: Instant,
    has_first_output: bool,
    parser: SseParser,
    decoder: ResponsesStreamDecoder,
    wire_bytes: usize,
    answer_bytes: usize,
}

impl<'a> StreamProgress<'a> {
    pub(super) fn new(credential: &'a str, reject_refusals: bool) -> Self {
        let now = Instant::now();
        Self {
            secret: CredentialFilter::new(credential),
            began: now,
            last_activity: now,
            has_first_output: false,
            parser: SseParser::default(),
            decoder: ResponsesStreamDecoder::with_refusal_rejection(reject_refusals),
            wire_bytes: 0,
            answer_bytes: 0,
        }
    }

    pub(super) fn require_sse_fields(&mut self) {
        self.parser.require_known_fields();
    }

    pub(super) fn consume(
        &mut self,
        chunk: impl IntoIterator<Item = u8>,
        output: &ResponsesOutput<'_, impl ResponsesOutputGate>,
    ) -> Result<bool, LlmError> {
        for byte in chunk {
            self.wire_bytes += 1;
            if self.wire_bytes > crate::http::MAX_STREAM_BYTES {
                return Err(XaiError::MalformedStream.into());
            }
            let event = self.parser.append_byte(byte)?;
            if matches!(byte, b'\n' | b'\r') {
                self.last_activity = Instant::now();
            }
            let Some(event) = event else { continue };
            let events = self.decoder.decode(&event)?;
            let filtered = self
                .secret
                .filter(events)
                .map_err(|_| XaiError::MalformedStream)?;
            for event in filtered {
                if let LlmEvent::TextDelta(text) = &event {
                    self.answer_bytes += text.len();
                    if self.answer_bytes > crate::limits::MAX_ANSWER_BYTES {
                        return Err(XaiError::OutputBufferOverflow.into());
                    }
                    self.has_first_output |= !text.trim().is_empty();
                }
                output.emit(event)?;
            }
            if self.decoder.is_terminal() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn emitted_text(&self) -> bool {
        self.answer_bytes != 0
    }

    pub(super) fn early_eof(&mut self) -> Result<(), LlmError> {
        self.parser.finish()?;
        Err(XaiError::EarlyEof.into())
    }

    pub(super) fn watchdog(
        &self,
        deadline: Instant,
        config: &ResponsesHttpConfiguration,
    ) -> (Instant, XaiError) {
        let mut result = (deadline, XaiError::DeadlineExceeded);
        if let Some(inactive) = self.last_activity.checked_add(config.inactivity_timeout) {
            if inactive < result.0 {
                result = (inactive, XaiError::InactivityTimeout);
            }
        }
        if !self.has_first_output {
            if let Some(first) = self.began.checked_add(config.first_output_timeout) {
                if first < result.0 {
                    result = (first, XaiError::FirstOutputTimeout);
                }
            }
        }
        result
    }
}
