use serde::{Deserialize, Serialize};
use uuid::Uuid;

mod chunked;
mod regional;
pub use chunked::{CompatibleSpeechAuthentication, CompatibleSpeechEndpoint};
pub use regional::AZURE_FAST_TRANSCRIPTION_PROFILE_ID;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CloudSpeechProvider {
    Deepgram,
    OpenAiRealtime,
    AssemblyAi,
    ElevenLabs,
    MistralVoxtral,
    AwsTranscribe,
    GroqWhisper,
    OpenAiCompatibleTranscription,
    GoogleCloudSpeech,
    AzureFast,
    YandexSpeechKit,
}

impl CloudSpeechProvider {
    /// Stable display and cleanup order across all setup flows. Region-specific
    /// providers can use either transport. Filter with [Self::is_chunked] when
    /// grouping by transport.
    pub fn catalog() -> impl Iterator<Item = Self> {
        Self::ALL
            .into_iter()
            .chain(Self::CHUNKED_PROVIDERS)
            .chain(Self::REGIONAL_PROVIDERS)
    }

    /// Original realtime settings and no-audio verification flow only.
    /// Use [Self::catalog] to enumerate every supported provider.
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

    pub const CHUNKED_PROVIDERS: [Self; 2] =
        [Self::GroqWhisper, Self::OpenAiCompatibleTranscription];

    pub const REGIONAL_PROVIDERS: [Self; 3] = [
        Self::GoogleCloudSpeech,
        Self::AzureFast,
        Self::YandexSpeechKit,
    ];

    pub const fn is_chunked(self) -> bool {
        matches!(
            self,
            Self::GroqWhisper | Self::OpenAiCompatibleTranscription | Self::AzureFast
        )
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Deepgram => "Deepgram",
            Self::OpenAiRealtime => "OpenAI Realtime",
            Self::AssemblyAi => "AssemblyAI",
            Self::ElevenLabs => "ElevenLabs Scribe",
            Self::MistralVoxtral => "Mistral Voxtral",
            Self::AwsTranscribe => "Amazon Transcribe",
            Self::GroqWhisper => "Groq Whisper",
            Self::OpenAiCompatibleTranscription => "OpenAI-compatible transcription",
            Self::GoogleCloudSpeech => "Google Cloud Speech-to-Text",
            Self::AzureFast => "Azure Speech Fast Transcription",
            Self::YandexSpeechKit => "Yandex SpeechKit",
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
            Self::GroqWhisper => "groq-whisper",
            Self::OpenAiCompatibleTranscription => "openai-compatible-transcription",
            Self::GoogleCloudSpeech => "google-cloud-speech",
            Self::AzureFast => "azure-fast",
            Self::YandexSpeechKit => "yandex-speechkit",
        }
    }

    pub const fn regions(self) -> &'static [CloudSpeechRegion] {
        use CloudSpeechRegion::{EuropeanUnion, Global, India, Singapore, UnitedStates};
        match self {
            Self::Deepgram => &[Global, EuropeanUnion],
            Self::AssemblyAi => &[Global, UnitedStates, EuropeanUnion],
            Self::ElevenLabs => &[Global, UnitedStates, EuropeanUnion, India, Singapore],
            Self::OpenAiRealtime | Self::MistralVoxtral | Self::GroqWhisper => &[Global],
            Self::AwsTranscribe => AWS_TRANSCRIBE_CLOUD_REGIONS,
            Self::OpenAiCompatibleTranscription => &[CloudSpeechRegion::CustomEndpoint],
            Self::GoogleCloudSpeech => GOOGLE_CLOUD_SPEECH_REGIONS,
            Self::AzureFast => AZURE_SPEECH_REGIONS,
            Self::YandexSpeechKit => YANDEX_SPEECHKIT_REGIONS,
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
    CustomEndpoint,
    GoogleCloudSpeech(GoogleCloudSpeechRegion),
    AzureSpeech(AzureSpeechRegion),
    YandexSpeechKit(YandexSpeechKitRegion),
}

impl CloudSpeechRegion {
    pub const fn label(self) -> &'static str {
        match self {
            Self::CustomEndpoint => "Configured server",
            Self::Global => "Global",
            Self::UnitedStates => "United States",
            Self::EuropeanUnion => "European Union",
            Self::India => "India",
            Self::Singapore => "Singapore",
            Self::AwsTranscribe(region) => region.code(),
            Self::GoogleCloudSpeech(region) => region.code(),
            Self::AzureSpeech(region) => region.code(),
            Self::YandexSpeechKit(region) => region.code(),
        }
    }
}

macro_rules! speech_regions {
    ($region:ident, $provider:ident, $regions:ident; $($variant:ident => $code:literal),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum $region {
            $(#[serde(rename = $code)] $variant),+
        }

        impl $region {
            pub const fn code(self) -> &'static str {
                match self {
                    $(Self::$variant => $code),+
                }
            }
        }

        const $regions: &[CloudSpeechRegion] = &[
            $(CloudSpeechRegion::$provider($region::$variant)),+
        ];
    };
}

