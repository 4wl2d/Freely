use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CloudSpeechProvider {
    Deepgram,
    OpenAiRealtime,
    AssemblyAi,
    ElevenLabs,
    MistralVoxtral,
}

impl CloudSpeechProvider {
    pub const ALL: [Self; 5] = [
        Self::Deepgram,
        Self::OpenAiRealtime,
        Self::AssemblyAi,
        Self::ElevenLabs,
        Self::MistralVoxtral,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Deepgram => "Deepgram",
            Self::OpenAiRealtime => "OpenAI Realtime",
            Self::AssemblyAi => "AssemblyAI",
            Self::ElevenLabs => "ElevenLabs Scribe",
            Self::MistralVoxtral => "Mistral Voxtral",
        }
    }

    pub const fn credential_namespace(self) -> &'static str {
        match self {
            Self::Deepgram => "deepgram",
            Self::OpenAiRealtime => "openai-realtime",
            Self::AssemblyAi => "assemblyai",
            Self::ElevenLabs => "elevenlabs",
            Self::MistralVoxtral => "mistral-voxtral",
        }
    }

    pub const fn regions(self) -> &'static [CloudSpeechRegion] {
        use CloudSpeechRegion::{EuropeanUnion, Global, India, Singapore, UnitedStates};
        match self {
            Self::Deepgram => &[Global, EuropeanUnion],
            Self::AssemblyAi => &[Global, UnitedStates, EuropeanUnion],
            Self::ElevenLabs => &[Global, UnitedStates, EuropeanUnion, India, Singapore],
            Self::OpenAiRealtime | Self::MistralVoxtral => &[Global],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CloudSpeechRegion {
    Global,
    UnitedStates,
    EuropeanUnion,
    India,
    Singapore,
}

impl CloudSpeechRegion {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Global => "Global",
            Self::UnitedStates => "United States",
            Self::EuropeanUnion => "European Union",
            Self::India => "India",
            Self::Singapore => "Singapore",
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
            && self.provider.regions().contains(&self.region)
    }
}
