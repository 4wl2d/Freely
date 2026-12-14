use freely_storage::{
    ApiAnswerProvider, ApiAnswerSettings, CloudSpeechProvider, CloudSpeechRegion,
    CloudSpeechSettings, DesktopSettings, DesktopSettingsStore, GrokBuildAnswerSettings,
    LocalAnswerProfile, LocalAnswerSettings, PreferencesError, UserProfile,
};
use serde_json::{json, Value};
use std::fs;
use tempfile::TempDir;
use uuid::Uuid;

#[test]
fn transcription_only_uses_a_disposable_snapshot_without_answer_or_profile_data() {
    let temp = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(temp.path());
    let mut settings = DesktopSettings::default();
    settings
        .select_api_answer(Some(ApiAnswerSettings::new(
            ApiAnswerProvider::OpenAi,
            "model".into(),
        )))
        .unwrap();
    settings.approve_automatic_answers(true).unwrap();
    settings.set_speculative_answers(true).unwrap();
    let mut profile = UserProfile::new("selected profile");
    profile.imported_context = "private context".into();
    settings.preferences.selected_profile_id = Some(profile.id);
    settings.preferences.profiles.push(profile);
    settings.cloud_speech = Some(CloudSpeechSettings::new(
        CloudSpeechProvider::Deepgram,
        CloudSpeechRegion::Global,
        "nova-3".into(),
    ));
    store.open_writer().unwrap().save(&settings).unwrap();

    let (saved, revision) = store.read_with_revision().unwrap();
    assert_eq!(saved.clone().for_meeting(false), settings);
    let transcription = saved.for_meeting(true);
    assert!(!transcription.has_answer_provider());
    assert_eq!(transcription.answer_recipient_id(), None);
    assert!(transcription.preferences.profiles.is_empty());
    assert!(transcription.preferences.selected_profile_id.is_none());
    assert!(!transcription.preferences.ai.automatic_answers);
    assert!(!transcription.preferences.ai.local_speech_triggers_answers);
    assert!(!transcription.preferences.ai.experimental_speculation);
    assert_eq!(transcription.cloud_speech, settings.cloud_speech);
    assert_eq!(transcription.preferences.audio, settings.preferences.audio);
    assert_eq!(store.read_with_revision().unwrap(), (settings, revision));
}

#[test]
fn selecting_a_route_validates_before_replacing_the_previous_recipient() {
    let mut settings = DesktopSettings::default();
    let mut api = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "verified".into());
    let local = LocalAnswerSettings {
        profile: LocalAnswerProfile::Ollama,
        endpoint: LocalAnswerProfile::Ollama.default_endpoint().into(),
        model: "local".into(),
    };
    settings.select_api_answer(Some(api.clone())).unwrap();
    settings.approve_automatic_answers(true).unwrap();
    let approved = settings.clone();
    let mut invalid = local.clone();
    invalid.endpoint = "http://example.invalid".into();
    assert!(settings.select_local_answer(Some(invalid)).is_err());
    let mut invalid = api.clone();
    invalid.credential_id = Uuid::nil();
    assert!(settings.select_api_answer(Some(invalid)).is_err());
    settings.select_local_answer(None).unwrap();
    assert_eq!(settings, approved);

    assert!(api.record_image_input_verification());
    settings.select_api_answer(Some(api.clone())).unwrap();
    assert!(settings.preferences.ai.automatic_answers);
    assert_eq!(
        settings.answer_recipient_id(),
        approved.answer_recipient_id()
    );
    api.set_model("different model".into());
    assert!(api.same_credential(approved.api_answer.as_ref().unwrap()));
    settings.select_api_answer(Some(api)).unwrap();
    assert!(!settings.preferences.ai.automatic_answers);

    settings.approve_automatic_answers(true).unwrap();
    settings.select_local_answer(Some(local.clone())).unwrap();
    assert_eq!(settings.local_answer, Some(local));
    assert!(settings.api_answer.is_none());
    assert!(!settings.preferences.ai.automatic_answers);
    settings.select_local_answer(None).unwrap();
    assert!(!settings.has_answer_provider());
}

