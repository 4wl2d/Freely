use crate::sse::SseEvent;
use crate::{LlmEvent, LlmIncompleteReason, LlmUsage};
use serde::{de::IgnoredAny, Deserialize};

use super::AnthropicError;

const MAX_TEXT_BYTES: usize = 128 * 1_024;

#[derive(Default)]
pub(super) struct MessagesStream {
    phase: Phase,
    next_index: usize,
    block: Option<BlockKind>,
    stop: Option<Completion>,
    usage: Usage,
    text_bytes: usize,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    AwaitingStart,
    Content,
    FinalMetadata,
    Terminal,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BlockKind {
    Text,
    Hidden,
}

enum Completion {
    Complete,
    Incomplete(LlmIncompleteReason),
}

impl MessagesStream {
    pub(super) fn is_terminal(&self) -> bool {
        self.phase == Phase::Terminal
    }

    pub(super) fn decode(&mut self, frame: SseEvent) -> Result<Vec<LlmEvent>, AnthropicError> {
        if self.is_terminal() {
            return Ok(Vec::new());
        }
        let header: Header = parse(&frame.data)?;
        if frame
            .name
            .as_deref()
            .is_some_and(|name| name != "message" && name != header.kind)
        {
            return Err(AnthropicError::MalformedStream);
        }
        let event = parse(&frame.data)?;
        match event {
            WireEvent::Ping | WireEvent::Other => Ok(Vec::new()),
            WireEvent::Error { error } => {
                self.phase = Phase::Terminal;
                Err(error.classify())
            }
            WireEvent::MessageStart { message } if self.phase == Phase::AwaitingStart => {
                if message
                    .role
                    .as_deref()
                    .is_some_and(|role| role != "assistant")
                    || message
                        .kind
                        .as_deref()
                        .is_some_and(|kind| kind != "message")
                    || !message.content.is_empty()
                    || message.stop_reason.is_some()
                {
                    return Err(AnthropicError::MalformedStream);
                }
                self.phase = Phase::Content;
                self.usage.add(message.usage);
                Ok(Vec::new())
            }
            WireEvent::ContentBlockStart {
                index,
                content_block,
            } if self.phase == Phase::Content
                && index == self.next_index
                && self.block.is_none() =>
            {
                let block = match content_block.kind.as_str() {
                    "text" => BlockKind::Text,
                    "fallback" => return Err(AnthropicError::MalformedStream),
                    _ => BlockKind::Hidden,
                };
                self.block = Some(block);
                if block == BlockKind::Text {
                    self.text(content_block.text.ok_or(AnthropicError::MalformedStream)?)
                } else {
                    Ok(Vec::new())
                }
            }
            WireEvent::ContentBlockDelta { index, delta } if self.has_open_block(index) => {
                if delta.kind == "text_delta" {
                    if self.block != Some(BlockKind::Text) {
                        return Err(AnthropicError::MalformedStream);
                    }
                    self.text(delta.text.ok_or(AnthropicError::MalformedStream)?)
                } else {
                    Ok(Vec::new())
                }
            }
            WireEvent::ContentBlockStop { index } if self.has_open_block(index) => {
                self.block = None;
                self.next_index += 1;
                Ok(Vec::new())
            }
            WireEvent::MessageDelta { delta, usage }
                if matches!(self.phase, Phase::Content | Phase::FinalMetadata)
                    && self.block.is_none() =>
            {
                self.phase = Phase::FinalMetadata;
                if let Some(reason) = delta.stop_reason.as_deref() {
                    self.stop = Some(Completion::from_reason(reason));
                }
                self.usage.add(usage);
                Ok(Vec::new())
            }
            WireEvent::MessageStop
                if matches!(self.phase, Phase::Content | Phase::FinalMetadata)
                    && self.block.is_none() =>
            {
                let completion = self.stop.take().ok_or(AnthropicError::Interrupted)?;
                let mut events = Vec::new();
                if let Some(usage) = self.usage.totals()? {
                    events.push(LlmEvent::Usage(usage));
                }
                events.push(completion.into_event());
                self.phase = Phase::Terminal;
                Ok(events)
            }
            _ => Err(AnthropicError::MalformedStream),
        }
    }

    fn has_open_block(&self, index: usize) -> bool {
        self.phase == Phase::Content && index == self.next_index && self.block.is_some()
    }

