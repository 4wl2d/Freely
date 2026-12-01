use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CloudSpeechProvider {
    Deepgram,
    OpenAiRealtime,
}

impl CloudSpeechProvider {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Deepgram => "Deepgram",
            Self::OpenAiRealtime => "OpenAI Realtime",
        }
    }

    pub const fn credential_namespace(self) -> &'static str {
        match self {
            Self::Deepgram => "deepgram",
            Self::OpenAiRealtime => "openai-realtime",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CloudSpeechRegion {
    Global,
    EuropeanUnion,
}

impl CloudSpeechRegion {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Global => "Global",
            Self::EuropeanUnion => "European Union",
        }
    }
}

/// Connection metadata only. Selecting a cloud recognizer does not authorize it
/// to receive audio. Every meeting acquires its own consent before capture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CloudSpeechSettings {
    pub provider: CloudSpeechProvider,
    pub region: CloudSpeechRegion,
    pub credential_id: Uuid,
    pub model: String,
}

impl CloudSpeechSettings {
    pub fn new(provider: CloudSpeechProvider, region: CloudSpeechRegion, model: String) -> Self {
        Self {
            provider,
            region,
            credential_id: Uuid::new_v4(),
            model,
        }
    }

    pub(crate) fn valid(&self) -> bool {
        !self.credential_id.is_nil()
            && !self.model.trim().is_empty()
            && self.model.len() <= 256
            && !self.model.chars().any(char::is_control)
            && matches!(
                (self.provider, self.region),
                (CloudSpeechProvider::Deepgram, _)
                    | (
                        CloudSpeechProvider::OpenAiRealtime,
                        CloudSpeechRegion::Global
                    )
            )
    }
}
