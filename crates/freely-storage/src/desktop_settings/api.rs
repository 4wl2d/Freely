//! Saved API metadata and image-probe identity. Credentials stay in the OS vault.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ApiAnswerProvider {
    OpenAi,
    Anthropic,
    Gemini,
    Xai,
    DeepSeek,
    Mistral,
    Groq,
    OpenRouter,
}

impl ApiAnswerProvider {
    pub const ALL: [Self; 8] = [
        Self::OpenAi,
        Self::Anthropic,
        Self::Gemini,
        Self::Xai,
        Self::DeepSeek,
        Self::Mistral,
        Self::Groq,
        Self::OpenRouter,
    ];

    /// An available probe does not imply that the selected model accepts images.
    pub const fn supports_image_probe(self) -> bool {
        matches!(self, Self::OpenAi | Self::Xai)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::OpenAi => "OpenAI",
            Self::Anthropic => "Anthropic",
            Self::Gemini => "Google Gemini",
            Self::Xai => "xAI Grok",
            Self::DeepSeek => "DeepSeek",
            Self::Mistral => "Mistral",
            Self::Groq => "Groq",
            Self::OpenRouter => "OpenRouter",
        }
    }
}

/// Selected API-billed answer connection. The credential lives only in the OS vault.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApiAnswerSettings {
    pub provider: ApiAnswerProvider,
    pub credential_id: Uuid,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    image_verification: Option<ApiImageVerification>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ApiImageVerification {
    #[serde(default = "legacy_image_provider")]
    provider: ApiAnswerProvider,
    credential_id: Uuid,
    model: String,
}

// Only the direct OpenAI route could produce a proof without a provider field.
fn legacy_image_provider() -> ApiAnswerProvider {
    ApiAnswerProvider::OpenAi
}

impl ApiAnswerSettings {
    pub fn new(provider: ApiAnswerProvider, model: String) -> Self {
        Self {
            provider,
            credential_id: Uuid::new_v4(),
            model,
            image_verification: None,
        }
    }

    pub fn set_model(&mut self, model: String) {
        if model != self.model {
            self.image_verification = None;
        }
        self.model = model;
    }

    /// Model and image verification can change without replacing the vault entry.
    pub fn same_credential(&self, other: &Self) -> bool {
        self.provider == other.provider && self.credential_id == other.credential_id
    }

    pub(super) fn valid(&self) -> bool {
        !self.credential_id.is_nil() && crate::valid_model_id(&self.model)
    }

    /// Records the result of the selected provider's synthetic image probe.
    /// A meeting still has to acquire consent separately for each screen use.
    pub fn record_image_input_verification(&mut self) -> bool {
        if !self.provider.supports_image_probe() || !self.valid() {
            return false;
        }
        self.image_verification = Some(ApiImageVerification {
            provider: self.provider,
            credential_id: self.credential_id,
            model: self.model.clone(),
        });
        true
    }

    pub fn image_input_verified(&self) -> bool {
        self.provider.supports_image_probe()
            && self.valid()
            && self.image_verification.as_ref().is_some_and(|record| {
                record.provider == self.provider
                    && record.credential_id == self.credential_id
                    && record.model == self.model
            })
    }
}
