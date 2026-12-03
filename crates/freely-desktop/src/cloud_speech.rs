use freely_app::{CloudSpeechRecipient, CloudSpeechRoute};
use freely_cloud_stt::{
    assemblyai, aws_transcribe, deepgram, elevenlabs, google_speech, openai_realtime, voxtral,
    yandex_speechkit,
};
use freely_llm::{credential_scope_digest, CredentialStoring, AWS_TRANSCRIBE_CREDENTIAL_MAX_BYTES};
use freely_storage::{
    CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings, AWS_TRANSCRIBE_STANDARD_MODEL,
    AZURE_FAST_TRANSCRIPTION_PROFILE_ID,
};
use freely_stt::CloudSpeechError;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use zeroize::Zeroizing;

mod chunked;
pub use chunked::{
    chunked_speech_details, verify_azure_fast_credentials_with_key,
    verify_chunked_connection_with_synthetic_audio, ChunkedSpeechDetails,
};

enum Recognizer {
    Deepgram(deepgram::DeepgramRecognizer),
    OpenAi(openai_realtime::OpenAiRealtimeRecognizer),
    AssemblyAi(assemblyai::AssemblyAiRecognizer),
    ElevenLabs(elevenlabs::ElevenLabsRecognizer),
    Voxtral(voxtral::VoxtralRecognizer),
    AwsTranscribe(aws_transcribe::AwsTranscribeRecognizer),
    GoogleCloudSpeech(google_speech::GoogleSpeechRecognizer),
    YandexSpeechKit(yandex_speechkit::YandexSpeechKitRecognizer),
}

pub fn suggested_model(provider: CloudSpeechProvider) -> &'static str {
    match provider {
        CloudSpeechProvider::Deepgram => "nova-3",
        CloudSpeechProvider::OpenAiRealtime => openai_realtime::DEFAULT_MODEL_ID,
        CloudSpeechProvider::AssemblyAi => assemblyai::DEFAULT_MODEL_ID,
        CloudSpeechProvider::ElevenLabs => elevenlabs::DEFAULT_MODEL_ID,
        CloudSpeechProvider::MistralVoxtral => voxtral::DEFAULT_MODEL_ID,
        CloudSpeechProvider::AwsTranscribe => AWS_TRANSCRIBE_STANDARD_MODEL,
        CloudSpeechProvider::GoogleCloudSpeech => "long",
        CloudSpeechProvider::AzureFast => AZURE_FAST_TRANSCRIPTION_PROFILE_ID,
        CloudSpeechProvider::YandexSpeechKit => "general",
        CloudSpeechProvider::GroqWhisper => freely_cloud_stt::chunked::GROQ_DEFAULT_MODEL_ID,
        CloudSpeechProvider::OpenAiCompatibleTranscription => "",
    }
}

fn credential_account(settings: &CloudSpeechSettings) -> String {
    let id = settings.credential_id;
    if let Some(endpoint) = &settings.compatible_endpoint {
        let recipient = credential_scope_digest(endpoint.url());
        return format!("{id}/{recipient}");
    }
    let scope = match settings.region {
        CloudSpeechRegion::GoogleCloudSpeech(region) => google_recognizer_resource(
            settings.google_project.as_deref().unwrap_or_default(),
            region.code(),
        ),
        CloudSpeechRegion::AzureSpeech(region) => region.code().to_owned(),
        CloudSpeechRegion::YandexSpeechKit(region) => region.code().to_owned(),
        _ => return id.to_string(),
    };
    let recipient = credential_scope_digest(&scope);
    format!("{id}/{recipient}")
}

