use crate::types::{LlmEvent, LlmIncompleteReason, LlmUsage, XaiError};
use serde::Deserialize;
use std::fmt;

#[derive(Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub name: Option<String>,
    pub data: String,
}

// Both fields are untrusted provider data, before credential filtering.
impl fmt::Debug for SseEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SseEvent")
            .field("named", &self.name.is_some())
            .field("data_bytes", &self.data.len())
            .finish_non_exhaustive()
    }
}

/// Byte-oriented strict UTF-8 SSE parser (256 KiB line/event cap).
pub struct SseParser {
    line: Vec<u8>,
    data: Option<String>,
    name: Option<String>,
    skip_lf: bool,
    event_bytes: usize,
    first_line: bool,
    require_known_fields: bool,
    max_event_bytes: usize,
}

impl Default for SseParser {
    fn default() -> Self {
        Self::new(262_144)
    }
}

impl SseParser {
    pub fn new(max_event_bytes: usize) -> Self {
        Self {
            line: Vec::with_capacity(512),
            data: None,
            name: None,
            skip_lf: false,
            event_bytes: 0,
            first_line: true,
            require_known_fields: false,
            max_event_bytes: max_event_bytes.max(1),
        }
    }

    /// Without a reliable media type, don't silently skip non-SSE lines
    /// (for example an HTML or JSON preamble before a data field).
    pub(crate) fn require_known_fields(&mut self) {
        self.require_known_fields = true;
    }

    pub fn append_byte(&mut self, byte: u8) -> Result<Option<SseEvent>, XaiError> {
        if self.skip_lf {
            self.skip_lf = false;
            if byte == b'\n' {
                return Ok(None);
            }
        }
        if byte == b'\n' || byte == b'\r' {
            self.skip_lf = byte == b'\r';
            return self.consume_line();
        }
        if self.line.len() >= self.max_event_bytes {
            return Err(XaiError::MalformedStream);
        }
        self.line.push(byte);
        Ok(None)
    }

    pub fn append_bytes(&mut self, bytes: &[u8]) -> Result<Vec<SseEvent>, XaiError> {
        let mut events = Vec::new();
        for &b in bytes {
            if let Some(ev) = self.append_byte(b)? {
                events.push(ev);
            }
        }
        Ok(events)
    }

    pub fn finish(&mut self) -> Result<(), XaiError> {
        if !self.line.is_empty() && std::str::from_utf8(&self.line).is_err() {
            return Err(XaiError::MalformedStream);
        }
        self.line.clear();
        self.data = None;
        self.name = None;
        self.event_bytes = 0;
        Ok(())
    }

    fn consume_line(&mut self) -> Result<Option<SseEvent>, XaiError> {
        let raw = std::str::from_utf8(&self.line).map_err(|_| XaiError::MalformedStream)?;
        let mut text = raw;
        if self.first_line {
            self.first_line = false;
            if let Some(stripped) = text.strip_prefix('\u{feff}') {
                text = stripped;
            }
        }
        if text.is_empty() {
            self.line.clear();
            let name = self.name.take();
            self.event_bytes = 0;
            return Ok(self.data.take().map(|data| SseEvent { name, data }));
        }

        self.event_bytes = self.event_bytes.saturating_add(text.len() + 1);
        if self.event_bytes > self.max_event_bytes {
            return Err(XaiError::MalformedStream);
        }
        let (field, value) = match text.split_once(':') {
            Some((f, rest)) => (f, rest.strip_prefix(' ').unwrap_or(rest)),
            None => (text, ""),
        };
        match field {
            "data" => match &mut self.data {
                Some(data) => {
                    data.push('\n');
                    data.push_str(value);
                }
                None => self.data = Some(value.to_owned()),
            },
            // An empty event field resets a previous name to the default.
            "event" => self.name = (!value.is_empty()).then(|| value.to_string()),
            "" | "id" | "retry" => {}
            _ if self.require_known_fields => return Err(XaiError::MalformedStream),
            _ => {}
        }
        self.line.clear();
        Ok(None)
    }
}

#[derive(Debug, Default)]
pub struct ResponsesStreamDecoder {
    terminal: bool,
    sequence: Option<i64>,
    reject_refusals: bool,
}

impl ResponsesStreamDecoder {
    pub(crate) fn with_refusal_rejection(reject_refusals: bool) -> Self {
        Self {
            reject_refusals,
            ..Self::default()
        }
    }