#[test]
fn conflicting_providers_cannot_be_approved_even_before_publication() {
    let mut settings = DesktopSettings::default();
    settings.local_answer = Some(LocalAnswerSettings {
        profile: LocalAnswerProfile::Ollama,
        endpoint: LocalAnswerProfile::Ollama.default_endpoint().into(),
        model: "fixture".into(),
    });
    settings.api_answer = Some(ApiAnswerSettings::new(
        ApiAnswerProvider::Xai,
        "fixture".into(),
    ));
    assert!(!settings.can_automate_answers());
    assert_eq!(settings.answer_recipient_id(), None);
    assert_eq!(
        settings.approve_automatic_answers(true),
        Err(PreferencesError::InvalidConfiguration)
    );
}

#[test]
fn automatic_requests_require_an_explicit_choice_for_the_same_model_and_credential() {
    let temp = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(temp.path());
    let mut writer = store.open_writer().unwrap();
    let mut settings = DesktopSettings::default();
    assert!(settings.approve_automatic_answers(true).is_err());
    let selected = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "one".into());
    settings.api_answer = Some(selected.clone());
    settings.preferences.ai.automatic_answers = true;
    writer.save(&settings).unwrap();
    assert!(
        !store
            .read_existing()
            .unwrap()
            .preferences
            .ai
            .automatic_answers
    );

    settings.approve_automatic_answers(false).unwrap();
    assert!(settings
        .api_answer
        .as_mut()
        .unwrap()
        .record_image_input_verification());
    writer.save(&settings).unwrap();
    let mut saved = store.read_existing().unwrap();
    assert!(saved.preferences.ai.automatic_answers);
    assert!(!saved.preferences.ai.local_speech_triggers_answers);
    saved.preferences.ai.local_speech_triggers_answers = true;
    writer.save(&saved).unwrap();
    let downgraded = store.read_existing().unwrap();
    assert!(!downgraded.preferences.ai.automatic_answers);
    assert!(!downgraded.preferences.ai.local_speech_triggers_answers);

    settings.approve_automatic_answers(true).unwrap();
    writer.save(&settings).unwrap();
    assert!(
        store
            .read_existing()
            .unwrap()
            .preferences
            .ai
            .local_speech_triggers_answers
    );
    for replacement in [
        ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "one".into()),
        {
            let mut changed = selected.clone();
            changed.set_model("two".into());
            changed
        },
        {
            let mut changed = selected.clone();
            changed.provider = ApiAnswerProvider::Xai;
            changed
        },
    ] {
        settings.api_answer = Some(replacement);
        writer.save(&settings).unwrap();
        let mut changed = store.read_existing().unwrap();
        assert!(!changed.preferences.ai.automatic_answers);
        assert!(!changed.preferences.ai.local_speech_triggers_answers);
        changed.api_answer = Some(selected.clone());
        writer.save(&changed).unwrap();
        assert!(
            !store
                .read_existing()
                .unwrap()
                .preferences
                .ai
                .automatic_answers
        );
    }
}

#[test]
fn changing_a_loopback_destination_or_enabling_speculation_retires_the_prior_approval() {
    let temp = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(temp.path());
    let mut writer = store.open_writer().unwrap();
    let mut settings = DesktopSettings::default();
    settings.local_answer = Some(LocalAnswerSettings {
        profile: LocalAnswerProfile::Ollama,
        endpoint: "http://127.0.0.1:11434".into(),
        model: "demo".into(),
    });
    settings.approve_automatic_answers(false).unwrap();
    writer.save(&settings).unwrap();
    let mut doc = serde_json::to_value(&settings).unwrap();
    doc["localAnswer"]["endpoint"] = json!("http://127.0.0.1:11435");
    fs::write(store.file_path(), serde_json::to_vec(&doc).unwrap()).unwrap();
    assert!(
        !store
            .read_existing()
            .unwrap()
            .preferences
            .ai
            .automatic_answers
    );
    settings.preferences.ai.experimental_speculation = true;
    writer.save(&settings).unwrap();
    let saved = store.read_with_revision().unwrap().0;
    assert!(!saved.preferences.ai.automatic_answers);
    assert!(!saved.preferences.ai.experimental_speculation);
    assert!(settings.set_speculative_answers(true).is_err());
    settings.approve_automatic_answers(false).unwrap();
    settings.set_speculative_answers(true).unwrap();
    writer.save(&settings).unwrap();
    let mut approved = store.read_existing().unwrap();
    assert!(approved.preferences.ai.experimental_speculation);
    approved.local_answer.as_mut().unwrap().model = "replacement".into();
    writer.save(&approved).unwrap();
    let changed = store.read_existing().unwrap();
    assert!(!changed.preferences.ai.automatic_answers);
    assert!(!changed.preferences.ai.experimental_speculation);
}

