use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresentationStatus {
    pub session_id: String,
    pub output_revision: u64,
    pub phase: PresentationPhase,
    pub source: Option<PresentationSource>,
    pub current_answer_id: Option<String>,
    pub shows_answer: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresentationPhase {
    Idle,
    Starting,
    Live,
    Neutral,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresentationSource {
    pub id: String,
    pub label: String,
    pub is_display: bool,
}

impl fmt::Debug for PresentationSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PresentationSource")
            .field("is_display", &self.is_display)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PresentationRequest {
    pub request_id: u64,
    pub session_id: String,
    pub action: PresentationAction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresentationAction {
    List,
    RequestPermission,
    Start {
        source_id: String,
        display_crop: Option<[i32; 4]>,
    },
    Stop,
    ApproveAnswer {
        output_revision: u64,
        answer_id: String,
    },
    ClearAnswer,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PresentationReply {
    pub request_id: u64,
    pub session_id: String,
    pub result: Result<PresentationData, PresentationFailure>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresentationData {
    Sources(Vec<PresentationSource>),
    Accepted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresentationFailure {
    Unavailable,
    PermissionRequired,
    SourceUnavailable,
    Stale,
    OutputFailed,
}
