use freely_app::{CloudSpeechRecipient, CloudSpeechRoute};
use freely_cloud_stt::{deepgram, openai_realtime::OpenAiRealtimeRecognizer};
use freely_llm::CredentialStoring;
use freely_storage::{CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings};
use freely_stt::CloudSpeechError;
use std::sync::Arc;

enum Recognizer {
    Deepgram(deepgram::DeepgramRecognizer),
    OpenAi(OpenAiRealtimeRecognizer),
}

#[cfg(target_os = "macos")]
pub fn cloud_speech_keychain(
    settings: &CloudSpeechSettings,
) -> freely_llm::macos_keychain::KeychainCredentialStore {
    freely_llm::macos_keychain::KeychainCredentialStore::new(
        format!(
            "local.freely.desktop.speech.{}",
            settings.provider.credential_namespace()
        ),
        settings.credential_id.to_string(),
    )
}

#[cfg(target_os = "windows")]
pub fn cloud_speech_credential_store(
    settings: &CloudSpeechSettings,
) -> freely_llm::windows_credman::WindowsCredentialStore {
    freely_llm::windows_credman::WindowsCredentialStore::new(format!(
        "Freely/Desktop/speech/{}/{}",
        settings.provider.credential_namespace(),
        settings.credential_id
    ))
}

/// Loads credentials and builds the exact recipient route. No socket is opened
/// until the coordinator starts an authorized audio source.
pub fn open_route(
    settings: &CloudSpeechSettings,
    speech_language: &str,
    credentials: &dyn CredentialStoring,
) -> Result<CloudSpeechRoute, CloudSpeechError> {
    let recognizer = configure(settings, speech_language, credentials)?;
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
    })
}

/// Checks the selected API connection in settings without using either audio source.
pub async fn verify_connection(
    settings: &CloudSpeechSettings,
    speech_language: &str,
    credentials: &dyn CredentialStoring,
) -> Result<(), CloudSpeechError> {
    match configure(settings, speech_language, credentials)? {
        Recognizer::Deepgram(recognizer) => recognizer.verify_connection().await,
        Recognizer::OpenAi(recognizer) => recognizer.verify_connection().await,
    }
}

fn configure(
    settings: &CloudSpeechSettings,
    speech_language: &str,
    credentials: &dyn CredentialStoring,
) -> Result<Recognizer, CloudSpeechError> {
    if settings.credential_id.is_nil()
        || (settings.provider == CloudSpeechProvider::OpenAiRealtime
            && settings.region != CloudSpeechRegion::Global)
    {
        return Err(CloudSpeechError::Configuration);
    }
    let key = credentials
        .load()
        .map_err(|_| CloudSpeechError::Authentication)?
        .ok_or(CloudSpeechError::Authentication)?;
    match settings.provider {
        CloudSpeechProvider::Deepgram => {
            let region = match settings.region {
                CloudSpeechRegion::Global => deepgram::DeepgramRegion::Global,
                CloudSpeechRegion::EuropeanUnion => deepgram::DeepgramRegion::EuropeanUnion,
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
                &key,
            )?;
            Ok(Recognizer::Deepgram(recognizer))
        }
        CloudSpeechProvider::OpenAiRealtime => {
            let language = speech_language.to_ascii_lowercase();
            let language = match language.as_str() {
                "auto" | "multi" => None,
                "zh-cn" | "zh-tw" | "zh-hk" => Some(language),
                _ => Some(language.split('-').next().unwrap_or(&language).to_owned()),
            };
            let recognizer = OpenAiRealtimeRecognizer::new(settings.model.clone(), language, &key)?;
            Ok(Recognizer::OpenAi(recognizer))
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
}