speech_regions! {
    AwsTranscribeRegion, AwsTranscribe, AWS_TRANSCRIBE_CLOUD_REGIONS;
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

speech_regions! {
    GoogleCloudSpeechRegion, GoogleCloudSpeech, GOOGLE_CLOUD_SPEECH_REGIONS;
    Global => "global",
    Us => "us",
    Eu => "eu",
    AsiaSoutheast1 => "asia-southeast1",
}

// Keep the persisted choices aligned with the public Fast Transcription transport.
speech_regions! {
    AzureSpeechRegion, AzureSpeech, AZURE_SPEECH_REGIONS;
    AustraliaEast => "australiaeast",
    BrazilSouth => "brazilsouth",
    CanadaCentral => "canadacentral",
    CentralIndia => "centralindia",
    EastUs => "eastus",
    EastUs2 => "eastus2",
    FranceCentral => "francecentral",
    GermanyWestCentral => "germanywestcentral",
    ItalyNorth => "italynorth",
    JapanEast => "japaneast",
    JapanWest => "japanwest",
    KoreaCentral => "koreacentral",
    NorthCentralUs => "northcentralus",
    NorthEurope => "northeurope",
    SouthCentralUs => "southcentralus",
    SoutheastAsia => "southeastasia",
    SwedenCentral => "swedencentral",
    UkSouth => "uksouth",
    WestEurope => "westeurope",
    WestUs => "westus",
    WestUs2 => "westus2",
    WestUs3 => "westus3",
}

speech_regions! {
    YandexSpeechKitRegion, YandexSpeechKit, YANDEX_SPEECHKIT_REGIONS;
    Russia => "ru-central1",
    Kazakhstan => "kz1",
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compatible_endpoint: Option<CompatibleSpeechEndpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub google_project: Option<String>,
}

impl CloudSpeechSettings {
    pub fn new(provider: CloudSpeechProvider, region: CloudSpeechRegion, model: String) -> Self {
        Self {
            provider,
            region,
            credential_id: Uuid::new_v4(),
            model,
            aws_language_code: None,
            compatible_endpoint: None,
            locale: None,
            google_project: None,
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

    pub fn new_openai_compatible(endpoint: CompatibleSpeechEndpoint, model: String) -> Self {
        Self {
            compatible_endpoint: Some(endpoint),
            ..Self::new(
                CloudSpeechProvider::OpenAiCompatibleTranscription,
                CloudSpeechRegion::CustomEndpoint,
                model,
            )
        }
    }

    /// Only an explicitly anonymous compatible endpoint skips the vault.
    /// Callers still validate the route before opening or publishing it.
    pub fn requires_credential(&self) -> bool {
        self.provider != CloudSpeechProvider::OpenAiCompatibleTranscription
            || self.compatible_endpoint.as_ref().is_none_or(|endpoint| {
                endpoint.authentication != CompatibleSpeechAuthentication::NoAuth
            })
    }

    pub fn valid(&self) -> bool {
        !self.credential_id.is_nil()
            && crate::valid_model_id(&self.model)
            && (!self.provider.is_chunked() || self.model.trim() == self.model)
            && self.provider.regions().contains(&self.region)
            && self.valid_regional_fields()
            && match self.provider {
                CloudSpeechProvider::AwsTranscribe => self
                    .aws_language_code
                    .as_deref()
                    .is_some_and(valid_aws_transcribe_language),
                _ => self.aws_language_code.is_none(),
            }
            && match self.provider {
                CloudSpeechProvider::OpenAiCompatibleTranscription => self
                    .compatible_endpoint
                    .as_ref()
                    .is_some_and(CompatibleSpeechEndpoint::valid),
                _ => self.compatible_endpoint.is_none(),
            }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalog_has_one_credential_namespace_per_provider_and_stable_transport_order() {
        use CloudSpeechProvider::*;
        let providers: Vec<_> = CloudSpeechProvider::catalog().collect();
        assert_eq!(
            providers,
            [
                Deepgram,
                OpenAiRealtime,
                AssemblyAi,
                ElevenLabs,
                MistralVoxtral,
                AwsTranscribe,
                GroqWhisper,
                OpenAiCompatibleTranscription,
                GoogleCloudSpeech,
                AzureFast,
                YandexSpeechKit
            ]
        );
        let namespaces: std::collections::HashSet<_> = providers
            .iter()
            .map(|provider| provider.credential_namespace())
            .collect();
        assert_eq!(namespaces.len(), providers.len());
        assert_eq!(
            providers
                .into_iter()
                .filter(|provider| provider.is_chunked())
                .collect::<Vec<_>>(),
            [GroqWhisper, OpenAiCompatibleTranscription, AzureFast]
        );
    }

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
