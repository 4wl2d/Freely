use super::load_credential;
use freely_app::{CloudSpeechRecipient, CloudSpeechRoute};
use freely_cloud_stt::chunked::{
    ChunkedSpeechProfile, ChunkedSpeechRecognizer, ChunkedSpeechTiming, GROQ_ENDPOINT,
};
use freely_llm::CredentialStoring;
use freely_storage::{CloudSpeechProvider, CloudSpeechSettings, CompatibleSpeechAuthentication};
use freely_stt::CloudSpeechError;
use reqwest::Url;
use std::{sync::Arc, time::Duration};

/// File transcription sends completed chunks and yields final text only.
/// The displayed endpoint and timing describe the exact configured route.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChunkedSpeechDetails {
    pub recipient: CloudSpeechRecipient,
    pub origin: String,
    pub timing: ChunkedSpeechTiming,
    pub authentication: CompatibleSpeechAuthentication,
    pub minimum_billed_audio_per_request: Option<Duration>,
}

pub fn chunked_speech_details(
    settings: &CloudSpeechSettings,
) -> Result<ChunkedSpeechDetails, CloudSpeechError> {
    if !settings.valid() {
        return Err(CloudSpeechError::Configuration);
    }
    let (profile, endpoint, authentication, minimum_billed_audio_per_request) =
        match (settings.provider, settings.compatible_endpoint.as_ref()) {
            (CloudSpeechProvider::GroqWhisper, None) => (
                ChunkedSpeechProfile::Groq,
                GROQ_ENDPOINT,
                CompatibleSpeechAuthentication::ApiKey,
                // Groq's file endpoint bills a minimum of ten seconds per request.
                Some(Duration::from_secs(10)),
            ),
            (CloudSpeechProvider::OpenAiCompatibleTranscription, Some(compatible)) => (
                ChunkedSpeechProfile::OpenAiCompatible,
                compatible.url(),
                compatible.authentication,
                None,
            ),
            _ => return Err(CloudSpeechError::Configuration),
        };
    let origin = Url::parse(endpoint)
        .map_err(|_| CloudSpeechError::Configuration)?
        .origin()
        .ascii_serialization();
    Ok(ChunkedSpeechDetails {
        recipient: CloudSpeechRecipient {
            provider: settings.provider.label().into(),
            region: settings.region.label().into(),
            endpoint: endpoint.into(),
            model_id: settings.model.clone(),
        },
        origin,
        timing: profile.timing(),
        authentication,
        minimum_billed_audio_per_request,
    })
}

pub(super) fn open_route(
    settings: &CloudSpeechSettings,
    speech_language: &str,
    vault: &dyn CredentialStoring,
) -> Result<CloudSpeechRoute, CloudSpeechError> {
    let details = chunked_speech_details(settings)?;
    let credential = match details.authentication {
        CompatibleSpeechAuthentication::ApiKey => Some(load_credential(vault)?),
        CompatibleSpeechAuthentication::NoAuth => None,
    };
    let recognizer = configure(
        settings.provider,
        &details,
        speech_language,
        credential.as_deref().map(String::as_str),
    )?;
    Ok(CloudSpeechRoute::new(
        details.recipient,
        Arc::new(recognizer),
    ))
}

/// Call only after the user approves sending a generated WAV to the exact
/// recipient and any applicable charges. This request cannot read meeting audio.
pub async fn verify_chunked_connection_with_synthetic_audio(
    settings: &CloudSpeechSettings,
    speech_language: &str,
    credential: Option<&str>,
) -> Result<(), CloudSpeechError> {
    let details = chunked_speech_details(settings)?;
    configure(settings.provider, &details, speech_language, credential)?
        .verify_with_synthetic_audio()
        .await
}

