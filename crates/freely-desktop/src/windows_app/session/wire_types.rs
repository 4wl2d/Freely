//! Serde adapters for domain types on the private Windows session pipe.
//! Keep these representations local to IPC. In particular, answers and
//! automatic capture requests must serialize the same generation identity.

use freely_app::{AnswerRetry, AudioInputLevel, QuickAction};
use freely_core::{
    AppError, AppErrorCategory, AppErrorDomain, GenerationId, GenerationIdentity, QuestionId,
    SessionEpoch, SourceStatus,
};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
#[serde(remote = "GenerationIdentity", deny_unknown_fields)]
pub(super) struct WireGenerationIdentity {
    session_epoch: SessionEpoch,
    generation_id: GenerationId,
    question_id: QuestionId,
    question_revision: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "QuickAction", rename_all = "snake_case")]
pub(super) enum WireQuickAction {
    Hint,
    Say,
    Clarify,
    Summary,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "SourceStatus")]
pub(super) enum WireSourceStatus {
    Stopped,
    Preparing,
    Running,
    Paused,
    Failed(#[serde(with = "WireAppError")] AppError),
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "AppError")]
pub(super) struct WireAppError {
    domain: AppErrorDomain,
    category: AppErrorCategory,
    recoverable: bool,
    user_action: String,
    diagnostic_code: String,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "AudioInputLevel")]
pub(super) enum WireAudioLevel {
    Waiting,
    NoAudio,
    Quiet,
    Low,
    Medium,
    High,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "AnswerRetry", rename_all = "snake_case")]
pub(super) enum WireAnswerRetry {
    Text(GenerationId),
    Screen(GenerationId),
}
