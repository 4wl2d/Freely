use freely_app::{CloudSpeechRecipient, CloudSpeechRoute};
use freely_cloud_stt::{
    assemblyai, aws_transcribe, deepgram, elevenlabs, openai_realtime, voxtral,
};
use freely_llm::{credential_scope_digest, CredentialStoring, AWS_TRANSCRIBE_CREDENTIAL_MAX_BYTES};
use freely_storage::{
    CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings, AWS_TRANSCRIBE_STANDARD_MODEL,
};
use freely_stt::CloudSpeechError;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use zeroize::Zeroizing;

mod chunked;
pub use chunked::{
    chunked_speech_details, verify_chunked_connection_with_synthetic_audio, ChunkedSpeechDetails,
};

enum Recognizer {
    Deepgram(deepgram::DeepgramRecognizer),
    OpenAi(openai_realtime::OpenAiRealtimeRecognizer),
    AssemblyAi(assemblyai::AssemblyAiRecognizer),
    ElevenLabs(elevenlabs::ElevenLabsRecognizer),
    Voxtral(voxtral::VoxtralRecognizer),
    AwsTranscribe(aws_transcribe::AwsTranscribeRecognizer),
}

pub fn suggested_model(provider: CloudSpeechProvider) -> &'static str {
    match provider {
        CloudSpeechProvider::Deepgram => "nova-3",
        CloudSpeechProvider::OpenAiRealtime => openai_realtime::DEFAULT_MODEL_ID,
        CloudSpeechProvider::AssemblyAi => assemblyai::DEFAULT_MODEL_ID,
        CloudSpeechProvider::ElevenLabs => elevenlabs::DEFAULT_MODEL_ID,
        CloudSpeechProvider::MistralVoxtral => voxtral::DEFAULT_MODEL_ID,
        CloudSpeechProvider::AwsTranscribe => AWS_TRANSCRIBE_STANDARD_MODEL,
        CloudSpeechProvider::GroqWhisper => freely_cloud_stt::chunked::GROQ_DEFAULT_MODEL_ID,
        CloudSpeechProvider::OpenAiCompatibleTranscription => "",
    }
}

fn credential_account(settings: &CloudSpeechSettings) -> String {
    let id = settings.credential_id;
    if let Some(endpoint) = &settings.compatible_endpoint {
        let recipient = credential_scope_digest(endpoint.url());
        format!("{id}/{recipient}")
    } else {
        id.to_string()
    }
}

#[cfg(target_os = "macos")]
pub fn cloud_speech_keychain(
    settings: &CloudSpeechSettings,
) -> freely_llm::macos_keychain::KeychainCredentialStore {
    if settings.provider == CloudSpeechProvider::AwsTranscribe {
        return freely_llm::macos_keychain::KeychainCredentialStore::desktop_aws_transcribe(
            settings.credential_id.to_string(),
        );
    }
    freely_llm::macos_keychain::KeychainCredentialStore::new(
        format!(
            "local.freely.desktop.speech.{}",
            settings.provider.credential_namespace()
        ),
        credential_account(settings),
    )
}

#[cfg(target_os = "windows")]
pub fn cloud_speech_credential_store(settings: &CloudSpeechSettings) -> Arc<dyn CredentialStoring> {
    use freely_llm::windows_credman::{AwsTranscribeCredentialStore, WindowsCredentialStore};

    if settings.provider == CloudSpeechProvider::AwsTranscribe {
        return Arc::new(AwsTranscribeCredentialStore::new(settings.credential_id));
    }
    Arc::new(WindowsCredentialStore::new(format!(
        "Freely/Desktop/speech/{}/{}",
        settings.provider.credential_namespace(),
        credential_account(settings)
    )))
}

