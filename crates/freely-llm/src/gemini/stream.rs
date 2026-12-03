use crate::sse::SseEvent;
use crate::{LlmEvent, LlmIncompleteReason, LlmUsage};
use serde::{de::IgnoredAny, Deserialize};

use super::GeminiError;

const MAX_TEXT_BYTES: usize = 128 * 1_024;

#[derive(Default)]
pub(super) struct GeminiStream {
    state: State,
    usage: LlmUsage,
    text_bytes: usize,
}

#[derive(Clone, Copy, Default)]
enum State {
    #[default]
    AwaitingCandidate,
    Receiving,
    CandidateFinished(Outcome),
    PromptBlocked(Outcome),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Complete,
    Incomplete(LlmIncompleteReason),
}

impl GeminiStream {
    pub(super) fn decode(&mut self, frame: SseEvent) -> Result<Vec<LlmEvent>, GeminiError> {
        if !frame.data.trim_start().starts_with('{') {
            return Err(GeminiError::MalformedStream);
        }
        let mut chunk: Chunk =
            serde_json::from_str(&frame.data).map_err(|_| GeminiError::MalformedStream)?;
        match frame.name.as_deref() {
            None | Some("" | "message") => {}
            Some("error") if chunk.error.is_some() => {}
            _ => return Err(GeminiError::MalformedStream),
        }
        let has_response = chunk.has_response();
        if let Some(error) = chunk.error {
            if has_response {
                return Err(GeminiError::MalformedStream);
            }
            return Err(error.classify());
        }
        if !has_response {
            return Err(GeminiError::MalformedStream);
        }

        let mut candidates = chunk.candidates.take().unwrap_or_default().into_iter();
        let candidate = candidates.next();
        if candidates.next().is_some() {
            return Err(GeminiError::MalformedStream);
        }
        let prompt_block = chunk
            .prompt_feedback
            .as_ref()
            .and_then(|feedback| feedback.block_reason.as_deref())
            .filter(|reason| !matches!(*reason, "" | "BLOCK_REASON_UNSPECIFIED"));

        let events = match (candidate, prompt_block) {
            (Some(_), Some(_)) => return Err(GeminiError::MalformedStream),
            (Some(candidate), None) => self.decode_candidate(candidate)?,
            (None, Some(reason)) => {
                let outcome = Outcome::Incomplete(if is_policy_reason(reason) {
                    LlmIncompleteReason::ContentFilter
                } else {
                    LlmIncompleteReason::Unknown
                });
                match self.state {
                    State::AwaitingCandidate => self.state = State::PromptBlocked(outcome),
                    State::PromptBlocked(previous) if previous == outcome => {}
                    _ => return Err(GeminiError::MalformedStream),
                }
                Vec::new()
            }
            (None, None) => Vec::new(),
        };
        if let Some(usage) = chunk.usage_metadata {
            self.update_usage(usage);
        }
        Ok(events)
    }

    pub(super) fn finish(self) -> Result<Vec<LlmEvent>, GeminiError> {
        let outcome = match self.state {
            State::CandidateFinished(outcome) | State::PromptBlocked(outcome) => outcome,
            _ => return Err(GeminiError::Interrupted),
        };
        let mut events = Vec::new();
        if self.usage != LlmUsage::default() {
            events.push(LlmEvent::Usage(self.usage));
        }
        events.push(match outcome {
            Outcome::Complete => LlmEvent::Completed,
            Outcome::Incomplete(reason) => LlmEvent::Incomplete(reason),
        });
        Ok(events)
    }

    fn decode_candidate(&mut self, candidate: Candidate) -> Result<Vec<LlmEvent>, GeminiError> {
        let content = candidate.content.unwrap_or_default();
        if candidate.index != 0 || content.role.as_deref().is_some_and(|role| role != "model") {
            return Err(GeminiError::MalformedStream);
        }
        let finish = candidate
            .finish_reason
            .as_deref()
            .and_then(Outcome::from_finish);
        match self.state {
            State::PromptBlocked(_) => return Err(GeminiError::MalformedStream),
            State::CandidateFinished(previous) => {
                if !content.parts.is_empty() || finish.is_some_and(|outcome| outcome != previous) {
                    return Err(GeminiError::MalformedStream);
                }
                return Ok(Vec::new());
            }
            _ => {}
        }

        let mut events = Vec::new();
        let mut text_bytes = self.text_bytes;
        for part in content.parts {
            if let Some(text) = part.visible_text()? {
                if text.len() > MAX_TEXT_BYTES - text_bytes {
                    return Err(GeminiError::OutputTooLarge);
                }
                text_bytes += text.len();
                events.push(LlmEvent::TextDelta(text));
            }
        }
        self.text_bytes = text_bytes;
        self.state = finish.map_or(State::Receiving, State::CandidateFinished);
        Ok(events)
    }

