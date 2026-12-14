//! Provider wire events and credential-safe errors. Keep server messages and
//! unrecognized payload fields out of the transcript and diagnostic surface.

use freely_stt::CloudSpeechError;
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
pub(super) struct ServerError {
    pub(super) code: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
}

impl ServerError {
    pub(super) fn classify(&self) -> CloudSpeechError {
        match self.code.as_deref() {
            Some("rate_limit_exceeded" | "insufficient_quota" | "quota_exceeded") => {
                CloudSpeechError::RateLimited
            }
            Some(
                "invalid_api_key" | "invalid_authentication" | "invalid_token" | "unauthorized",
            ) => CloudSpeechError::Authentication,
            Some("server_error" | "service_unavailable" | "engine_overloaded") => {
                CloudSpeechError::Unavailable
            }
            Some("session_expired") => CloudSpeechError::Disconnected,
            Some("invalid_audio" | "input_audio_buffer_commit_empty" | "audio_unintelligible") => {
                CloudSpeechError::InvalidAudio
            }
            _ => match self.kind.as_deref() {
                Some("authentication_error" | "permission_error") => {
                    CloudSpeechError::Authentication
                }
                Some("rate_limit_error" | "insufficient_quota") => CloudSpeechError::RateLimited,
                Some("server_error") => CloudSpeechError::Unavailable,
                _ => CloudSpeechError::Rejected,
            },
        }
    }
}

pub(super) fn session_reply(text: &str, expected: &str) -> Result<Option<Value>, CloudSpeechError> {
    let mut event: Value = serde_json::from_str(text).map_err(|_| CloudSpeechError::Protocol)?;
    match event["type"].as_str() {
        Some(kind) if kind == expected && event["session"].is_object() => {
            Ok(Some(event["session"].take()))
        }
        Some("error") => {
            let error: ServerError = serde_json::from_value(event["error"].take())
                .map_err(|_| CloudSpeechError::Protocol)?;
            Err(error.classify())
        }
        Some("session.created" | "session.updated") | None => Err(CloudSpeechError::Protocol),
        _ => Ok(None),
    }
}

#[derive(Deserialize)]
#[serde(tag = "type")]
pub(super) enum ServerEvent {
    #[serde(rename = "input_audio_buffer.committed")]
    Committed {
        event_id: Option<String>,
        item_id: String,
        previous_item_id: Option<String>,
    },
    #[serde(rename = "conversation.item.input_audio_transcription.delta")]
    Delta {
        event_id: Option<String>,
        item_id: String,
        content_index: u32,
        delta: String,
    },
    #[serde(rename = "conversation.item.input_audio_transcription.completed")]
    Completed {
        event_id: Option<String>,
        item_id: String,
        content_index: u32,
        transcript: String,
    },
    #[serde(rename = "conversation.item.input_audio_transcription.failed")]
    Failed {
        event_id: Option<String>,
        item_id: String,
        content_index: u32,
        error: ServerError,
    },
    #[serde(rename = "error")]
    Error { error: ServerError },
    #[serde(other)]
    Other,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn handshake_error_discards_provider_payload_and_keeps_failure_type() {
        let error = json!({
            "type": "error",
            "error": {
                "code": "invalid_api_key",
                "message": "private fixture text"
            }
        });
        assert_eq!(
            session_reply(&error.to_string(), "session.created"),
            Err(CloudSpeechError::Authentication)
        );
        assert_eq!(
            session_reply(r#"{"type":"error"}"#, "session.created"),
            Err(CloudSpeechError::Protocol)
        );
    }

    #[test]
    fn session_replies_enforce_stage_and_ignore_auxiliary_messages() {
        let created = r#"{"type":"session.created","session":{"id":"test"}}"#;
        assert_eq!(
            session_reply(created, "session.created"),
            Ok(Some(json!({"id":"test"})))
        );
        assert_eq!(
            session_reply(created, "session.updated"),
            Err(CloudSpeechError::Protocol)
        );
        assert_eq!(
            session_reply(r#"{"type":"session.updated"}"#, "session.updated"),
            Err(CloudSpeechError::Protocol)
        );
        assert_eq!(
            session_reply(r#"{"type":"rate_limits.updated"}"#, "session.created"),
            Ok(None)
        );
    }
}