#[test]
fn desktop_grok_build_selection_is_exclusive_and_contains_only_the_exact_model() {
    let temp = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(temp.path());
    let mut writer = store.open_writer().unwrap();
    let mut settings = DesktopSettings::default();
    let api = ApiAnswerSettings::new(ApiAnswerProvider::Xai, "api-model".into());
    settings.api_answer = Some(api.clone());

    for rejected in ["auto", "claude-opus-5", "grok-4.7 "] {
        assert!(settings
            .select_grok_build_answer(Some(GrokBuildAnswerSettings {
                model: rejected.into(),
            }))
            .is_err());
        assert_eq!(settings.api_answer.as_ref(), Some(&api));
    }

    let selected = GrokBuildAnswerSettings {
        model: "grok-4.7".into(),
    };
    settings
        .select_grok_build_answer(Some(selected.clone()))
        .unwrap();
    assert!(settings.api_answer.is_none());
    writer.save(&settings).unwrap();
    let document: Value = serde_json::from_slice(&fs::read(store.file_path()).unwrap()).unwrap();
    assert_eq!(document["grokBuildAnswer"], json!({"model": "grok-4.7"}));
    assert_eq!(
        store.read_existing().unwrap().grok_build_answer,
        Some(selected)
    );

    settings.api_answer = Some(api);
    assert!(matches!(
        writer.save(&settings),
        Err(PreferencesError::InvalidConfiguration)
    ));
}

#[test]
fn desktop_api_choice_persists_only_an_exact_model_and_credential_reference() {
    let temp = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(temp.path());
    let mut writer = store.open_writer().unwrap();
    let selected = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "ft:Meeti\u{301}ng:v1".into());
    let mut settings = DesktopSettings::default();
    settings.api_answer = Some(selected.clone());
    writer.save(&settings).unwrap();
    let bytes = fs::read(store.file_path()).unwrap();
    let mut document: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        document["apiAnswer"],
        json!({"provider":"openAi","credentialId": selected.credential_id, "model": selected.model})
    );
    assert_eq!(store.read_existing().unwrap(), settings);

    settings.local_answer = Some(LocalAnswerSettings {
        profile: LocalAnswerProfile::Ollama,
        endpoint: "http://127.0.0.1:11434".into(),
        model: "test-model".into(),
    });
    assert!(matches!(
        writer.save(&settings),
        Err(PreferencesError::InvalidConfiguration)
    ));
    assert_eq!(fs::read(store.file_path()).unwrap(), bytes);

    document["apiAnswer"]["apiKey"] = json!("must-never-be-an-inline-key");
    fs::write(store.file_path(), serde_json::to_vec(&document).unwrap()).unwrap();
    assert!(store.read_existing().is_err());
}

#[test]
fn confirmed_image_input_is_bound_to_the_saved_provider_credential_and_model() {
    let temp = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(temp.path());
    let mut writer = store.open_writer().unwrap();
    let mut selected = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "exact:model".into());
    assert!(!selected.image_input_verified());
    assert!(selected.record_image_input_verification());

    let mut settings = DesktopSettings::default();
    settings.api_answer = Some(selected.clone());
    writer.save(&settings).unwrap();
    let saved = store.read_existing().unwrap().api_answer.unwrap();
    assert!(saved.image_input_verified());

    let mut wrong_key = saved.clone();
    wrong_key.credential_id = uuid::Uuid::new_v4();
    assert!(!wrong_key.image_input_verified());
    let mut wrong_provider = saved.clone();
    wrong_provider.provider = ApiAnswerProvider::Anthropic;
    assert!(!wrong_provider.image_input_verified());
    assert!(!wrong_provider.record_image_input_verification());
    let mut changed_model = saved;
    changed_model.set_model("other".into());
    assert!(!changed_model.image_input_verified());
    changed_model.set_model("exact:model".into());
    assert!(!changed_model.image_input_verified());
}

