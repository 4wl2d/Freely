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
    AwsTranscribe,
}

impl CloudSpeechProvider {
    pub const ALL: [Self; 6] = [
        Self::Deepgram,
        Self::OpenAiRealtime,
        Self::AssemblyAi,
        Self::ElevenLabs,
        Self::MistralVoxtral,
        Self::AwsTranscribe,
    ];

    pub const API_KEY_PROVIDERS: [Self; 5] = [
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
            Self::AwsTranscribe => "Amazon Transcribe",
        }
    }

    pub const fn credential_namespace(self) -> &'static str {
        match self {
            Self::Deepgram => "deepgram",
            Self::OpenAiRealtime => "openai-realtime",
            Self::AssemblyAi => "assemblyai",
            Self::ElevenLabs => "elevenlabs",
            Self::MistralVoxtral => "mistral-voxtral",
            Self::AwsTranscribe => "aws-transcribe",
        }
    }

    pub const fn regions(self) -> &'static [CloudSpeechRegion] {
        use CloudSpeechRegion::{EuropeanUnion, Global, India, Singapore, UnitedStates};
        match self {
            Self::Deepgram => &[Global, EuropeanUnion],
            Self::AssemblyAi => &[Global, UnitedStates, EuropeanUnion],
            Self::ElevenLabs => &[Global, UnitedStates, EuropeanUnion, India, Singapore],
            Self::OpenAiRealtime | Self::MistralVoxtral => &[Global],
            Self::AwsTranscribe => AWS_TRANSCRIBE_CLOUD_REGIONS,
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
    AwsTranscribe(AwsTranscribeRegion),
}

impl CloudSpeechRegion {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Global => "Global",
            Self::UnitedStates => "United States",
            Self::EuropeanUnion => "European Union",
            Self::India => "India",
            Self::Singapore => "Singapore",
            Self::AwsTranscribe(region) => region.code(),
        }
    }
}

macro_rules! aws_transcribe_regions {
    ($($variant:ident => $code:literal),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum AwsTranscribeRegion {
            $(#[serde(rename = $code)] $variant),+
        }

        impl AwsTranscribeRegion {
            pub const fn code(self) -> &'static str {
                match self {
                    $(Self::$variant => $code),+
                }
            }
        }

        const AWS_TRANSCRIBE_CLOUD_REGIONS: &[CloudSpeechRegion] = &[
            $(CloudSpeechRegion::AwsTranscribe(AwsTranscribeRegion::$variant)),+
        ];
    };
}

aws_transcribe_regions! {
    AfricaSouth1 => "af-south-1",
    AsiaPacificNortheast1 => "ap-northeast-1",
    AsiaPacificNortheast2 => "ap-northeast-2",
    AsiaPacificSouth1 => "ap-south-1",
    AsiaPacificSoutheast1 => "ap-southeast-1",
    AsiaPacificSoutheast2 => "ap-southeast-2",
    AsiaPacificSoutheast5 => "ap-southeast-5",
    AsiaPacificSoutheast7 => "ap-southeast-7",
    CanadaCentral1 => "ca-central-1",
    EuropeCentral1 => "eu-central-1",
    EuropeCentral2 => "eu-central-2",
    EuropeWest1 => "eu-west-1",
    EuropeWest2 => "eu-west-2",
    MexicoCentral1 => "mx-central-1",
    SouthAmericaEast1 => "sa-east-1",
    UsEast1 => "us-east-1",
    UsEast2 => "us-east-2",
    UsGovEast1 => "us-gov-east-1",
    UsGovWest1 => "us-gov-west-1",
    UsWest2 => "us-west-2",
}

/// Disjoint from AWS's custom language-model name syntax.
pub const AWS_TRANSCRIBE_STANDARD_MODEL: &str = "(standard)";

pub fn valid_aws_transcribe_language(code: &str) -> bool {
    code.split_once('-').is_some_and(|(language, region)| {
        (2..=3).contains(&language.len())
            && language.bytes().all(|byte| byte.is_ascii_lowercase())
            && region.len() == 2
            && region.bytes().all(|byte| byte.is_ascii_uppercase())
    })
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aws_language_code: Option<String>,
}

impl CloudSpeechSettings {
    pub fn new(provider: CloudSpeechProvider, region: CloudSpeechRegion, model: String) -> Self {
        Self {
            provider,
            region,
            credential_id: Uuid::new_v4(),
            model,
            aws_language_code: None,
        }
    }

    pub fn new_aws(region: AwsTranscribeRegion, language_code: String, model: String) -> Self {
        Self {
            aws_language_code: Some(language_code),
            ..Self::new(
                CloudSpeechProvider::AwsTranscribe,
                CloudSpeechRegion::AwsTranscribe(region),
                model,
            )
        }
    }

    pub(crate) fn valid(&self) -> bool {
        !self.credential_id.is_nil()
            && !self.model.trim().is_empty()
            && self.model.len() <= 256
            && !self.model.chars().any(char::is_control)
            && self.provider.regions().contains(&self.region)
            && match self.provider {
                CloudSpeechProvider::AwsTranscribe => self
                    .aws_language_code
                    .as_deref()
                    .is_some_and(valid_aws_transcribe_language),
                _ => self.aws_language_code.is_none(),
            }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aws_settings_require_explicit_locale_and_region_and_roundtrip_legacy() {
        let legacy = serde_json::json!({
            "provider": "deepgram",
            "region": "europeanUnion",
            "credentialId": Uuid::new_v4(),
            "model": "nova-3",
        });
        let old: CloudSpeechSettings = serde_json::from_value(legacy.clone()).unwrap();
        assert!(old.valid());
        assert_eq!(serde_json::to_value(old).unwrap(), legacy);

        let mut aws = CloudSpeechSettings::new_aws(
            AwsTranscribeRegion::EuropeCentral1,
            "de-DE".into(),
            AWS_TRANSCRIBE_STANDARD_MODEL.into(),
        );
        let encoded = serde_json::to_value(&aws).unwrap();
        assert_eq!(encoded["provider"], "awsTranscribe");
        assert_eq!(
            encoded["region"],
            serde_json::json!({"awsTranscribe": "eu-central-1"})
        );
        assert_eq!(encoded["awsLanguageCode"], "de-DE");
        let decoded: CloudSpeechSettings = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, aws);
        assert!(decoded.valid());

        aws.aws_language_code = Some("de".into());
        assert!(!aws.valid());
        aws.aws_language_code = Some("de-DE".into());
        aws.region = CloudSpeechRegion::EuropeanUnion;
        assert!(!aws.valid());
    }
}
