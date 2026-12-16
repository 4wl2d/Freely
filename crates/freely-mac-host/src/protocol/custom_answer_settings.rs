use freely_storage::{
    ApiAnswerSettings, ChatGptPlanAnswerSettings, CustomAnswerSettings, DesktopSettings,
    GrokBuildAnswerSettings, LocalAnswerSettings,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnswerRouteSelection {
    pub local_answer: Option<LocalAnswerSettings>,
    pub api_answer: Option<ApiAnswerSettings>,
    pub chatgpt_answer: Option<ChatGptPlanAnswerSettings>,
    pub grok_build_answer: Option<GrokBuildAnswerSettings>,
    pub custom_answer: Option<CustomAnswerSettings>,
}

/// Metadata only. A panel must receive a durable receipt before retiring a key.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiAnswerSelection {
    Replace(Option<ApiAnswerSettings>),
    Reuse(ApiAnswerSettings),
    ConfirmImage(ApiAnswerSettings),
}

impl AnswerRouteSelection {
    pub fn has_answer_provider(&self) -> bool {
        self.local_answer.is_some()
            || self.api_answer.is_some()
            || self.chatgpt_answer.is_some()
            || self.grok_build_answer.is_some()
            || self.custom_answer.is_some()
    }

    pub fn from_settings(settings: &DesktopSettings) -> Self {
        Self {
            local_answer: settings.local_answer.clone(),
            api_answer: settings.api_answer.clone(),
            chatgpt_answer: settings.chatgpt_answer.clone(),
            grok_build_answer: settings.grok_build_answer.clone(),
            custom_answer: settings.custom_answer.clone(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CustomAnswerSettingsRequest {
    pub expected: AnswerRouteSelection,
    pub proposed: Option<CustomAnswerSettings>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CustomAnswerSettingsUpdate {
    pub saved: Option<CustomAnswerSettings>,
    pub retired_api_answer: Option<ApiAnswerSettings>,
    pub retired_custom_answer: Option<CustomAnswerSettings>,
    pub durability_warning: bool,
}
