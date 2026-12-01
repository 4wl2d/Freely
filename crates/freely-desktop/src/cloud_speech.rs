use freely_app::{CloudSpeechRecipient, CloudSpeechRoute};
use freely_cloud_stt::{deepgram, openai_realtime::OpenAiRealtimeRecognizer};
use freely_llm::CredentialStoring;
use freely_storage::{CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings};
use freely_stt::CloudSpeechError;
use std::sync::Arc;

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
    let recipient = |endpoint: &str| CloudSpeechRecipient {
        provider: settings.provider.label().into(),
        region: settings.region.label().into(),
        endpoint: endpoint.into(),
        model_id: settings.model.clone(),
    };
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
            Ok(CloudSpeechRoute::new(
                recipient(region.endpoint()),
                Arc::new(recognizer),
            ))
        }
        CloudSpeechProvider::OpenAiRealtime => {
            let language = speech_language.to_ascii_lowercase();
            let language = match language.as_str() {
                "auto" | "multi" => None,
                "zh-cn" | "zh-tw" | "zh-hk" => Some(language),
                _ => Some(language.split('-').next().unwrap_or(&language).to_owned()),
            };
            let recognizer = OpenAiRealtimeRecognizer::new(settings.model.clone(), language, &key)?;
            Ok(CloudSpeechRoute::new(
                recipient(recognizer.endpoint()),
                Arc::new(recognizer),
            ))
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
