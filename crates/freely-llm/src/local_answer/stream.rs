use super::{check_status, has_content_type, LocalAnswerError, MAX_TEXT_BYTES};
use crate::jobs::RequestOutput;
use crate::sse::{SseEvent, SseParser};
use crate::types::{LlmError, LlmEvent, LlmIncompleteReason, LlmUsage};
use serde::Deserialize;
use serde_json::Value;
use std::time::Duration;
use tokio::time::{timeout_at, Instant};

const MAX_WIRE_BYTES: usize = 4 * 1_024 * 1_024;
const FIRST_OUTPUT: Duration = Duration::from_secs(10);
const INACTIVITY: Duration = Duration::from_secs(15);

pub(super) async fn receive(
    http: reqwest::RequestBuilder,
    output: &RequestOutput,
) -> Result<(), LlmError> {
    let first_deadline = Instant::now() + FIRST_OUTPUT;
    let mut response = timeout_at(first_deadline, http.send())
        .await
        .map_err(|_| LocalAnswerError::TimedOut)?
        .map_err(LocalAnswerError::from_request_error)?;
    check_status(&response)?;
    if !has_content_type(&response, "text/event-stream") {
        return Err(LocalAnswerError::MalformedStream.into());
    }
    let mut parser = SseParser::default();
    let mut chat = ChatStream::default();
    let mut total_bytes = 0;
    let mut first_text = false;
    loop {
        let mut deadline = Instant::now() + INACTIVITY;
        if !first_text {
            deadline = deadline.min(first_deadline);
        }
        let Some(chunk) = timeout_at(deadline, response.chunk())
            .await
            .map_err(|_| LocalAnswerError::TimedOut)?
            .map_err(LocalAnswerError::from_request_error)?
        else {
            break;
        };
        output.check_cancelled()?;
        if chunk.len() > MAX_WIRE_BYTES - total_bytes {
            return Err(LocalAnswerError::MalformedStream.into());
        }
        total_bytes += chunk.len();
        for byte in chunk {
            let event = parser
                .append_byte(byte)
                .map_err(|_| LocalAnswerError::MalformedStream)?;
            if let Some(event) = event {
                for event in chat.decode(event)? {
                    if let LlmEvent::TextDelta(text) = &event {
                        first_text |= !text.trim().is_empty();
                    }
                    output
                        .emit(event)
                        .map_err(LocalAnswerError::from_job_error)?;
                }
                if chat.done {
                    return Ok(());
                }
            }
        }
    }
    parser
        .finish()
        .map_err(|_| LocalAnswerError::MalformedStream)?;
    Err(LocalAnswerError::Interrupted.into())
}

#[derive(Default)]
struct ChatStream {
    finish: Option<LlmEvent>,
    done: bool,
    text_bytes: usize,
}

impl ChatStream {
    fn decode(&mut self, event: SseEvent) -> Result<Vec<LlmEvent>, LocalAnswerError> {
        if event.name.as_deref().is_some_and(|name| name != "message") {
            return Err(LocalAnswerError::MalformedStream);
        }
        if event.data == "[DONE]" {
            self.done = true;
            return self
                .finish
                .take()
                .map(|event| vec![event])
                .ok_or(LocalAnswerError::Interrupted);
        }
        let chunk: Chunk =
            serde_json::from_str(&event.data).map_err(|_| LocalAnswerError::MalformedStream)?;
        if chunk.error.is_some() || chunk.choices.len() > 1 {
            return Err(LocalAnswerError::MalformedStream);
        }
        let mut events = Vec::new();
        if let Some(choice) = chunk.choices.into_iter().next() {
            if choice.index != 0
                || self.finish.is_some()
                || choice.delta.function_call.is_some()
                || choice
                    .delta
                    .tool_calls
                    .as_ref()
                    .is_some_and(|calls| !calls.is_empty())
            {
                return Err(LocalAnswerError::MalformedStream);
            }
            if let Some(text) = choice.delta.content.filter(|text| !text.is_empty()) {
                if text.len() > MAX_TEXT_BYTES - self.text_bytes {
                    return Err(LocalAnswerError::OutputTooLarge);
                }
                self.text_bytes += text.len();
                events.push(LlmEvent::TextDelta(text));
            }
            if let Some(reason) = choice.finish_reason.as_deref() {
                self.finish = Some(match reason {
                    "stop" => LlmEvent::Completed,
                    "length" => LlmEvent::Incomplete(LlmIncompleteReason::OutputLimit),
                    "content_filter" => LlmEvent::Incomplete(LlmIncompleteReason::ContentFilter),
                    _ => return Err(LocalAnswerError::MalformedStream),
                });
            }
        }
        if let Some(usage) = chunk.usage {
            events.push(LlmEvent::Usage(LlmUsage {
                input_tokens: usage.prompt_tokens,
                output_tokens: usage.completion_tokens,
                total_tokens: usage.total_tokens,
                cached_input_tokens: usage
                    .prompt_tokens_details
                    .and_then(|detail| detail.cached_tokens),
                reasoning_tokens: usage
                    .completion_tokens_details
                    .and_then(|detail| detail.reasoning_tokens),
            }));
        }
        Ok(events)
    }
}

#[derive(Deserialize)]
struct Chunk {
    choices: Vec<Choice>,
    usage: Option<Usage>,
    error: Option<Value>,
}

#[derive(Deserialize)]
struct Choice {
    index: usize,
    delta: Delta,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct Delta {
    content: Option<String>,
    function_call: Option<Value>,
    tool_calls: Option<Vec<Value>>,
}

#[derive(Deserialize)]
struct Usage {
    prompt_tokens: Option<usize>,
    completion_tokens: Option<usize>,
    total_tokens: Option<usize>,
    prompt_tokens_details: Option<PromptDetails>,
    completion_tokens_details: Option<CompletionDetails>,
}

#[derive(Deserialize)]
struct PromptDetails {
    cached_tokens: Option<usize>,
}

#[derive(Deserialize)]
struct CompletionDetails {
    reasoning_tokens: Option<usize>,
}
