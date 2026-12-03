use crate::jobs::RequestOutput;
use crate::sse::{SseEvent, SseParser};
use crate::types::{LlmError, LlmEvent, LlmIncompleteReason, LlmRequest, LlmUsage};
use freely_storage::valid_local_model_id;
use reqwest::Response;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;
use tokio::time::{timeout, timeout_at, Instant};

const MAX_METADATA_BYTES: usize = 1_024 * 1_024;
const MAX_WIRE_BYTES: usize = 4 * 1_024 * 1_024;
const MAX_TEXT_BYTES: usize = 128 * 1_024;
const INACTIVITY: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum NamedChatProfile {
    DeepSeek,
    Mistral,
    Groq,
    OpenRouter,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChatWire {
    Loopback,
    Custom,
    Named(NamedChatProfile),
}

pub(crate) enum ChatError {
    InvalidConfiguration,
    UnsupportedImage,
    ContextTooLarge,
    TimedOut,
    Network,
    HttpStatus(u16),
    MalformedResponse,
    MalformedStream,
    Interrupted,
    OutputTooLarge,
    ReflectedCredential,
    UnexpectedModel,
    Job(LlmError),
}

impl ChatError {
    fn from_http(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            Self::TimedOut
        } else {
            Self::Network
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct CompatibleModels<T = CompatibleModel> {
    pub(crate) data: Vec<T>,
}

#[derive(Deserialize)]
pub(crate) struct CompatibleModel {
    pub(crate) id: String,
}

fn check_status(response: &Response) -> Result<(), ChatError> {
    if response.status() == reqwest::StatusCode::OK {
        Ok(())
    } else {
        Err(ChatError::HttpStatus(response.status().as_u16()))
    }
}

fn has_content_type(response: &Response, expected: &str) -> bool {
    response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|header| header.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case(expected))
}

pub(crate) async fn bounded_json<T: DeserializeOwned>(
    http: reqwest::RequestBuilder,
) -> Result<T, ChatError> {
    timeout(Duration::from_secs(10), async {
        let mut response = http.send().await.map_err(ChatError::from_http)?;
        check_status(&response)?;
        if !has_content_type(&response, "application/json")
            || response
                .content_length()
                .is_some_and(|len| len > MAX_METADATA_BYTES as u64)
        {
            return Err(ChatError::MalformedResponse);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(ChatError::from_http)? {
            if chunk.len() > MAX_METADATA_BYTES - bytes.len() {
                return Err(ChatError::MalformedResponse);
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| ChatError::MalformedResponse)
    })
    .await
    .map_err(|_| ChatError::TimedOut)?
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: [ChatMessage<'a>; 2],
    #[serde(flatten)]
    output_limit: OutputLimit,
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<OpenRouterRouting>,
}

#[derive(Serialize)]
struct ChatMessage<'a> {
    role: &'static str,
    content: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum OutputLimit {
    MaxTokens(usize),
    MaxCompletionTokens(usize),
}

#[derive(Serialize)]
struct OpenRouterRouting {
    allow_fallbacks: bool,
}

pub(crate) fn encode(
    wire: ChatWire,
    model: &str,
    request: &LlmRequest,
    output_limit: usize,
    context_limit: usize,
) -> Result<Vec<u8>, ChatError> {
    if request.image.is_some() {
        return Err(ChatError::UnsupportedImage);
    }
    if !valid_local_model_id(model) || !(1..=32_768).contains(&output_limit) || context_limit == 0 {
        return Err(ChatError::InvalidConfiguration);
    }
    let text_bytes = request
        .trusted_instructions
        .len()
        .saturating_add(request.selected_context.len());
    let input_tokens = request.estimated_input_tokens.max(text_bytes.div_ceil(4));
    if request.estimated_input_tokens == 0
        || request.selected_context.trim().is_empty()
        || text_bytes > MAX_TEXT_BYTES
        || input_tokens > 16_000
        || input_tokens + output_limit + 1_024 > context_limit
    {
        return Err(ChatError::ContextTooLarge);
    }
    let completion_limit = matches!(
        wire,
        ChatWire::Named(NamedChatProfile::Groq | NamedChatProfile::OpenRouter)
    );
    let request = ChatRequest {
        model,
        messages: [
            ChatMessage {
                role: "system",
                content: &request.trusted_instructions,
            },
            ChatMessage {
                role: "user",
                content: &request.selected_context,
            },
        ],
        output_limit: if completion_limit {
            OutputLimit::MaxCompletionTokens(output_limit)
        } else {
            OutputLimit::MaxTokens(output_limit)
        },
        stream: true,
        provider: (wire == ChatWire::Named(NamedChatProfile::OpenRouter)).then_some(
            OpenRouterRouting {
                allow_fallbacks: false,
            },
        ),
    };
    serde_json::to_vec(&request).map_err(|_| ChatError::InvalidConfiguration)
}

pub(crate) async fn receive(
    wire: ChatWire,
    http: reqwest::RequestBuilder,
    output: &RequestOutput,
    key: Option<&str>,
    expected_model: Option<&str>,
    cold_start_window: Option<Duration>,
) -> Result<(), ChatError> {
    let first_deadline = Instant::now()
        + cold_start_window.unwrap_or_else(|| {
            Duration::from_secs(if wire == ChatWire::Loopback { 10 } else { 20 })
        });
    let mut response = timeout_at(first_deadline, http.send())
        .await
        .map_err(|_| ChatError::TimedOut)?
        .map_err(ChatError::from_http)?;
    check_status(&response)?;
    if !has_content_type(&response, "text/event-stream") {
        return Err(ChatError::MalformedStream);
    }
    let mut parser = SseParser::default();
    let mut chat = ChatStream::default();
    let mut secret = key.filter(|value| !value.is_empty()).map(KeyFence::new);
    let mut total_bytes = 0;
    let mut first_text = false;
    loop {
        let idle_deadline = Instant::now() + INACTIVITY;
        let deadline = if first_text {
            idle_deadline
        } else if cold_start_window.is_some() {
            // Cold model startup may be silent until the first visible text.
            first_deadline
        } else {
            idle_deadline.min(first_deadline)
        };
        let Some(chunk) = timeout_at(deadline, response.chunk())
            .await
            .map_err(|_| ChatError::TimedOut)?
            .map_err(ChatError::from_http)?
        else {
            break;
        };
        output.check_cancelled().map_err(ChatError::Job)?;
        if chunk.len() > MAX_WIRE_BYTES - total_bytes {
            return Err(ChatError::MalformedStream);
        }
        total_bytes += chunk.len();
        for byte in chunk {
            let event = parser
                .append_byte(byte)
                .map_err(|_| ChatError::MalformedStream)?;
            if let Some(event) = event {
                for event in chat.decode(wire, event, expected_model)? {
                    if chat.done {
                        if let Some(fence) = secret.as_mut() {
                            let tail = std::mem::take(&mut fence.pending);
                            if !tail.is_empty() {
                                output
                                    .emit(LlmEvent::TextDelta(tail))
                                    .map_err(ChatError::Job)?;
                            }
                        }
                    }
                    let event = match event {
                        LlmEvent::TextDelta(mut text) => {
                            if let Some(fence) = secret.as_mut() {
                                text = fence.push(text)?;
                            }
                            if text.is_empty() {
                                continue;
                            }
                            first_text |= !text.trim().is_empty();
                            LlmEvent::TextDelta(text)
                        }
                        other => other,
                    };
                    output.emit(event).map_err(ChatError::Job)?;
                }
                if chat.done {
                    return Ok(());
                }
            }
        }
    }
    parser.finish().map_err(|_| ChatError::MalformedStream)?;
    Err(ChatError::Interrupted)
}

#[derive(Default)]
struct ChatStream {
    finish: Option<Finish>,
    openrouter_repeated_finish: bool,
    done: bool,
    text_bytes: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Finish {
    Stop,
    Incomplete(LlmIncompleteReason),
}

impl Finish {
    fn parse(wire: ChatWire, reason: &str) -> Result<Self, ChatError> {
        match (wire, reason) {
            (_, "stop") => Ok(Self::Stop),
            (_, "length") | (ChatWire::Named(NamedChatProfile::Mistral), "model_length") => {
                Ok(Self::Incomplete(LlmIncompleteReason::OutputLimit))
            }
            (_, "content_filter") => Ok(Self::Incomplete(LlmIncompleteReason::ContentFilter)),
            (
                ChatWire::Named(NamedChatProfile::DeepSeek),
                "aborted" | "insufficient_system_resource",
            )
            | (
                ChatWire::Named(NamedChatProfile::Mistral | NamedChatProfile::OpenRouter),
                "error",
            ) => Err(ChatError::Interrupted),
            _ => Err(ChatError::MalformedStream),
        }
    }

    fn event(self) -> LlmEvent {
        match self {
            Self::Stop => LlmEvent::Completed,
            Self::Incomplete(reason) => LlmEvent::Incomplete(reason),
        }
    }
}

impl ChatStream {
    fn decode(
        &mut self,
        wire: ChatWire,
        event: SseEvent,
        expected_model: Option<&str>,
    ) -> Result<Vec<LlmEvent>, ChatError> {
        if event.name.as_deref().is_some_and(|name| name != "message") {
            return Err(ChatError::MalformedStream);
        }
        if event.data == "[DONE]" {
            let finish = self.finish.ok_or(ChatError::Interrupted)?;
            self.done = true;
            return Ok(vec![finish.event()]);
        }
        let chunk: Chunk =
            serde_json::from_str(&event.data).map_err(|_| ChatError::MalformedStream)?;
        if let Some(expected_model) = expected_model {
            if chunk.model.as_ref().and_then(Value::as_str) != Some(expected_model) {
                return Err(ChatError::UnexpectedModel);
            }
        }
        let groq = if wire == ChatWire::Named(NamedChatProfile::Groq) {
            chunk.x_groq
        } else {
            None
        };
        if chunk.error.is_some() || groq.as_ref().is_some_and(|extra| extra.error.is_some()) {
            return Err(if wire == ChatWire::Loopback {
                ChatError::MalformedStream
            } else {
                ChatError::Interrupted
            });
        }
        let choices = chunk.choices.ok_or(ChatError::MalformedStream)?;
        if choices.len() > 1 {
            return Err(ChatError::MalformedStream);
        }
        let usage = chunk.usage.or_else(|| groq.and_then(|extra| extra.usage));
        let mut events = Vec::new();
        if let Some(choice) = choices.into_iter().next() {
            if choice.index != 0
                || choice.delta.function_call.is_some()
                || choice
                    .delta
                    .tool_calls
                    .as_ref()
                    .is_some_and(|calls| !calls.is_empty())
            {
                return Err(ChatError::MalformedStream);
            }
            let text = choice
                .delta
                .content
                .map(|content| content.visible_text(wire))
                .transpose()?
                .unwrap_or_default();
            let finish = choice
                .finish_reason
                .as_deref()
                .map(|reason| Finish::parse(wire, reason))
                .transpose()?;
            if let Some(previous) = self.finish {
                if wire != ChatWire::Named(NamedChatProfile::OpenRouter)
                    || self.openrouter_repeated_finish
                    || finish != Some(previous)
                    || !text.is_empty()
                    || usage.is_none()
                {
                    return Err(ChatError::MalformedStream);
                }
                self.openrouter_repeated_finish = true;
            }
            if !text.is_empty() {
                if text.len() > MAX_TEXT_BYTES - self.text_bytes {
                    return Err(ChatError::OutputTooLarge);
                }
                self.text_bytes += text.len();
                events.push(LlmEvent::TextDelta(text));
            }
            if let Some(finish) = finish {
                self.finish = Some(finish);
            }
        }
        if let Some(usage) = usage {
            events.push(LlmEvent::Usage(usage.into()));
        }
        Ok(events)
    }
}

#[derive(Deserialize)]
struct Chunk {
    model: Option<Value>,
    choices: Option<Vec<Choice>>,
    usage: Option<Usage>,
    error: Option<Value>,
    x_groq: Option<GroqFields>,
}

#[derive(Deserialize)]
struct GroqFields {
    error: Option<Value>,
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Choice {
    index: usize,
    delta: Delta,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct Delta {
    content: Option<Content>,
    function_call: Option<Value>,
    tool_calls: Option<Vec<Value>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Content {
    Text(String),
    Parts(Vec<ContentPart>),
}

#[derive(Deserialize)]
struct ContentPart {
    #[serde(rename = "type")]
    kind: String,
    text: Option<String>,
}

impl Content {
    fn visible_text(self, wire: ChatWire) -> Result<String, ChatError> {
        match self {
            Self::Text(text) => Ok(text),
            Self::Parts(parts) if wire == ChatWire::Named(NamedChatProfile::Mistral) => {
                let mut text = String::new();
                for part in parts.into_iter().filter(|part| part.kind == "text") {
                    text.push_str(&part.text.ok_or(ChatError::MalformedStream)?);
                }
                Ok(text)
            }
            Self::Parts(_) => Err(ChatError::MalformedStream),
        }
    }
}

#[derive(Deserialize)]
struct Usage {
    prompt_tokens: Option<usize>,
    completion_tokens: Option<usize>,
    total_tokens: Option<usize>,
    prompt_cache_hit_tokens: Option<usize>,
    prompt_tokens_details: Option<PromptDetails>,
    completion_tokens_details: Option<CompletionDetails>,
}

impl From<Usage> for LlmUsage {
    fn from(usage: Usage) -> Self {
        Self {
            input_tokens: usage.prompt_tokens,
            output_tokens: usage.completion_tokens,
            total_tokens: usage.total_tokens,
            cached_input_tokens: usage
                .prompt_tokens_details
                .and_then(|detail| detail.cached_tokens)
                .or(usage.prompt_cache_hit_tokens),
            reasoning_tokens: usage
                .completion_tokens_details
                .and_then(|detail| detail.reasoning_tokens),
        }
    }
}

#[derive(Deserialize)]
struct PromptDetails {
    cached_tokens: Option<usize>,
}

#[derive(Deserialize)]
struct CompletionDetails {
    reasoning_tokens: Option<usize>,
}

/// Holds only the trailing possible key prefix so splitting across deltas cannot expose a key.
struct KeyFence<'a> {
    key: &'a [u8],
    prefix: Vec<usize>,
    pending: String,
}

impl<'a> KeyFence<'a> {
    fn new(key: &'a str) -> Self {
        let key = key.as_bytes();
        let mut prefix = vec![0; key.len()];
        for index in 1..key.len() {
            prefix[index] = Self::advance(key, &prefix, prefix[index - 1], key[index]);
        }
        Self {
            key,
            prefix,
            pending: String::new(),
        }
    }

    fn advance(key: &[u8], prefix: &[usize], mut matched: usize, byte: u8) -> usize {
        while matched > 0 && key[matched] != byte {
            matched = prefix[matched - 1];
        }
        matched + usize::from(key[matched] == byte)
    }

    fn push(&mut self, text: String) -> Result<String, ChatError> {
        let mut matched = self.pending.len();
        for byte in text.bytes() {
            matched = Self::advance(self.key, &self.prefix, matched, byte);
            if matched == self.key.len() {
                return Err(ChatError::ReflectedCredential);
            }
        }
        let mut safe = std::mem::take(&mut self.pending);
        safe.push_str(&text);
        // Both inputs are UTF-8, and any matching suffix starts with the key's first
        // byte, so its start is also a character boundary.
        let visible = safe.len() - matched;
        self.pending = safe.split_off(visible);
        Ok(safe)
    }
}
