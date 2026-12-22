//! Translate saved speech choices into a consent recipient and an unopened
//! recognizer. Credentials stay in the native vault until the route is opened.
//! Network traffic begins only with a requested verification or meeting grant.

mod chunked;
mod credentials;
mod disclosure;
mod failure;
mod streaming;
#[cfg(test)]
mod tests;

pub use chunked::{
    chunked_speech_details, verify_azure_fast_credentials_with_key,
    verify_chunked_connection_with_synthetic_audio, ChunkedSpeechDetails,
};
#[cfg(target_os = "windows")]
pub use credentials::cloud_speech_credential_store;
#[cfg(target_os = "macos")]
pub use credentials::cloud_speech_keychain;
pub use credentials::{
    can_reuse_credential, normalize_aws_transcribe_credential, rechecks_saved_route,
    same_credential,
};
pub use disclosure::{streaming_regional_endpoint, SpeechDisclosure};
pub use failure::{failure_copy, local_failure, reported_failure};

use credentials::load_credential;
use freely_app::CloudSpeechRoute;
use freely_cloud_stt::{assemblyai, elevenlabs, openai_realtime, voxtral};
use freely_llm::CredentialStoring;
use freely_storage::{
    CloudSpeechProvider, CloudSpeechSettings, AWS_TRANSCRIBE_STANDARD_MODEL,
    AZURE_FAST_TRANSCRIPTION_PROFILE_ID,
};
use freely_stt::CloudSpeechError;

/// Bind a Mac session failure to the exact reviewed route and credential
/// without adding a vault ID, project or endpoint to the session snapshot.
#[cfg(target_os = "macos")]
pub fn speech_route_id(settings: &CloudSpeechSettings) -> Option<[u8; 32]> {
    use sha2::{Digest, Sha256};
    Some(Sha256::digest(serde_json::to_vec(settings).ok()?).into())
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

fn google_recognizer_resource(project: &str, region: &str) -> String {
    format!("projects/{project}/locations/{region}/recognizers/_")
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
    streaming::open_route(settings, speech_language, &key)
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
    streaming::verify(settings, speech_language, &key).await
}

/// Checks a provisioned credential before publishing it to a native vault.
pub async fn verify_connection_with_credential(
    settings: &CloudSpeechSettings,
    speech_language: &str,
    credential: &str,
) -> Result<(), CloudSpeechError> {
    validate_settings(settings)?;
    streaming::verify(settings, speech_language, credential).await
}

fn validate_settings(settings: &CloudSpeechSettings) -> Result<(), CloudSpeechError> {
    if !settings.valid() {
        return Err(CloudSpeechError::Configuration);
    }
    Ok(())
}

/// Whether the service listens for the speech language chosen in Freely. The
/// others keep a language of their own with the connection.
pub fn uses_speech_language(provider: CloudSpeechProvider) -> bool {
    !matches!(
        provider,
        CloudSpeechProvider::AwsTranscribe
            | CloudSpeechProvider::GoogleCloudSpeech
            | CloudSpeechProvider::YandexSpeechKit
            | CloudSpeechProvider::AzureFast
    )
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