    fn text(&mut self, text: String) -> Result<Vec<LlmEvent>, AnthropicError> {
        if text.len() > MAX_TEXT_BYTES - self.text_bytes {
            return Err(AnthropicError::OutputTooLarge);
        }
        self.text_bytes += text.len();
        Ok(if text.is_empty() {
            Vec::new()
        } else {
            vec![LlmEvent::TextDelta(text)]
        })
    }
}

impl Completion {
    fn from_reason(reason: &str) -> Self {
        match reason {
            "end_turn" | "stop_sequence" => Self::Complete,
            "max_tokens" | "model_context_window_exceeded" => {
                Self::Incomplete(LlmIncompleteReason::OutputLimit)
            }
            "refusal" => Self::Incomplete(LlmIncompleteReason::ContentFilter),
            _ => Self::Incomplete(LlmIncompleteReason::Unknown),
        }
    }

    fn into_event(self) -> LlmEvent {
        match self {
            Self::Complete => LlmEvent::Completed,
            Self::Incomplete(reason) => LlmEvent::Incomplete(reason),
        }
    }
}

fn parse<'a, T: Deserialize<'a>>(data: &'a str) -> Result<T, AnthropicError> {
    serde_json::from_str(data).map_err(|_| AnthropicError::MalformedStream)
}

#[derive(Deserialize)]
struct Header {
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WireEvent {
    MessageStart {
        message: MessageStart,
    },
    ContentBlockStart {
        index: usize,
        content_block: Content,
    },
    ContentBlockDelta {
        index: usize,
        delta: Content,
    },
    ContentBlockStop {
        index: usize,
    },
    MessageDelta {
        delta: StopDelta,
        usage: Option<Usage>,
    },
    MessageStop,
    Ping,
    Error {
        error: RemoteError,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct MessageStart {
    #[serde(rename = "type")]
    kind: Option<String>,
    role: Option<String>,
    #[serde(default)]
    content: Vec<IgnoredAny>,
    stop_reason: Option<String>,
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Content {
    #[serde(rename = "type")]
    kind: String,
    text: Option<String>,
}

#[derive(Deserialize)]
struct StopDelta {
    stop_reason: Option<String>,
}

#[derive(Deserialize)]
struct RemoteError {
    #[serde(rename = "type")]
    kind: String,
}

impl RemoteError {
    fn classify(&self) -> AnthropicError {
        match self.kind.as_str() {
            "authentication_error" => AnthropicError::Unauthorized { status: 401 },
            "permission_error" => AnthropicError::Unauthorized { status: 403 },
            "rate_limit_error" => AnthropicError::RateLimited { retry_after: None },
            "api_error" => AnthropicError::Unavailable { status: 500 },
            "timeout_error" => AnthropicError::Unavailable { status: 504 },
            "overloaded_error" => AnthropicError::Unavailable { status: 529 },
            _ => AnthropicError::ProviderFailure,
        }
    }
}

#[derive(Default, Deserialize)]
struct Usage {
    input_tokens: Option<usize>,
    output_tokens: Option<usize>,
    cache_creation_input_tokens: Option<usize>,
    cache_read_input_tokens: Option<usize>,
    output_tokens_details: Option<OutputDetails>,
}

#[derive(Deserialize)]
struct OutputDetails {
    thinking_tokens: Option<usize>,
}

impl Usage {
    fn add(&mut self, incoming: Option<Self>) {
        if let Some(incoming) = incoming {
            // Every reported field is cumulative. Fields omitted from a newer
            // event retain their last observed value.
            self.input_tokens = incoming.input_tokens.or(self.input_tokens);
            self.output_tokens = incoming.output_tokens.or(self.output_tokens);
            self.cache_creation_input_tokens = incoming
                .cache_creation_input_tokens
                .or(self.cache_creation_input_tokens);
            self.cache_read_input_tokens = incoming
                .cache_read_input_tokens
                .or(self.cache_read_input_tokens);
            self.output_tokens_details = incoming
                .output_tokens_details
                .filter(|details| details.thinking_tokens.is_some())
                .or(self.output_tokens_details.take());
        }
    }

    fn totals(&self) -> Result<Option<LlmUsage>, AnthropicError> {
        let input_tokens = match self.input_tokens {
            Some(input) => Some(
                input
                    .checked_add(self.cache_creation_input_tokens.unwrap_or(0))
                    .and_then(|input| input.checked_add(self.cache_read_input_tokens.unwrap_or(0)))
                    .ok_or(AnthropicError::MalformedStream)?,
            ),
            None => None,
        };
        let total_tokens = match (input_tokens, self.output_tokens) {
            (Some(input), Some(output)) => Some(
                input
                    .checked_add(output)
                    .ok_or(AnthropicError::MalformedStream)?,
            ),
            _ => None,
        };
        let usage = LlmUsage {
            input_tokens,
            output_tokens: self.output_tokens,
            total_tokens,
            cached_input_tokens: self.cache_read_input_tokens,
            reasoning_tokens: self
                .output_tokens_details
                .as_ref()
                .and_then(|details| details.thinking_tokens),
        };
        Ok((usage != LlmUsage::default()).then_some(usage))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;

    fn decode(
        stream: &mut MessagesStream,
        kind: &str,
        fields: Value,
    ) -> Result<Vec<LlmEvent>, AnthropicError> {
        let mut data = fields;
        data["type"] = json!(kind);
        stream.decode(SseEvent {
            name: Some(kind.to_owned()),
            data: data.to_string(),
        })
    }

    fn start() -> MessagesStream {
        let mut stream = MessagesStream::default();
        assert!(decode(
            &mut stream,
            "message_start",
            json!({"message":{"type":"message","role":"assistant","content":[]}}),
        )
        .unwrap()
        .is_empty());
        stream
    }

    fn start_text(stream: &mut MessagesStream, index: usize, text: &str) -> Vec<LlmEvent> {
        decode(
            stream,
            "content_block_start",
            json!({"index":index,"content_block":{"type":"text","text":text}}),
        )
        .unwrap()
    }

    #[test]
    fn emits_visible_text_and_reports_latest_cumulative_usage_once() {
        let mut stream = MessagesStream::default();
        assert!(decode(
            &mut stream,
            "message_start",
            json!({"message":{
                "type":"message","role":"assistant","content":[],"stop_reason":null,
                "usage":{"input_tokens":4,"output_tokens":1,"cache_read_input_tokens":7}
            }}),
        )
        .unwrap()
        .is_empty());
        assert!(start_text(&mut stream, 0, "").is_empty());
        assert!(decode(&mut stream, "ping", json!({})).unwrap().is_empty());
        assert!(
            decode(&mut stream, "future_event", json!({"delta":[1,2,3]}))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            decode(
                &mut stream,
                "content_block_delta",
                json!({"index":0,"delta":{"type":"text_delta","text":"Ответ"}}),
            )
            .unwrap(),
            [LlmEvent::TextDelta("Ответ".into())]
        );
        assert!(
            decode(&mut stream, "content_block_stop", json!({"index":0}))
                .unwrap()
                .is_empty()
        );
        assert!(decode(
            &mut stream,
            "message_delta",
            json!({"delta":{},"usage":{
                "output_tokens":3,"cache_creation_input_tokens":2,
                "output_tokens_details":{"thinking_tokens":2}
            }}),
        )
        .unwrap()
        .is_empty());
        assert!(decode(
            &mut stream,
            "message_delta",
            json!({"delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":5}}),
        )
        .unwrap()
        .is_empty());
        assert!(!stream.is_terminal());
        assert_eq!(
            decode(&mut stream, "message_stop", json!({})).unwrap(),
            [
                LlmEvent::Usage(LlmUsage {
                    input_tokens: Some(13),
                    output_tokens: Some(5),
                    total_tokens: Some(18),
                    cached_input_tokens: Some(7),
                    reasoning_tokens: Some(2),
                }),
                LlmEvent::Completed,
            ]
        );
        assert!(stream.is_terminal());
        assert!(decode(&mut stream, "message_stop", json!({}))
            .unwrap()
            .is_empty());
    }

    #[test]
    fn filters_nontext_blocks_and_deltas_and_rejects_unrequested_fallback() {
        let mut stream = start();
        for (index, (kind, delta)) in [
            (
                "thinking",
                json!({"type":"thinking_delta","thinking":"hidden"}),
            ),
            (
                "tool_use",
                json!({"type":"input_json_delta","partial_json":"ignored"}),
            ),
            (
                "text",
                json!({"type":"citations_delta","citation":{"url":"https://example.invalid"}}),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            assert!(decode(
                &mut stream,
                "content_block_start",
                json!({"index":index,"content_block":{"type":kind,"text":""}}),
            )
            .unwrap()
            .is_empty());
            assert!(decode(
                &mut stream,
                "content_block_delta",
                json!({"index":index,"delta":delta}),
            )
            .unwrap()
            .is_empty());
            assert!(
                decode(&mut stream, "content_block_stop", json!({"index":index}))
                    .unwrap()
                    .is_empty()
            );
        }
        assert!(matches!(
            decode(
                &mut stream,
                "content_block_start",
                json!({"index":3,"content_block":{"type":"fallback","model":"unselected"}}),
            ),
            Err(AnthropicError::MalformedStream)
        ));
    }

    #[test]
    fn maps_stop_reasons_after_the_terminal_event() {
        for (reason, event) in [
            ("end_turn", LlmEvent::Completed),
            ("stop_sequence", LlmEvent::Completed),
            (
                "max_tokens",
                LlmEvent::Incomplete(LlmIncompleteReason::OutputLimit),
            ),
            (
                "model_context_window_exceeded",
                LlmEvent::Incomplete(LlmIncompleteReason::OutputLimit),
            ),
            (
                "refusal",
                LlmEvent::Incomplete(LlmIncompleteReason::ContentFilter),
            ),
            (
                "pause_turn",
                LlmEvent::Incomplete(LlmIncompleteReason::Unknown),
            ),
            (
                "future_reason",
                LlmEvent::Incomplete(LlmIncompleteReason::Unknown),
            ),
        ] {
            let mut stream = start();
            assert!(decode(
                &mut stream,
                "message_delta",
                json!({"delta":{"stop_reason":reason}}),
            )
            .unwrap()
            .is_empty());
            assert_eq!(
                decode(&mut stream, "message_stop", json!({})).unwrap(),
                [event]
            );
        }
    }

    #[test]
    fn mismatched_sse_names_indexes_and_incomplete_lifecycles_fail() {
        let mut stream = start();
        assert!(matches!(
            stream.decode(SseEvent {
                name: Some("ping".into()),
                data: r#"{"type":"message_stop"}"#.into(),
            }),
            Err(AnthropicError::MalformedStream)
        ));
        assert!(matches!(
            decode(&mut stream, "message_stop", json!({})),
            Err(AnthropicError::Interrupted)
        ));

        assert!(start_text(&mut stream, 0, "").is_empty());
        assert!(matches!(
            decode(
                &mut stream,
                "content_block_delta",
                json!({"index":1,"delta":{"type":"text_delta","text":"misplaced"}}),
            ),
            Err(AnthropicError::MalformedStream)
        ));
        assert!(matches!(
            decode(&mut stream, "message_stop", json!({})),
            Err(AnthropicError::MalformedStream)
        ));
    }

    #[test]
    fn keeps_emitted_text_and_classifies_sanitized_stream_errors() {
        let mut stream = start();
        assert_eq!(
            start_text(&mut stream, 0, "partial"),
            [LlmEvent::TextDelta("partial".into())]
        );
        assert!(matches!(
            decode(
                &mut stream,
                "error",
                json!({"error":{"type":"overloaded_error","message":"sensitive raw provider detail"}}),
            ),
            Err(AnthropicError::Unavailable { status: 529 })
        ));
        assert!(stream.is_terminal());
        assert!(matches!(
            decode(
                &mut MessagesStream::default(),
                "error",
                json!({"error":{"type":"rate_limit_error","message":"raw limit message"}}),
            ),
            Err(AnthropicError::RateLimited { retry_after: None })
        ));
    }

    #[test]
    fn limits_total_text_bytes_across_chunks() {
        let mut stream = start();
        let text = "界".repeat(MAX_TEXT_BYTES / 3);
        assert_eq!(
            start_text(&mut stream, 0, &text),
            [LlmEvent::TextDelta(text)]
        );
        for (text, too_large) in [("ab", false), ("c", true)] {
            let result = decode(
                &mut stream,
                "content_block_delta",
                json!({"index":0,"delta":{"type":"text_delta","text":text}}),
            );
            if too_large {
                assert!(matches!(result, Err(AnthropicError::OutputTooLarge)));
            } else {
                assert_eq!(result.unwrap(), [LlmEvent::TextDelta(text.into())]);
            }
        }
    }
}
