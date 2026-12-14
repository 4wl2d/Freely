use freely_storage::{
    ApiAnswerSettings, AudioPreferences, CloudSpeechSettings, CustomAnswerSettings,
    LocalAnswerSettings,
};
use serde::{Deserialize, Serialize};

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