/// Builds the exact recipient route and loads its configured credentials.
/// No socket is opened until the coordinator starts an authorized audio source.
pub fn open_route(
    settings: &CloudSpeechSettings,
    speech_language: &str,
    credentials: &dyn CredentialStoring,
) -> Result<CloudSpeechRoute, CloudSpeechError> {
    if settings.provider.is_chunked() {
        return chunked::open_route(settings, speech_language, credentials);
    }
    validate_region(settings)?;
    let key = load_credential(credentials)?;
    let recognizer = configure(settings, speech_language, &key)?;
    let recipient = |endpoint: &str| CloudSpeechRecipient {
        provider: settings.provider.label().into(),
        region: settings.region.label().into(),
        endpoint: endpoint.into(),
        model_id: settings.model.clone(),
    };
    Ok(match recognizer {
        Recognizer::Deepgram(recognizer) => CloudSpeechRoute::new(
            recipient(recognizer.region().endpoint()),
            Arc::new(recognizer),
        ),
        Recognizer::OpenAi(recognizer) => {
            CloudSpeechRoute::new(recipient(recognizer.endpoint()), Arc::new(recognizer))
        }
        Recognizer::AssemblyAi(recognizer) => CloudSpeechRoute::new(
            recipient(recognizer.region().endpoint()),
            Arc::new(recognizer),
        ),
        Recognizer::ElevenLabs(recognizer) => {
            CloudSpeechRoute::new(recipient(recognizer.endpoint()), Arc::new(recognizer))
        }
        Recognizer::Voxtral(recognizer) => {
            CloudSpeechRoute::new(recipient(recognizer.endpoint()), Arc::new(recognizer))
        }
        Recognizer::AwsTranscribe(recognizer) => {
            CloudSpeechRoute::new(recipient(recognizer.endpoint()), Arc::new(recognizer))
        }
    })
}

/// Checks the selected API connection in settings without using either audio source.
pub async fn verify_connection(
    settings: &CloudSpeechSettings,
    speech_language: &str,
    credentials: &dyn CredentialStoring,
) -> Result<(), CloudSpeechError> {
    if settings.provider.is_chunked() {
        return Err(CloudSpeechError::Configuration);
    }
    validate_region(settings)?;
    let key = load_credential(credentials)?;
    verify_connection_with_credential(settings, speech_language, &key).await
}

/// Checks a provisioned credential before publishing it to a native vault.
pub async fn verify_connection_with_credential(
    settings: &CloudSpeechSettings,
    speech_language: &str,
    credential: &str,
) -> Result<(), CloudSpeechError> {
    validate_region(settings)?;
    match configure(settings, speech_language, credential)? {
        Recognizer::Deepgram(recognizer) => recognizer.verify_connection().await,
        Recognizer::OpenAi(recognizer) => recognizer.verify_connection().await,
        Recognizer::AssemblyAi(recognizer) => recognizer.verify_connection().await,
        Recognizer::ElevenLabs(recognizer) => recognizer.verify_connection().await,
        Recognizer::Voxtral(recognizer) => recognizer.verify_connection().await,
        Recognizer::AwsTranscribe(recognizer) => recognizer.verify_connection().await,
    }
}

fn validate_region(settings: &CloudSpeechSettings) -> Result<(), CloudSpeechError> {
    if settings.credential_id.is_nil() || !settings.provider.regions().contains(&settings.region) {
        return Err(CloudSpeechError::Configuration);
    }
    Ok(())
}

fn load_credential(
    credentials: &dyn CredentialStoring,
) -> Result<Zeroizing<String>, CloudSpeechError> {
    credentials
        .load()
        .map_err(|_| CloudSpeechError::Authentication)?
        .map(Zeroizing::new)
        .ok_or(CloudSpeechError::Authentication)
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AwsIamCredentialDocument {
    #[serde(alias = "AccessKeyId")]
    access_key_id: Zeroizing<String>,
    #[serde(alias = "SecretAccessKey")]
    secret_access_key: Zeroizing<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "SessionToken"
    )]
    session_token: Option<Zeroizing<String>>,
}

impl AwsIamCredentialDocument {
    fn parse(input: &str) -> Result<Self, CloudSpeechError> {
        if input.len() > AWS_TRANSCRIBE_CREDENTIAL_MAX_BYTES {
            return Err(CloudSpeechError::Authentication);
        }
        serde_json::from_str(input).map_err(|_| CloudSpeechError::Authentication)
    }

