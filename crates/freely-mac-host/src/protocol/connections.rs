use freely_storage::{
    ApiAnswerSettings, AudioPreferences, CloudSpeechSettings, CustomAnswerSettings,
    LocalAnswerSettings,
};
use serde::{Deserialize, Serialize};

/// The local-answer receipt predates typed failures. Keep its wire value
/// stable so older panels can display the same recovery instruction.
pub const CONNECTION_SETTINGS_UNCONFIRMED: &str =
    "Hide and reopen Freely to confirm the saved connection before starting.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalAnswerSettingsUpdate {
    pub saved: Option<LocalAnswerSettings>,
    pub durability_warning: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired_api_answer: Option<ApiAnswerSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired_custom_answer: Option<CustomAnswerSettings>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiAnswerSettingsUpdate {
    pub saved: Option<ApiAnswerSettings>,
    pub durability_warning: bool,
    /// A formerly selected credential whose metadata was durably replaced.
    pub retired_api_answer: Option<ApiAnswerSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired_custom_answer: Option<CustomAnswerSettings>,
}

/// A late network response may replace only the route the editor reviewed.
/// The probe uses the saved fallback language unless the route pins its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudSpeechSettingsRequest {
    pub expected: Option<CloudSpeechSettings>,
    pub proposed: Option<CloudSpeechSettings>,
    pub verified_language: Option<String>,
}

impl CloudSpeechSettingsRequest {
    pub fn matches(&self, current: &freely_storage::DesktopSettings) -> bool {
        self.expected == current.cloud_speech
            && match &self.proposed {
                Some(next) => {
                    let language = next
                        .locale
                        .as_deref()
                        .or(next.aws_language_code.as_deref())
                        .unwrap_or(&current.preferences.audio.speech_language);
                    self.verified_language.as_deref() == Some(language)
                }
                None => self.expected.is_some() && self.verified_language.is_none(),
            }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudSpeechSettingsUpdate {
    pub saved: Option<CloudSpeechSettings>,
    pub durability_warning: bool,
    pub retired: Option<CloudSpeechSettings>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CloudSpeechStart {
    pub connection: CloudSpeechSettings,
    pub audio: AudioPreferences,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiAnswerSettingsFailure {
    Rejected(String),
    PublicationUnknown(String),
    SelectionChanged,
}
