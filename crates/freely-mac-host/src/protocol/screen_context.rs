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
    Revoke,
}

#[derive(Serialize, Deserialize)]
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

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenContextData {
    Sources(Vec<ScreenContextSource>),
    PermissionGranted,
    Preview(ScreenContextPreview),
    Sent,
    Revoked,
}

#[derive(Serialize, Deserialize)]
pub struct ScreenContextSource {
    pub id: String,
    pub label: String,
    pub is_display: bool,
}

#[derive(Serialize, Deserialize)]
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
