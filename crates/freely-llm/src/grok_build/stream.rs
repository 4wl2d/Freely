//! Decode the CLI's line-delimited JSON. A result is provisional until the
//! process exits successfully, so only `finish` returns terminal events.

use crate::limits::MAX_ANSWER_BYTES;
use crate::{GrokBuildError, LlmEvent, LlmIncompleteReason, LlmUsage};
use serde::Deserialize;

pub(super) const MAX_LINE_BYTES: usize = 1_024 * 1_024;

#[derive(Debug, Default)]
pub struct GrokBuildStreamParser {
    phase: Phase,
    output_bytes: usize,
}

#[derive(Debug, Default)]
enum Phase {
    #[default]
    WaitingForInit,
    Streaming,
    Result(Vec<LlmEvent>),
}

impl GrokBuildStreamParser {
    /// Only public answer text is forwarded. The CLI must have no tools or MCPs.
    pub fn consume(&mut self, data: &[u8]) -> Result<Vec<LlmEvent>, GrokBuildError> {
        if data.len() > MAX_LINE_BYTES {
            return Err(GrokBuildError::InvalidResponse);
        }
        let msg: Message =
            serde_json::from_slice(data).map_err(|_| GrokBuildError::InvalidResponse)?;
        match msg.kind.as_str() {
            "system" if msg.subtype.as_deref() == Some("init") => {
                if !matches!(self.phase, Phase::WaitingForInit)
                    || !msg.tools.is_some_and(|tools| tools.is_empty())
                    || !msg.mcp_servers.is_some_and(|servers| servers.is_empty())
                {
                    return Err(GrokBuildError::IncompatibleRuntime);
                }
                self.phase = Phase::Streaming;
                Ok(vec![LlmEvent::ProviderPrivacy {
                    zero_data_retention: None,
                }])
            }
            "stream_event" | "result" if !matches!(self.phase, Phase::Streaming) => {
                Err(GrokBuildError::InvalidResponse)
            }
            "stream_event" => self.stream_event(msg.event),
            "result" => self.result(msg),
            _ => Ok(Vec::new()),
        }
    }

    fn stream_event(&mut self, event: Option<Event>) -> Result<Vec<LlmEvent>, GrokBuildError> {
        let Some(event) = event else {
            return Ok(Vec::new());
        };
        if event
            .content_block
            .is_some_and(|block| matches!(block.kind.as_str(), "tool_use" | "server_tool_use"))
        {
            return Err(GrokBuildError::IncompatibleRuntime);
        }
        if event.kind != "content_block_delta" {
            return Ok(Vec::new());
        }
        let Some(delta) = event
            .delta
            .filter(|delta| delta.kind.as_deref() == Some("text_delta"))
        else {
            return Ok(Vec::new());
        };
        self.text(delta.text)
    }

    fn text(&mut self, text: Option<String>) -> Result<Vec<LlmEvent>, GrokBuildError> {
        let Some(text) = text.filter(|text| !text.is_empty()) else {
            return Ok(Vec::new());
        };
        if text.len() > MAX_ANSWER_BYTES - self.output_bytes {
            return Err(GrokBuildError::OutputTooLarge);
        }
        self.output_bytes += text.len();
        Ok(vec![LlmEvent::TextDelta(text)])
    }

    fn result(&mut self, msg: Message) -> Result<Vec<LlmEvent>, GrokBuildError> {
        if msg.is_error != Some(false) {
            return Err(GrokBuildError::RequestFailed);
        }
        let terminal = match msg.stop_reason.as_deref() {
            Some("end_turn") => LlmEvent::Completed,
            Some("max_tokens" | "max_turn_requests") => {
                LlmEvent::Incomplete(LlmIncompleteReason::OutputLimit)
            }
            Some("refusal") => LlmEvent::Incomplete(LlmIncompleteReason::ContentFilter),
            _ => return Err(GrokBuildError::InvalidResponse),
        };
        // Some versions send the full answer at the end without partial messages.
        let text = if self.output_bytes == 0 {
            self.text(msg.result)?
        } else {
            Vec::new()
        };
        if self.output_bytes == 0 {
            return Err(GrokBuildError::InvalidResponse);
        }
        let mut events = Vec::new();
        if let Some(usage) = msg.usage {
            events.push(LlmEvent::Usage(LlmUsage {
                input_tokens: usage.input_tokens,
                output_tokens: usage.output_tokens,
                cached_input_tokens: usage.cache_read_input_tokens,
                ..LlmUsage::default()
            }));
        }
        events.push(terminal);
        self.phase = Phase::Result(events);
        Ok(text)
    }

    pub fn finish(&self) -> Result<Vec<LlmEvent>, GrokBuildError> {
        match &self.phase {
            Phase::Result(events) => Ok(events.clone()),
            _ => Err(GrokBuildError::InvalidResponse),
        }
    }
}

#[derive(Deserialize)]
struct Server {}

#[derive(Deserialize)]
struct Block {
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct Delta {
    #[serde(rename = "type")]
    kind: Option<String>,
    text: Option<String>,
}

#[derive(Deserialize)]
struct Event {
    #[serde(rename = "type")]
    kind: String,
    delta: Option<Delta>,
    content_block: Option<Block>,
}

#[derive(Deserialize)]
struct Usage {
    input_tokens: Option<usize>,
    output_tokens: Option<usize>,
    cache_read_input_tokens: Option<usize>,
}

#[derive(Deserialize)]
struct Message {
    #[serde(rename = "type")]
    kind: String,
    subtype: Option<String>,
    tools: Option<Vec<String>>,
    mcp_servers: Option<Vec<Server>>,
    event: Option<Event>,
    is_error: Option<bool>,
    result: Option<String>,
    stop_reason: Option<String>,
    usage: Option<Usage>,
}