fn configure(
    provider: CloudSpeechProvider,
    details: &ChunkedSpeechDetails,
    speech_language: &str,
    credential: Option<&str>,
) -> Result<ChunkedSpeechRecognizer, CloudSpeechError> {
    let language = speech_language.to_ascii_lowercase();
    let language = match language.as_str() {
        "auto" | "multi" => None,
        _ => language.split('-').next().map(str::to_owned),
    };
    let model = details.recipient.model_id.clone();
    match (provider, details.authentication, credential) {
        (CloudSpeechProvider::GroqWhisper, CompatibleSpeechAuthentication::ApiKey, Some(key)) => {
            ChunkedSpeechRecognizer::groq(model, language, key)
        }
        (
            CloudSpeechProvider::OpenAiCompatibleTranscription,
            CompatibleSpeechAuthentication::ApiKey,
            Some(key),
        ) => ChunkedSpeechRecognizer::openai_compatible(
            &details.recipient.endpoint,
            model,
            language,
            Some(key),
        ),
        (
            CloudSpeechProvider::OpenAiCompatibleTranscription,
            CompatibleSpeechAuthentication::NoAuth,
            None,
        ) => ChunkedSpeechRecognizer::openai_compatible(
            &details.recipient.endpoint,
            model,
            language,
            None,
        ),
        (_, CompatibleSpeechAuthentication::ApiKey, None) => Err(CloudSpeechError::Authentication),
        _ => Err(CloudSpeechError::Configuration),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud_speech::{
        credential_account, open_route as open_desktop_route, verify_connection,
    };
    use freely_cloud_stt::chunked::{ChunkedSpeechTimeOrigin, GROQ_DEFAULT_MODEL_ID};
    use freely_llm::InMemoryCredentialStore;
    use freely_storage::{CloudSpeechRegion, CompatibleSpeechEndpoint};

    const URL: &str = "https://speech.example.invalid:8181/Team/audio/transcriptions";

    fn compatible(
        url: &str,
        authentication: CompatibleSpeechAuthentication,
    ) -> CloudSpeechSettings {
        let endpoint = CompatibleSpeechEndpoint::new(url, authentication).unwrap();
        CloudSpeechSettings::new_openai_compatible(endpoint, "Exact-Model".into())
    }

    #[test]
    fn route_matches_the_disclosed_recipient_and_only_allows_deliberate_no_auth() {
        let mut settings = compatible(URL, CompatibleSpeechAuthentication::NoAuth);
        let no_stored_key = InMemoryCredentialStore::default();
        let details = chunked_speech_details(&settings).unwrap();
        assert_eq!(details.origin, "https://speech.example.invalid:8181");
        assert_eq!(details.recipient.endpoint, URL);
        assert_eq!(details.recipient.region, "Configured server");
        assert_eq!(details.recipient.model_id, "Exact-Model");
        assert_eq!(details.timing.quiet_period, Duration::from_millis(450));
        assert_eq!(details.timing.max_utterance, Duration::from_secs(15));
        assert_eq!(details.timing.request_timeout, Duration::from_secs(25));
        assert_eq!(
            details.timing.time_origin,
            ChunkedSpeechTimeOrigin::CaptureWindow
        );
        assert_eq!(details.minimum_billed_audio_per_request, None);
        let route = open_desktop_route(&settings, "ru-RU", &no_stored_key).unwrap();
        assert_eq!(route.recipient(), &details.recipient);

        settings
            .compatible_endpoint
            .as_mut()
            .unwrap()
            .authentication = CompatibleSpeechAuthentication::ApiKey;
        assert!(matches!(
            open_desktop_route(&settings, "ru-RU", &no_stored_key),
            Err(CloudSpeechError::Authentication),
        ));
    }

    #[test]
    fn changing_even_the_case_of_the_url_path_does_not_reuse_the_vault_account() {
        let saved = compatible(URL, CompatibleSpeechAuthentication::ApiKey);
        let mut retargeted = compatible(
            &URL.replace("/Team/", "/team/"),
            CompatibleSpeechAuthentication::ApiKey,
        );
        retargeted.credential_id = saved.credential_id;

        assert_ne!(credential_account(&saved), credential_account(&retargeted));
        assert_eq!(saved.credential_id, retargeted.credential_id);
    }

    #[tokio::test]
    async fn generic_probe_does_not_send_audio_and_groq_requires_its_own_key() {
        let vault = InMemoryCredentialStore::default();
        let settings = CloudSpeechSettings::new(
            CloudSpeechProvider::GroqWhisper,
            CloudSpeechRegion::Global,
            GROQ_DEFAULT_MODEL_ID.into(),
        );
        let details = chunked_speech_details(&settings).unwrap();
        assert_eq!(details.recipient.endpoint, GROQ_ENDPOINT);
        assert_eq!(
            details.minimum_billed_audio_per_request,
            Some(Duration::from_secs(10))
        );
        assert_eq!(
            details.timing.time_origin,
            ChunkedSpeechTimeOrigin::ProviderSegments
        );
        assert_eq!(
            verify_connection(&settings, "auto", &vault).await,
            Err(CloudSpeechError::Configuration),
        );
        assert!(matches!(
            open_desktop_route(&settings, "auto", &vault),
            Err(CloudSpeechError::Authentication),
        ));
    }
}