    fn update_usage(&mut self, usage: UsageMetadata) {
        // promptTokenCount already includes cachedContentTokenCount.
        self.usage.input_tokens = usage.prompt_token_count.or(self.usage.input_tokens);
        self.usage.output_tokens = usage.candidates_token_count.or(self.usage.output_tokens);
        self.usage.total_tokens = usage.total_token_count.or(self.usage.total_tokens);
        self.usage.cached_input_tokens = usage
            .cached_content_token_count
            .or(self.usage.cached_input_tokens);
        self.usage.reasoning_tokens = usage.thoughts_token_count.or(self.usage.reasoning_tokens);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;

    fn decode(stream: &mut GeminiStream, data: Value) -> Result<Vec<LlmEvent>, GeminiError> {
        stream.decode(SseEvent {
            name: None,
            data: data.to_string(),
        })
    }

    #[test]
    fn emits_only_visible_text_then_latest_usage_and_completion_at_eof() {
        let mut stream = GeminiStream::default();
        assert_eq!(
            decode(
                &mut stream,
                json!({
                    "responseId": "synthetic-response",
                    "candidates": [{"content":{"role":"model","parts":[
                        {"text":"Скрытый ход мысли","thought":true},
                        {"functionCall":{"name":"ignored","args":{"text":"private"}}},
                        {"inlineData":{"mimeType":"image/png","data":"fixture"}},
                        {"text":"Видимый ","thoughtSignature":"opaque"},
                        {"text":"ответ"}
                    ]}}],
                    "usageMetadata":{"promptTokenCount":35,"cachedContentTokenCount":14,"candidatesTokenCount":1}
                }),
            )
            .unwrap(),
            [
                LlmEvent::TextDelta("Видимый ".into()),
                LlmEvent::TextDelta("ответ".into()),
            ]
        );
        assert_eq!(
            decode(
                &mut stream,
                json!({"candidates":[{"index":0,"content":{"parts":[{"text":"."}]},"finishReason":"STOP"}]}),
            )
            .unwrap(),
            [LlmEvent::TextDelta(".".into())]
        );
        assert!(decode(
            &mut stream,
            json!({"candidates":[{"index":0,"citationMetadata":{"citations":[]}}]}),
        )
        .unwrap()
        .is_empty());
        assert!(decode(
            &mut stream,
            json!({"usageMetadata":{"candidatesTokenCount":4,"thoughtsTokenCount":6,"totalTokenCount":45}}),
        )
        .unwrap()
        .is_empty());
        assert_eq!(
            stream.finish().unwrap(),
            [
                LlmEvent::Usage(LlmUsage {
                    input_tokens: Some(35),
                    output_tokens: Some(4),
                    total_tokens: Some(45),
                    cached_input_tokens: Some(14),
                    reasoning_tokens: Some(6),
                }),
                LlmEvent::Completed
            ]
        );
    }

    #[test]
    fn explicit_reasons_map_to_completed_or_incomplete() {
        for (reason, expected) in [
            ("STOP", LlmEvent::Completed),
            (
                "MAX_TOKENS",
                LlmEvent::Incomplete(LlmIncompleteReason::OutputLimit),
            ),
            (
                "CONTINUATION",
                LlmEvent::Incomplete(LlmIncompleteReason::OutputLimit),
            ),
            (
                "SAFETY",
                LlmEvent::Incomplete(LlmIncompleteReason::ContentFilter),
            ),
            (
                "RECITATION",
                LlmEvent::Incomplete(LlmIncompleteReason::ContentFilter),
            ),
            (
                "BLOCKLIST",
                LlmEvent::Incomplete(LlmIncompleteReason::ContentFilter),
            ),
            (
                "PROHIBITED_CONTENT",
                LlmEvent::Incomplete(LlmIncompleteReason::ContentFilter),
            ),
            (
                "SPII",
                LlmEvent::Incomplete(LlmIncompleteReason::ContentFilter),
            ),
            (
                "UNEXPECTED_TOOL_CALL",
                LlmEvent::Incomplete(LlmIncompleteReason::Unknown),
            ),
            (
                "FUTURE_REASON",
                LlmEvent::Incomplete(LlmIncompleteReason::Unknown),
            ),
        ] {
            let mut stream = GeminiStream::default();
            assert!(decode(
                &mut stream,
                json!({"candidates":[{"finishReason":reason,"continuationToken":"never replayed"}]}),
            )
            .unwrap()
            .is_empty());
            assert_eq!(stream.finish().unwrap(), [expected]);
        }
    }

    #[test]
    fn prompt_feedback_block_finishes_without_a_candidate() {
        for (reason, result) in [
            ("SAFETY", LlmIncompleteReason::ContentFilter),
            ("IMAGE_SAFETY", LlmIncompleteReason::ContentFilter),
            ("OTHER", LlmIncompleteReason::Unknown),
        ] {
            let mut stream = GeminiStream::default();
            assert!(decode(
                &mut stream,
                json!({"candidates":[],"promptFeedback":{"blockReason":reason}}),
            )
            .unwrap()
            .is_empty());
            assert_eq!(stream.finish().unwrap(), [LlmEvent::Incomplete(result)]);
        }

        let mut stream = GeminiStream::default();
        assert!(matches!(
            decode(
                &mut stream,
                json!({"candidates":[{"finishReason":"STOP"}],"promptFeedback":{"blockReason":"BLOCKLIST"}}),
            ),
            Err(GeminiError::MalformedStream)
        ));
    }

    #[test]
    fn missing_terminal_reason_is_an_interruption_even_after_visible_text() {
        let mut stream = GeminiStream::default();
        for finish_reason in ["", "FINISH_REASON_UNSPECIFIED"] {
            assert_eq!(
                decode(
                    &mut stream,
                    json!({"candidates":[{"finishReason":finish_reason,"content":{"parts":[{"text":"partial"}]}}]}),
                )
                .unwrap(),
                [LlmEvent::TextDelta("partial".into())]
            );
        }
        assert!(matches!(stream.finish(), Err(GeminiError::Interrupted)));
    }

    #[test]
    fn rejects_additional_output_after_finish_and_invalid_envelopes() {
        let mut stream = GeminiStream::default();
        for data in [
            json!({}),
            json!([{"candidates":[]}]),
            json!({"candidates":[{},{}]}),
            json!({"candidates":[{"index":1}]}),
            json!({"candidates":[{"index":-1}]}),
            json!({"candidates":[{"content":{"role":"user","parts":[{"text":"echo"}]}}]}),
            json!({"candidates":[{"content":{"parts":[{"text":"mixed","toolCall":{}}]}}]}),
            json!({"candidates":[],"error":{"code":429}}),
        ] {
            assert!(matches!(
                decode(&mut stream, data),
                Err(GeminiError::MalformedStream)
            ));
        }
        decode(&mut stream, json!({"candidates":[{"finishReason":"STOP"}]})).unwrap();
        for data in [
            json!({"candidates":[{"finishReason":"MAX_TOKENS"}]}),
            json!({"candidates":[{"content":{"parts":[{"text":"late"}]}}]}),
            json!({"candidates":[{"content":{"parts":[{"thought":true,"text":"hidden late"}]}}]}),
            json!({"candidates":[{"content":{"parts":[{"functionResponse":{}}]}}]}),
        ] {
            assert!(matches!(
                decode(&mut stream, data),
                Err(GeminiError::MalformedStream)
            ));
        }
    }

    #[test]
    fn classifies_remote_failure_without_using_provider_message() {
        let mut stream = GeminiStream::default();
        for (body, expected_status) in [
            (json!({"code":403,"message":"credential detail"}), 403),
            (
                json!({"status":"UNAUTHENTICATED","message":"credential detail"}),
                401,
            ),
        ] {
            assert!(matches!(
                stream.decode(SseEvent {
                    name: Some("error".into()),
                    data: json!({"error":body}).to_string()
                }),
                Err(GeminiError::Unauthorized { status }) if status == expected_status
            ));
        }
        assert!(matches!(
            decode(
                &mut stream,
                json!({"error":{"code":429,"message":"quota details"}})
            ),
            Err(GeminiError::RateLimited { retry_after: None })
        ));
        assert!(matches!(
            decode(
                &mut stream,
                json!({"error":{"status":"UNAVAILABLE","message":"internal ID"}})
            ),
            Err(GeminiError::Unavailable { status: 503 })
        ));
        assert!(matches!(
            decode(
                &mut stream,
                json!({"error":{"code":400,"message":"server rejects input"}})
            ),
            Err(GeminiError::ProviderFailure)
        ));
        assert!(matches!(
            decode(&mut stream, json!({"error":{}})),
            Err(GeminiError::MalformedStream)
        ));
    }

    #[test]
    fn caps_visible_text_by_utf8_bytes_across_frames() {
        let mut stream = GeminiStream::default();
        let text = "界".repeat(MAX_TEXT_BYTES / 3);
        let first = decode(
            &mut stream,
            json!({"candidates":[{"content":{"parts":[{"text":text}]}}]}),
        )
        .unwrap();
        assert_eq!(first, [LlmEvent::TextDelta(text)]);

        assert_eq!(
            decode(
                &mut stream,
                json!({"candidates":[{"content":{"parts":[{"text":"ab"}]}}]}),
            )
            .unwrap(),
            [LlmEvent::TextDelta("ab".into())]
        );
        assert!(matches!(
            decode(
                &mut stream,
                json!({"candidates":[{"content":{"parts":[{"text":"c"}]}}]}),
            ),
            Err(GeminiError::OutputTooLarge)
        ));
    }
}

impl Outcome {
    fn from_finish(reason: &str) -> Option<Self> {
        let outcome = match reason {
            "" | "FINISH_REASON_UNSPECIFIED" => return None,
            "STOP" => Self::Complete,
            "MAX_TOKENS" | "CONTINUATION" => Self::Incomplete(LlmIncompleteReason::OutputLimit),
            reason if is_policy_reason(reason) => {
                Self::Incomplete(LlmIncompleteReason::ContentFilter)
            }
            _ => Self::Incomplete(LlmIncompleteReason::Unknown),
        };
        Some(outcome)
    }
}

fn is_policy_reason(reason: &str) -> bool {
    matches!(
        reason,
        "SAFETY"
            | "RECITATION"
            | "BLOCKLIST"
            | "PROHIBITED_CONTENT"
            | "SPII"
            | "IMAGE_SAFETY"
            | "IMAGE_PROHIBITED_CONTENT"
            | "IMAGE_RECITATION"
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Chunk {
    candidates: Option<Vec<Candidate>>,
    prompt_feedback: Option<PromptFeedback>,
    usage_metadata: Option<UsageMetadata>,
    model_version: Option<String>,
    response_id: Option<String>,
    model_status: Option<IgnoredAny>,
    error: Option<RemoteError>,
}

impl Chunk {
    fn has_response(&self) -> bool {
        self.candidates.is_some()
            || self.prompt_feedback.is_some()
            || self.usage_metadata.is_some()
            || self.model_version.is_some()
            || self.response_id.is_some()
            || self.model_status.is_some()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Candidate {
    #[serde(default)]
    index: usize,
    content: Option<Content>,
    finish_reason: Option<String>,
}

#[derive(Default, Deserialize)]
struct Content {
    role: Option<String>,
    #[serde(default)]
    parts: Vec<Part>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Part {
    text: Option<String>,
    #[serde(default)]
    thought: bool,
    inline_data: Option<IgnoredAny>,
    file_data: Option<IgnoredAny>,
    function_call: Option<IgnoredAny>,
    function_response: Option<IgnoredAny>,
    executable_code: Option<IgnoredAny>,
    code_execution_result: Option<IgnoredAny>,
    tool_call: Option<IgnoredAny>,
    tool_response: Option<IgnoredAny>,
}

impl Part {
    fn visible_text(self) -> Result<Option<String>, GeminiError> {
        let non_text_payloads = [
            self.inline_data,
            self.file_data,
            self.function_call,
            self.function_response,
            self.executable_code,
            self.code_execution_result,
            self.tool_call,
            self.tool_response,
        ]
        .into_iter()
        .filter(Option::is_some)
        .count();
        if non_text_payloads > 1 || (self.text.is_some() && non_text_payloads != 0) {
            return Err(GeminiError::MalformedStream);
        }
        Ok(self.text.filter(|text| !self.thought && !text.is_empty()))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PromptFeedback {
    block_reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UsageMetadata {
    prompt_token_count: Option<usize>,
    candidates_token_count: Option<usize>,
    total_token_count: Option<usize>,
    cached_content_token_count: Option<usize>,
    thoughts_token_count: Option<usize>,
}

#[derive(Deserialize)]
struct RemoteError {
    code: Option<u16>,
    status: Option<String>,
}

impl RemoteError {
    fn classify(&self) -> GeminiError {
        let status = self.status.as_deref().filter(|status| !status.is_empty());
        let code = match (self.code, status) {
            (Some(code), _) => code,
            (None, Some("UNAUTHENTICATED")) => 401,
            (None, Some("PERMISSION_DENIED")) => 403,
            (None, Some("RESOURCE_EXHAUSTED")) => 429,
            (None, Some("INTERNAL")) => 500,
            (None, Some("UNAVAILABLE")) => 503,
            (None, Some("DEADLINE_EXCEEDED")) => 504,
            (None, Some(_)) => return GeminiError::ProviderFailure,
            (None, None) => return GeminiError::MalformedStream,
        };
        match code {
            401 | 403 => GeminiError::Unauthorized { status: code },
            429 => GeminiError::RateLimited { retry_after: None },
            500..=599 => GeminiError::Unavailable { status: code },
            _ => GeminiError::ProviderFailure,
        }
    }
}