fn google_recognizer_resource(project: &str, region: &str) -> String {
    format!("projects/{project}/locations/{region}/recognizers/_")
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
    validate_settings(settings)?;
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
        Recognizer::GoogleCloudSpeech(recognizer) => {
            // The gRPC host is shared by projects. The recognizer resource pins
            // the disclosed destination to the exact quota and billing project.
            let resource =
                google_recognizer_resource(recognizer.project(), recognizer.region().as_str());
            let endpoint = format!("{}/v2/{resource}", recognizer.endpoint());
            CloudSpeechRoute::new(recipient(&endpoint), Arc::new(recognizer))
        }
        Recognizer::YandexSpeechKit(recognizer) => {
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
    validate_settings(settings)?;
    let key = load_credential(credentials)?;
    verify_connection_with_credential(settings, speech_language, &key).await
}

/// Checks a provisioned credential before publishing it to a native vault.
pub async fn verify_connection_with_credential(
    settings: &CloudSpeechSettings,
    speech_language: &str,
    credential: &str,
) -> Result<(), CloudSpeechError> {
    validate_settings(settings)?;
    match configure(settings, speech_language, credential)? {
        Recognizer::Deepgram(recognizer) => recognizer.verify_connection().await,
        Recognizer::OpenAi(recognizer) => recognizer.verify_connection().await,
        Recognizer::AssemblyAi(recognizer) => recognizer.verify_connection().await,
        Recognizer::ElevenLabs(recognizer) => recognizer.verify_connection().await,
        Recognizer::Voxtral(recognizer) => recognizer.verify_connection().await,
        Recognizer::AwsTranscribe(recognizer) => recognizer.verify_connection().await,
        Recognizer::GoogleCloudSpeech(recognizer) => recognizer.verify_connection().await,
        Recognizer::YandexSpeechKit(recognizer) => recognizer.verify_connection().await,
    }
}

fn validate_settings(settings: &CloudSpeechSettings) -> Result<(), CloudSpeechError> {
    if !settings.valid() {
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

/// Language sent to the selected service. `None` omits a language override.
pub fn recognition_language(
    settings: &CloudSpeechSettings,
    speech_language: &str,
) -> Option<String> {
    match settings.provider {
        CloudSpeechProvider::Deepgram => Some(if speech_language.eq_ignore_ascii_case("auto") {
            "multi".into()
        } else {
            speech_language.into()
        }),
        CloudSpeechProvider::AwsTranscribe => settings.aws_language_code.clone(),
        CloudSpeechProvider::GoogleCloudSpeech
        | CloudSpeechProvider::YandexSpeechKit
        | CloudSpeechProvider::AzureFast => settings.locale.clone(),
        provider => {
            let language = speech_language.to_ascii_lowercase();
            match language.as_str() {
                "auto" | "multi" => None,
                "zh-cn" | "zh-tw" | "zh-hk" if provider == CloudSpeechProvider::OpenAiRealtime => {
                    Some(language)
                }
                _ => language.split('-').next().map(str::to_owned),
            }
        }
    }
}

fn configure(
    settings: &CloudSpeechSettings,
    speech_language: &str,
    key: &str,
) -> Result<Recognizer, CloudSpeechError> {
    let language = recognition_language(settings, speech_language);
    match settings.provider {
        CloudSpeechProvider::Deepgram => {
            let region = match settings.region {
                CloudSpeechRegion::Global => deepgram::DeepgramRegion::Global,
                CloudSpeechRegion::EuropeanUnion => deepgram::DeepgramRegion::EuropeanUnion,
                _ => return Err(CloudSpeechError::Configuration),
            };
            let recognizer = deepgram::DeepgramRecognizer::new(
                region,
                settings.model.clone(),
                language.ok_or(CloudSpeechError::Configuration)?,
                key,
            )?;
            Ok(Recognizer::Deepgram(recognizer))
        }
        CloudSpeechProvider::OpenAiRealtime => {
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
                language.into_iter().collect(),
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
                language,
                key,
            )?;
            Ok(Recognizer::ElevenLabs(recognizer))
        }
        CloudSpeechProvider::MistralVoxtral => Ok(Recognizer::Voxtral(
            voxtral::VoxtralRecognizer::new(settings.model.clone(), language, key)?,
        )),
        CloudSpeechProvider::AwsTranscribe => {
            let CloudSpeechRegion::AwsTranscribe(region) = settings.region else {
                return Err(CloudSpeechError::Configuration);
            };
            let language = language.as_deref().ok_or(CloudSpeechError::Configuration)?;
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
        CloudSpeechProvider::GoogleCloudSpeech => {
            let CloudSpeechRegion::GoogleCloudSpeech(region) = settings.region else {
                return Err(CloudSpeechError::Configuration);
            };
            let project = settings
                .google_project
                .as_deref()
                .ok_or(CloudSpeechError::Configuration)?;
            let locale = language.as_deref().ok_or(CloudSpeechError::Configuration)?;
            Ok(Recognizer::GoogleCloudSpeech(
                google_speech::GoogleSpeechRecognizer::new(
                    region.code().parse()?,
                    project,
                    &settings.model,
                    locale,
                    key,
                )?,
            ))
        }
        CloudSpeechProvider::YandexSpeechKit => {
            let CloudSpeechRegion::YandexSpeechKit(region) = settings.region else {
                return Err(CloudSpeechError::Configuration);
            };
            let region = yandex_speechkit::YandexSpeechKitRegion::from_id(region.code())
                .ok_or(CloudSpeechError::Configuration)?;
            let locale = language.as_deref().ok_or(CloudSpeechError::Configuration)?;
            Ok(Recognizer::YandexSpeechKit(
                yandex_speechkit::YandexSpeechKitRecognizer::new(
                    region,
                    &settings.model,
                    locale,
                    key,
                )?,
            ))
        }
        CloudSpeechProvider::AzureFast
        | CloudSpeechProvider::GroqWhisper
        | CloudSpeechProvider::OpenAiCompatibleTranscription => {
            Err(CloudSpeechError::Configuration)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_llm::InMemoryCredentialStore;
    use freely_storage::{AzureSpeechRegion, GoogleCloudSpeechRegion, YandexSpeechKitRegion};

    #[test]
    fn the_disclosed_language_matches_each_adapter_argument() {
        let mut settings = CloudSpeechSettings::new(
            CloudSpeechProvider::Deepgram,
            CloudSpeechRegion::Global,
            "fixture-model".into(),
        );
        assert_eq!(
            recognition_language(&settings, "en-US").as_deref(),
            Some("en-US")
        );
        assert_eq!(
            recognition_language(&settings, "auto").as_deref(),
            Some("multi")
        );

        settings.provider = CloudSpeechProvider::OpenAiRealtime;
        assert_eq!(
            recognition_language(&settings, "en-US").as_deref(),
            Some("en")
        );
        assert_eq!(
            recognition_language(&settings, "zh-HK").as_deref(),
            Some("zh-hk")
        );
        assert_eq!(recognition_language(&settings, "auto"), None);

        settings.provider = CloudSpeechProvider::GroqWhisper;
        assert_eq!(
            recognition_language(&settings, "ru-RU").as_deref(),
            Some("ru")
        );
        assert_eq!(recognition_language(&settings, "auto"), None);

        settings.provider = CloudSpeechProvider::AwsTranscribe;
        settings.aws_language_code = Some("en-GB".into());
        assert_eq!(
            recognition_language(&settings, "ru").as_deref(),
            Some("en-GB")
        );

        settings.provider = CloudSpeechProvider::YandexSpeechKit;
        settings.locale = Some("ru-RU".into());
        assert_eq!(
            recognition_language(&settings, "en").as_deref(),
            Some("ru-RU")
        );
    }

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

    #[test]
    fn google_scope_binds_the_stored_token_and_the_displayed_recipient_to_the_project() {
        let saved = CloudSpeechSettings::new_google(
            GoogleCloudSpeechRegion::Eu,
            "fixture-project".into(),
            "ru-RU".into(),
            "chirp_3".into(),
        );
        let mut retargeted = saved.clone();
        retargeted.google_project = Some("other-fixture-project".into());
        assert_ne!(credential_account(&saved), credential_account(&retargeted));
        retargeted.google_project.clone_from(&saved.google_project);
        retargeted.region = CloudSpeechRegion::GoogleCloudSpeech(GoogleCloudSpeechRegion::Us);
        assert_ne!(credential_account(&saved), credential_account(&retargeted));

        let vault = InMemoryCredentialStore::default();
        vault.save("fixture-google-oauth-token").unwrap();
        let route = open_route(&saved, "en-US", &vault).unwrap();
        assert_eq!(route.recipient().region, "eu");
        assert_eq!(route.recipient().model_id, "chirp_3");
        assert_eq!(
            route.recipient().endpoint,
            "https://eu-speech.googleapis.com/v2/projects/fixture-project/locations/eu/recognizers/_",
        );
        let Recognizer::GoogleCloudSpeech(recognizer) =
            configure(&saved, "en-US", "fixture-google-oauth-token").unwrap()
        else {
            panic!("expected Google Cloud Speech");
        };
        assert_eq!(recognizer.language(), "ru-RU");
    }

    #[test]
    fn regional_speech_vault_records_cannot_follow_a_route_to_another_region() {
        let azure = CloudSpeechSettings::new_azure_fast(AzureSpeechRegion::EastUs2, "ru-RU".into());
        let mut retargeted_azure = azure.clone();
        retargeted_azure.region = CloudSpeechRegion::AzureSpeech(AzureSpeechRegion::EastUs);
        assert_ne!(
            credential_account(&azure),
            credential_account(&retargeted_azure)
        );

        let yandex = CloudSpeechSettings::new_yandex(
            YandexSpeechKitRegion::Russia,
            "ru-RU".into(),
            "general:rc".into(),
        );
        let mut retargeted_yandex = yandex.clone();
        retargeted_yandex.region =
            CloudSpeechRegion::YandexSpeechKit(YandexSpeechKitRegion::Kazakhstan);
        assert_ne!(
            credential_account(&yandex),
            credential_account(&retargeted_yandex)
        );

        let vault = InMemoryCredentialStore::default();
        vault.save("fixture-speechkit-api-key").unwrap();
        let route = open_route(&retargeted_yandex, "en-US", &vault).unwrap();
        assert_eq!(route.recipient().region, "kz1");
        assert_eq!(
            route.recipient().endpoint,
            "https://stt.api.ml.yandexcloud.kz:443"
        );
        assert_eq!(route.recipient().model_id, "general:rc");
        let Recognizer::YandexSpeechKit(recognizer) =
            configure(&retargeted_yandex, "en-US", "fixture-speechkit-api-key").unwrap()
        else {
            panic!("expected Yandex SpeechKit");
        };
        assert_eq!(recognizer.language_code(), "ru-RU");
    }
}
