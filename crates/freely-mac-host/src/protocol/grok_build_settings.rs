use freely_storage::{ApiAnswerSettings, CustomAnswerSettings, GrokBuildAnswerSettings};
use serde::{Deserialize, Serialize};

pub const GROK_BUILD_SETTINGS_LOCK_FD_ENV: &str = "FREELY_GROK_BUILD_SETTINGS_LOCK_FD";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrokBuildSettingsCommand {
    SignIn,
    Catalog,
    Verify { model: String },
    Disconnect { expected: GrokBuildAnswerSettings },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrokBuildSettingsEvent {
    Catalog {
        models: Vec<String>,
    },
    Selected {
        saved: GrokBuildAnswerSettings,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retired_api_answer: Option<ApiAnswerSettings>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retired_custom_answer: Option<CustomAnswerSettings>,
    },
    Disconnected,
    Failed(GrokBuildSettingsFailure),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrokBuildSettingsFailure {
    NotInstalled,
    SignInRequired,
    SignInFailed,
    SignInCancelled,
    ModelUnavailable,
    IncompatibleRuntime,
    TimedOut,
    VerificationFailed,
    SelectionChanged,
    Rejected,
    ReloadRequired,
    Unavailable,
}

/// Messages over the dedicated FreelySession settings pipe.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrokBuildSettingsInput {
    Request(GrokBuildSettingsCommand),
    Commit,
    Close,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrokBuildSettingsOutput {
    Prepared,
    Finished(GrokBuildSettingsEvent),
}
