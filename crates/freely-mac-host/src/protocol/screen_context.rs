use super::AnswerGenerationId;
use serde::{Deserialize, Serialize};
use std::fmt;

pub const MAX_SCREEN_PREVIEW_PNG_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenContextRoute {
    pub session_id: String,
    pub provider: String,
    pub model: String,
}

#[derive(Serialize, Deserialize)]
pub struct ScreenContextRequest {
    pub request_id: u64,
    pub route: ScreenContextRoute,
    pub action: ScreenContextAction,
}

impl fmt::Debug for ScreenContextRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScreenContextRequest")
            .field("request_id", &self.request_id)
            .finish_non_exhaustive()
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenContextAction {
    List,
    RequestPermission,
    Preview {
        source_id: String,
        display_crop: Option<[i32; 4]>,
    },
    SendOnce {
        preview_id: String,
        question: String,
    },
    RetryOnce {
        preview_id: String,
        generation: AnswerGenerationId,
    },
    EnableAutomatic {
        preview_id: String,
    },
    Revoke,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ScreenContextReply {
    pub request_id: u64,
    pub route: ScreenContextRoute,
    pub result: Result<ScreenContextData, ScreenContextFailure>,
}

impl fmt::Debug for ScreenContextReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScreenContextReply")
            .field("request_id", &self.request_id)
            .field("failure", &self.result.as_ref().err())
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenContextData {
    Sources(Vec<ScreenContextSource>),
    PermissionGranted,
    Preview(ScreenContextPreview),
    Sent,
    AutomaticEnabled,
    Revoked,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ScreenContextSource {
    pub id: String,
    pub label: String,
    pub is_display: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_size_points: Option<[u32; 2]>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ScreenContextPreview {
    pub preview_id: String,
    pub source_id: String,
    pub width: u32,
    pub height: u32,
    pub png_base64: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenContextFailure {
    Unavailable,
    PermissionRequired,
    SourceUnavailable,
    PreviewTooLarge,
    Stale,
    EmptyQuestion,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{read_message, write_message, SessionEvent};

    #[test]
    fn preview_fits_the_ipc_budget_and_debug_omits_pixels() {
        let preview = ScreenContextPreview {
            preview_id: "preview-fixture".into(),
            source_id: "window:100:20".into(),
            width: 520,
            height: 360,
            png_base64: "A".repeat(MAX_SCREEN_PREVIEW_PNG_BYTES.div_ceil(3) * 4),
        };
        let reply = ScreenContextReply {
            request_id: 2,
            route: ScreenContextRoute {
                session_id: "session-fixture".into(),
                provider: "OpenAI".into(),
                model: "exact-model".into(),
            },
            result: Ok(ScreenContextData::Preview(preview)),
        };
        let event = SessionEvent::ScreenContext {
            panel_revision: 7,
            reply,
        };
        let mut frame = Vec::new();
        write_message(&mut frame, &event).unwrap();
        let parsed = read_message::<SessionEvent>(&mut &frame[..]).unwrap();
        assert!(matches!(
            &parsed,
            Some(SessionEvent::ScreenContext { panel_revision: 7, reply })
                if matches!(&reply.result, Ok(ScreenContextData::Preview(image))
                    if image.preview_id == "preview-fixture"
                    && image.png_base64.len() == MAX_SCREEN_PREVIEW_PNG_BYTES.div_ceil(3) * 4)
        ));
        let description = format!("{parsed:?}");
        assert!(!description.contains("AAAA"));
        assert!(!description.contains("preview-fixture"));
        assert!(!description.contains("exact-model"));
    }
}
