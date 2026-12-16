use super::credentials::credential_account;
use super::streaming::{configure, Recognizer};
use super::*;
use freely_cloud_stt::aws_transcribe;
use freely_llm::InMemoryCredentialStore;
use freely_storage::{
    AwsTranscribeRegion, AzureSpeechRegion, CloudSpeechRegion, CompatibleSpeechAuthentication,
    CompatibleSpeechEndpoint, GoogleCloudSpeechRegion, YandexSpeechKitRegion,
};

fn fixture_route(provider: CloudSpeechProvider) -> CloudSpeechSettings {
    let model = suggested_model(provider).to_owned();
    match provider {
        CloudSpeechProvider::AwsTranscribe => {
            CloudSpeechSettings::new_aws(AwsTranscribeRegion::EuropeCentral1, "en-US".into(), model)
        }
        CloudSpeechProvider::GoogleCloudSpeech => CloudSpeechSettings::new_google(
            GoogleCloudSpeechRegion::Eu,
            "fixture-project".into(),
            "en-US".into(),
            model,
        ),
        CloudSpeechProvider::YandexSpeechKit => {
            CloudSpeechSettings::new_yandex(YandexSpeechKitRegion::Russia, "ru-RU".into(), model)
        }
        CloudSpeechProvider::AzureFast => {
            CloudSpeechSettings::new_azure_fast(AzureSpeechRegion::EastUs, "en-US".into())
        }
        CloudSpeechProvider::OpenAiCompatibleTranscription => {
            let endpoint = CompatibleSpeechEndpoint::new(
                "http://127.0.0.1:8080/Team/audio/transcriptions",
                CompatibleSpeechAuthentication::ApiKey,
            )
            .unwrap();
            CloudSpeechSettings::new_openai_compatible(endpoint, "fixture-model".into())
        }
        _ => CloudSpeechSettings::new(provider, CloudSpeechRegion::Global, model),
    }
}

#[test]
fn every_speech_route_can_reject_a_missing_or_invalid_key_and_reopen_after_rotation() {
    for provider in CloudSpeechProvider::catalog() {
        let saved = fixture_route(provider);
        let replacement = fixture_route(provider);
        assert!(saved.valid() && replacement.valid(), "{provider:?}");
        assert!(can_reuse_credential(&saved, &replacement));
        assert!(!same_credential(&saved, &replacement));
        assert!(rechecks_saved_route(&saved, &replacement, false));
        assert!(!rechecks_saved_route(&saved, &replacement, true));
        let mut edited = replacement.clone();
        edited.model.push_str("-other");
        assert!(!rechecks_saved_route(&saved, &edited, false));
        for region in provider.regions().iter().filter(|&&r| r != saved.region) {
            let other_region = CloudSpeechSettings {
                region: *region,
                ..replacement.clone()
            };
            assert!(!can_reuse_credential(&saved, &other_region), "{provider:?}");
        }
        for other in CloudSpeechProvider::catalog().filter(|&other| other != provider) {
            assert!(!can_reuse_credential(&saved, &fixture_route(other)));
        }
        let vault = InMemoryCredentialStore::new(Some("invalid\ncredential".into()));
        assert!(
            matches!(
                open_route(&saved, "en", &vault),
                Err(CloudSpeechError::Authentication)
            ),
            "{provider:?}"
        );
        let keys = if provider == CloudSpeechProvider::AwsTranscribe {
            [
                r#"{"accessKeyId":"EXAMPLE","secretAccessKey":"fixture-secret"}"#,
                r#"{"AccessKeyId":"EXAMPLE2","SecretAccessKey":"fixture-secret","SessionToken":"fixture-sts"}"#,
            ]
        } else {
            ["fixture-original", "fixture-replacement"]
        };
        for (settings, key) in [(&saved, keys[0]), (&replacement, keys[1])] {
            vault.delete().unwrap();
            assert!(
                matches!(
                    open_route(settings, "en", &vault),
                    Err(CloudSpeechError::Authentication)
                ),
                "{provider:?}"
            );
            vault.save(key).unwrap();
            let configured = open_route(settings, "en", &vault).unwrap();
            let recipient = configured.recipient();
            assert_eq!(recipient.provider, provider.label());
            assert_eq!(recipient.model_id, settings.model);
            assert!(!recipient.endpoint.contains(key));
        }
    }
}