#[test]
fn xai_image_proof_cannot_cross_responses_providers_or_reuse_an_older_openai_proof() {
    let mut selected = ApiAnswerSettings::new(ApiAnswerProvider::Xai, "fixture-model".into());
    assert!(!selected.image_input_verified());
    assert!(selected.record_image_input_verification());
    let bytes = serde_json::to_vec(&selected).unwrap();
    let mut reopened: ApiAnswerSettings = serde_json::from_slice(&bytes).unwrap();
    assert!(reopened.image_input_verified());
    reopened.provider = ApiAnswerProvider::OpenAi;
    assert!(!reopened.image_input_verified());

    // Desktop v1 only offered OpenAI probes before the proof stored its provider.
    let mut old: ApiAnswerSettings = serde_json::from_value(json!({
        "provider": "openAi",
        "credentialId": selected.credential_id,
        "model": selected.model,
        "imageVerification": {
            "credentialId": selected.credential_id,
            "model": selected.model
        }
    }))
    .unwrap();
    assert!(old.image_input_verified());
    old.provider = ApiAnswerProvider::Xai;
    assert!(!old.image_input_verified());
    assert!(old.record_image_input_verification());
    assert!(old.image_input_verified());
    old.set_model("Fixture-model".into());
    assert!(!old.image_input_verified());
}

#[test]
fn desktop_local_answer_is_optional_and_preserves_the_server_model_id() {
    let temp = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(temp.path());
    let mut writer = store.open_writer().unwrap();
    let mut settings = DesktopSettings::default();
    writer.save(&settings).unwrap();
    let raw: Value = serde_json::from_slice(&fs::read(store.file_path()).unwrap()).unwrap();
    assert!(raw.get("localAnswer").is_none());
    assert_eq!(store.read_existing().unwrap().local_answer, None);

    let connection = LocalAnswerSettings {
        profile: LocalAnswerProfile::LmStudio,
        endpoint: "http://localhost:1234/v1/".into(),
        model: "  Publisher/Model@α  ".into(),
    };
    settings.local_answer = Some(connection.clone());
    writer.save(&settings).unwrap();
    for endpoint in [
        "https://example.invalid/v1",
        "http://name:key@127.0.0.1:1234",
        "http://127.0.0.1:1234/?key=secret",
    ] {
        settings.local_answer.as_mut().unwrap().endpoint = endpoint.into();
        assert_eq!(
            writer.save(&settings),
            Err(PreferencesError::InvalidConfiguration)
        );
        assert_eq!(
            store.read_existing().unwrap().local_answer.as_ref(),
            Some(&connection)
        );
    }

    settings.local_answer = None;
    writer.save(&settings).unwrap();
    assert_eq!(store.read_existing().unwrap().local_answer, None);
}

#[test]
fn local_catalog_ids_preserve_exact_spelling_but_must_be_visible() {
    assert!(freely_storage::valid_local_model_id(
        "  Publisher/Model@α  "
    ));
    for invalid in ["", "   ", "\u{2003}", "line\nbreak"] {
        assert!(
            !freely_storage::valid_local_model_id(invalid),
            "{invalid:?}"
        );
        let mut settings = DesktopSettings::default();
        assert_eq!(
            settings.select_local_answer(Some(LocalAnswerSettings {
                profile: LocalAnswerProfile::LmStudio,
                endpoint: LocalAnswerProfile::LmStudio.default_endpoint().into(),
                model: invalid.into(),
            })),
            Err(PreferencesError::InvalidConfiguration)
        );
        assert!(!settings.has_answer_provider());
    }
}

#[test]
fn desktop_v1_recipient_identity_keeps_its_wire_order() {
    use sha2::{Digest, Sha256};
    let mut settings = DesktopSettings::default();
    let mut api = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "exact-model".into());
    api.credential_id = Uuid::parse_str("11111111-2222-4333-8444-555555555555").unwrap();
    settings.select_api_answer(Some(api)).unwrap();
    let legacy_id: [u8;32] = Sha256::digest(
        br#"[null,["openAi","11111111-2222-4333-8444-555555555555","exact-model"],null,null,null,null]"#
    ).into();
    assert_eq!(settings.answer_recipient_id(), Some(legacy_id));
    settings.approve_automatic_answers(true).unwrap();
    let proof: [u8; 32] = Sha256::new()
        .chain_update(b"desktop-auto-answers-v1")
        .chain_update(legacy_id)
        .chain_update([1, 0])
        .finalize()
        .into();
    assert_eq!(
        serde_json::to_value(settings).unwrap()["automaticAnswerApproval"],
        json!(proof)
    );
}