    fn credentials(&self) -> Result<aws_transcribe::AwsTranscribeCredentials, CloudSpeechError> {
        aws_transcribe::AwsTranscribeCredentials::new(
            &self.access_key_id,
            &self.secret_access_key,
            self.session_token.as_deref().map(String::as_str),
        )
    }
}

/// Accepts the user-entered IAM credential document and returns its compact
/// native vault representation. The result must be treated as a secret.
pub fn normalize_aws_transcribe_credential(
    input: &str,
) -> Result<Zeroizing<String>, CloudSpeechError> {
    let document = AwsIamCredentialDocument::parse(input)?;
    document.credentials()?;
    serde_json::to_string(&document)
        .map(Zeroizing::new)
        .map_err(|_| CloudSpeechError::Authentication)
}

fn configure(
    settings: &CloudSpeechSettings,
    speech_language: &str,
    key: &str,
) -> Result<Recognizer, CloudSpeechError> {
    let language = speech_language.to_ascii_lowercase();
    let primary_language = match language.as_str() {
        "auto" | "multi" => None,
        _ => language.split('-').next().map(str::to_owned),
    };
    match settings.provider {
        CloudSpeechProvider::Deepgram => {
            let region = match settings.region {
                CloudSpeechRegion::Global => deepgram::DeepgramRegion::Global,
                CloudSpeechRegion::EuropeanUnion => deepgram::DeepgramRegion::EuropeanUnion,
                _ => return Err(CloudSpeechError::Configuration),
            };
            let language = if speech_language.eq_ignore_ascii_case("auto") {
                "multi"
            } else {
                speech_language
            };
            let recognizer = deepgram::DeepgramRecognizer::new(
                region,
                settings.model.clone(),
                language.into(),
                key,
            )?;
            Ok(Recognizer::Deepgram(recognizer))
        }
        CloudSpeechProvider::OpenAiRealtime => {
            let language = match language.as_str() {
                "zh-cn" | "zh-tw" | "zh-hk" => Some(language),
                _ => primary_language,
            };
            let recognizer = openai_realtime::OpenAiRealtimeRecognizer::new(
                settings.model.clone(),
                language,
                key,
            )?;
            Ok(Recognizer::OpenAi(recognizer))
        }
        CloudSpeechProvider::AssemblyAi => {
            let region = match settings.region {
                CloudSpeechRegion::Global => assemblyai::AssemblyAiRegion::Global,
                CloudSpeechRegion::UnitedStates => assemblyai::AssemblyAiRegion::UnitedStates,
                CloudSpeechRegion::EuropeanUnion => assemblyai::AssemblyAiRegion::EuropeanUnion,
                _ => return Err(CloudSpeechError::Configuration),
            };
            let recognizer = assemblyai::AssemblyAiRecognizer::new(
                region,
                settings.model.clone(),
                primary_language.into_iter().collect(),
                key,
            )?;
            Ok(Recognizer::AssemblyAi(recognizer))
        }
        CloudSpeechProvider::ElevenLabs => {
            let region = match settings.region {
                CloudSpeechRegion::Global => elevenlabs::ElevenLabsRegion::Global,
                CloudSpeechRegion::UnitedStates => elevenlabs::ElevenLabsRegion::UnitedStates,
                CloudSpeechRegion::EuropeanUnion => elevenlabs::ElevenLabsRegion::EuropeanUnion,
                CloudSpeechRegion::India => elevenlabs::ElevenLabsRegion::India,
                CloudSpeechRegion::Singapore => elevenlabs::ElevenLabsRegion::Singapore,
                _ => return Err(CloudSpeechError::Configuration),
            };
            let recognizer = elevenlabs::ElevenLabsRecognizer::new(
                region,
                settings.model.clone(),
                primary_language,
                key,
            )?;
            Ok(Recognizer::ElevenLabs(recognizer))
        }
        CloudSpeechProvider::MistralVoxtral => Ok(Recognizer::Voxtral(
            voxtral::VoxtralRecognizer::new(settings.model.clone(), primary_language, key)?,
        )),
        CloudSpeechProvider::AwsTranscribe => {
            let CloudSpeechRegion::AwsTranscribe(region) = settings.region else {
                return Err(CloudSpeechError::Configuration);
            };
            let language = settings
                .aws_language_code
                .as_deref()
                .ok_or(CloudSpeechError::Configuration)?;
            let model = (settings.model != AWS_TRANSCRIBE_STANDARD_MODEL)
                .then_some(settings.model.as_str());
            let credentials = AwsIamCredentialDocument::parse(key)?.credentials()?;
            Ok(Recognizer::AwsTranscribe(
                aws_transcribe::AwsTranscribeRecognizer::new(
                    region.code(),
                    language,
                    model,
                    credentials,
                )?,
            ))
        }
        CloudSpeechProvider::GroqWhisper | CloudSpeechProvider::OpenAiCompatibleTranscription => {
            Err(CloudSpeechError::Configuration)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_llm::InMemoryCredentialStore;

    #[test]
    fn rejects_cloud_routes_without_their_own_credential_or_supported_region() {
        let vault = InMemoryCredentialStore::default();
        let mut settings = CloudSpeechSettings::new(
            CloudSpeechProvider::OpenAiRealtime,
            CloudSpeechRegion::Global,
            "fixture-model".into(),
        );
        assert!(matches!(
            open_route(&settings, "en-US", &vault),
            Err(CloudSpeechError::Authentication)
        ));
        settings.region = CloudSpeechRegion::EuropeanUnion;
        assert!(matches!(
            open_route(&settings, "en-US", &vault),
            Err(CloudSpeechError::Configuration)
        ));
    }

    #[test]
    fn newly_supported_speech_routes_admit_only_listed_regions_before_reading_a_key() {
        let vault = InMemoryCredentialStore::default();
        for (provider, allowed) in [
            (
                CloudSpeechProvider::AssemblyAi,
                CloudSpeechRegion::UnitedStates,
            ),
            (
                CloudSpeechProvider::ElevenLabs,
                CloudSpeechRegion::Singapore,
            ),
            (
                CloudSpeechProvider::MistralVoxtral,
                CloudSpeechRegion::Global,
            ),
        ] {
            let settings =
                CloudSpeechSettings::new(provider, allowed, suggested_model(provider).into());
            assert!(matches!(
                open_route(&settings, "ru", &vault),
                Err(CloudSpeechError::Authentication)
            ));
        }
        for (provider, rejected) in [
            (CloudSpeechProvider::AssemblyAi, CloudSpeechRegion::India),
            (
                CloudSpeechProvider::MistralVoxtral,
                CloudSpeechRegion::EuropeanUnion,
            ),
        ] {
            let settings =
                CloudSpeechSettings::new(provider, rejected, suggested_model(provider).into());
            assert!(matches!(
                open_route(&settings, "ru", &vault),
                Err(CloudSpeechError::Configuration)
            ));
        }
    }
    #[test]
    fn aws_settings_and_transport_admit_the_same_exact_regions() {
        let settings_regions = CloudSpeechProvider::AwsTranscribe
            .regions()
            .iter()
            .map(|region| region.label())
            .collect::<Vec<_>>();
        assert_eq!(
            settings_regions.as_slice(),
            aws_transcribe::AWS_TRANSCRIBE_REGIONS
        );
    }

    #[test]
    fn aws_credential_normalization_preserves_large_temporary_tokens() {
        let token = "fixture".repeat(2048);
        let json = serde_json::json!({
            "AccessKeyId": "EXAMPLE",
            "SecretAccessKey": "test/secret+value",
            "SessionToken": token.as_str(),
        });
        let compact = normalize_aws_transcribe_credential(&json.to_string()).unwrap();
        assert!(compact.len() > 4096);
        let document = AwsIamCredentialDocument::parse(&compact).unwrap();
        assert!(document
            .session_token
            .as_deref()
            .is_some_and(|value| value == &token));
        assert!(document.credentials().is_ok());
        assert!(normalize_aws_transcribe_credential("{}").is_err());
    }
}