#[test]
fn regional_disclosure_matches_the_meeting_recipient() {
    let options = [
        CloudSpeechSettings::new_google(
            GoogleCloudSpeechRegion::Eu,
            "example-project".into(),
            "en-US".into(),
            "long".into(),
        ),
        CloudSpeechSettings::new_yandex(
            YandexSpeechKitRegion::Kazakhstan,
            "ru-RU".into(),
            "general:rc".into(),
        ),
        CloudSpeechSettings::new_azure_fast(AzureSpeechRegion::EastUs, "en-US".into()),
        CloudSpeechSettings::new(
            CloudSpeechProvider::GroqWhisper,
            CloudSpeechRegion::Global,
            suggested_model(CloudSpeechProvider::GroqWhisper).into(),
        ),
    ];
    let vault = InMemoryCredentialStore::new(Some("fixture".into()));
    for settings in options {
        let shown = SpeechDisclosure::for_meeting(&settings, "ru-RU").unwrap();
        let route = open_route(&settings, "ru-RU", &vault).unwrap();
        assert_eq!(shown.endpoint(), Some(route.recipient().endpoint.as_str()));
        assert_eq!(
            shown.language.as_deref(),
            Some(settings.locale.as_deref().unwrap_or("ru"))
        );
        assert_eq!(shown.chunks().is_some(), settings.provider.is_chunked());
    }
}

#[test]
fn disclosure_uses_the_recognizer_language_even_without_a_regional_endpoint() {
    let openai = CloudSpeechSettings::new(
        CloudSpeechProvider::OpenAiRealtime,
        CloudSpeechRegion::Global,
        suggested_model(CloudSpeechProvider::OpenAiRealtime).into(),
    );
    let automatic = SpeechDisclosure::for_meeting(&openai, "auto").unwrap();
    assert_eq!(automatic.language, None);
    assert!(automatic.chunks().is_none());
    let english = SpeechDisclosure::for_meeting(&openai, "en-US").unwrap();
    assert_eq!(english.language.as_deref(), Some("en"));
    assert_eq!(english.endpoint(), None);
    let deepgram = CloudSpeechSettings::new(
        CloudSpeechProvider::Deepgram,
        CloudSpeechRegion::Global,
        suggested_model(CloudSpeechProvider::Deepgram).into(),
    );
    assert_eq!(
        SpeechDisclosure::for_meeting(&deepgram, "auto")
            .unwrap()
            .language
            .as_deref(),
        Some("multi")
    );
}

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
    assert_eq!(
        streaming_regional_endpoint(saved.region, saved.google_project.as_deref()).as_deref(),
        Some(route.recipient().endpoint.as_str())
    );
    assert!(streaming_regional_endpoint(saved.region, Some("partial-")).is_none());
    assert!(streaming_regional_endpoint(saved.region, Some("")).is_none());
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
    assert_eq!(
        streaming_regional_endpoint(retargeted_yandex.region, None).as_deref(),
        Some(route.recipient().endpoint.as_str())
    );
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

#[test]
fn changing_models_preserves_the_vault_scope_but_retargeting_does_not() {
    let mut selected = CloudSpeechSettings::new_google(
        GoogleCloudSpeechRegion::Eu,
        "fixture-project".into(),
        "en-US".into(),
        "long".into(),
    );
    let saved = selected.clone();
    selected.model = "chirp_3".into();
    assert!(same_credential(&saved, &selected));
    selected.google_project = Some("different-project".into());
    assert!(!same_credential(&saved, &selected));
    let mut replacement = saved.clone();
    replacement.credential_id = uuid::Uuid::new_v4();
    assert!(!same_credential(&saved, &replacement));
}