    pub fn is_terminal(&self) -> bool {
        self.terminal
    }

    pub fn decode(&mut self, event: &SseEvent) -> Result<Vec<LlmEvent>, XaiError> {
        if self.terminal {
            return Ok(Vec::new());
        }
        if event.data == "[DONE]" {
            return Err(XaiError::EarlyEof);
        }

        #[derive(Deserialize)]
        struct Header {
            #[serde(rename = "type")]
            kind: String,
            sequence_number: Option<i64>,
        }

        let header: Header =
            serde_json::from_str(&event.data).map_err(|_| XaiError::MalformedStream)?;
        if let Some(ref name) = event.name {
            if name != "message" && name != &header.kind {
                return Err(XaiError::MalformedStream);
            }
        }
        if self.reject_refusals && header.kind.starts_with("response.refusal.") {
            return Err(XaiError::ProviderFailure);
        }
        if let Some(cur) = header.sequence_number {
            if let Some(prev) = self.sequence {
                if cur <= prev {
                    return Err(XaiError::MalformedStream);
                }
            }
            self.sequence = Some(cur);
        }

        const RECOGNIZED: [&str; 6] = [
            "response.output_text.delta",
            "response.refusal.delta",
            "response.completed",
            "response.incomplete",
            "response.failed",
            "error",
        ];
        if !RECOGNIZED.contains(&header.kind.as_str()) {
            return Ok(Vec::new());
        }

        #[derive(Deserialize)]
        struct Envelope {
            #[serde(rename = "type")]
            kind: String,
            delta: Option<String>,
            response: Option<ResponseBody>,
        }
        #[derive(Deserialize)]
        struct ResponseBody {
            status: String,
            usage: Option<UsageBody>,
            incomplete_details: Option<IncompleteBody>,
        }
        #[derive(Deserialize)]
        struct IncompleteBody {
            reason: Option<String>,
        }
        #[derive(Deserialize)]
        struct UsageBody {
            input_tokens: Option<usize>,
            output_tokens: Option<usize>,
            total_tokens: Option<usize>,
            input_tokens_details: Option<InputDetails>,
            output_tokens_details: Option<OutputDetails>,
        }
        #[derive(Deserialize)]
        struct InputDetails {
            cached_tokens: Option<usize>,
        }
        #[derive(Deserialize)]
        struct OutputDetails {
            reasoning_tokens: Option<usize>,
        }

        let payload: Envelope =
            serde_json::from_str(&event.data).map_err(|_| XaiError::MalformedStream)?;
        match payload.kind.as_str() {
            "response.output_text.delta" | "response.refusal.delta" => {
                let delta = payload.delta.ok_or(XaiError::MalformedStream)?;
                if delta.is_empty() {
                    Ok(Vec::new())
                } else {
                    Ok(vec![LlmEvent::TextDelta(delta)])
                }
            }
            "response.completed" | "response.incomplete" | "response.failed" => {
                let resp = payload.response.ok_or(XaiError::MalformedStream)?;
                let expected = payload
                    .kind
                    .strip_prefix("response.")
                    .unwrap_or(payload.kind.as_str());
                if resp.status != expected {
                    return Err(XaiError::MalformedStream);
                }
                self.terminal = true;
                let mut out = Vec::new();
                if let Some(u) = resp.usage {
                    out.push(LlmEvent::Usage(LlmUsage {
                        input_tokens: u.input_tokens,
                        output_tokens: u.output_tokens,
                        total_tokens: u.total_tokens,
                        cached_input_tokens: u.input_tokens_details.and_then(|d| d.cached_tokens),
                        reasoning_tokens: u.output_tokens_details.and_then(|d| d.reasoning_tokens),
                    }));
                }
                match resp.status.as_str() {
                    "completed" => out.push(LlmEvent::Completed),
                    "incomplete" => {
                        let reason = match resp.incomplete_details.and_then(|d| d.reason).as_deref()
                        {
                            Some("max_output_tokens") => LlmIncompleteReason::OutputLimit,
                            Some("content_filter") => LlmIncompleteReason::ContentFilter,
                            _ => LlmIncompleteReason::Unknown,
                        };
                        out.push(LlmEvent::Incomplete(reason));
                    }
                    _ => return Err(XaiError::ProviderFailure),
                }
                Ok(out)
            }
            "error" => Err(XaiError::ProviderFailure),
            _ => Ok(Vec::new()),
        }
    }
}
