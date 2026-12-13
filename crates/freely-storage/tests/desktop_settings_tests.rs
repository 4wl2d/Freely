use freely_storage::{
    ApiAnswerProvider, ApiAnswerSettings, AppPreferences, ChatGptAccountRegistration,
    ChatGptPendingRegistration, ChatGptPlanAnswerSettings, ChatGptPlanMetadata,
    CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings, DesktopLocalSpeechModel,
    DesktopSettings, DesktopSettingsStore, GrokBuildAnswerSettings, InterfaceLanguage,
    LocalAnswerProfile, LocalAnswerSettings, MeetingContextPreset, PreferencesError,
    SystemAudioScope, UserProfile, WindowsPanelPosition, DEFAULT_TEXT_SIZE_PERCENT,
    DESKTOP_SETTINGS_FORMAT, DESKTOP_SETTINGS_SCHEMA_VERSION,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use tempfile::TempDir;
use uuid::Uuid;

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
fn hosted_windows_upgrade_seed_is_valid_desktop_v1_settings() {
    let root = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(root.path());
    fs::write(
        store.file_path(),
        include_bytes!("fixtures/windows-upgrade-v1.json"),
    )
    .unwrap();
    let settings = store.read_existing().unwrap();
    assert_eq!(settings.interface_language, InterfaceLanguage::Russian);
    assert!(settings.preferences.onboarding_completed);
}

#[test]
fn desktop_revision_binds_to_the_committed_bytes_of_the_parsed_snapshot() {
    let root = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(root.path());
    let original = DesktopSettings::default();
    assert_eq!(
        store.read_with_revision().unwrap(),
        (original.clone(), None)
    );

    store.open_writer().unwrap().save(&original).unwrap();
    let first = fs::read(store.file_path()).unwrap();
    let (_, revision) = store.read_with_revision().unwrap();
    assert_eq!(revision, Some(Sha256::digest(&first).into()));

    let mut changed = original;
    changed.interface_language = InterfaceLanguage::Russian;
    store.open_writer().unwrap().save(&changed).unwrap();
    let (loaded, new_revision) = store.read_with_revision().unwrap();
    assert_eq!(loaded, changed);
    assert_ne!(revision, new_revision);
}

#[test]
fn position_lock_preserves_other_settings_and_obeys_writer_ownership() {
    let root = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(root.path());
    let mut settings = store.read_existing().unwrap();
    assert!(!settings.preferences.panel.position_locked);
    settings.interface_language = InterfaceLanguage::Russian;
    let mut writer = store.open_writer().unwrap();
    writer.save(&settings).unwrap();
    assert!(matches!(
        store.save_panel_position_lock(true),
        Err(PreferencesError::SettingsInUse)
    ));
    assert_eq!(store.read_existing().unwrap(), settings);
    drop(writer);

    store.save_panel_position_lock(true).unwrap();
    settings.preferences.panel.position_locked = true;
    let reopened = DesktopSettingsStore::new(root.path());
    assert_eq!(reopened.read_existing().unwrap(), settings);
    reopened.save_panel_position_lock(false).unwrap();
    settings.preferences.panel.position_locked = false;
    assert_eq!(store.read_existing().unwrap(), settings);
}

#[test]
fn windows_panel_position_does_not_create_or_change_the_meeting_settings_revision() {
    let root = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(root.path());
    assert_eq!(store.read_windows_panel_position().unwrap(), None);

    let position = WindowsPanelPosition { x: -1100, y: 210 };
    store.save_windows_panel_position(position).unwrap();
    assert_eq!(store.read_with_revision().unwrap().1, None);
    assert_eq!(store.read_windows_panel_position().unwrap(), Some(position));

    store
        .open_writer()
        .unwrap()
        .save(&DesktopSettings::default())
        .unwrap();
    let existing = store.read_with_revision().unwrap();
    let moved = WindowsPanelPosition { x: 140, y: -300 };
    store.save_windows_panel_position(moved).unwrap();

    let reopened = DesktopSettingsStore::new(root.path());
    assert_eq!(reopened.read_windows_panel_position().unwrap(), Some(moved));
    assert_eq!(reopened.read_with_revision().unwrap(), existing);
}

#[test]
fn desktop_text_size_is_optional_on_disk_and_rejects_invalid_values() {
    let root = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(root.path());
    let mut writer = store.open_writer().unwrap();
    let mut settings = DesktopSettings::default();
    writer.save(&settings).unwrap();
    let original: Value = serde_json::from_slice(&fs::read(store.file_path()).unwrap()).unwrap();
    assert!(original.get("appearance").is_none());
    assert_eq!(
        store.read_existing().unwrap().appearance.text_size_percent,
        DEFAULT_TEXT_SIZE_PERCENT
    );

    settings.appearance.text_size_percent = 200;
    writer.save(&settings).unwrap();
    let mut document: Value =
        serde_json::from_slice(&fs::read(store.file_path()).unwrap()).unwrap();
    assert_eq!(document["schemaVersion"], original["schemaVersion"]);
    assert_eq!(document["appearance"], json!({ "textSizePercent": 200 }));
    assert_eq!(store.read_existing().unwrap(), settings);

    settings.appearance.text_size_percent = 199;
    assert_eq!(
        writer.save(&settings),
        Err(PreferencesError::InvalidConfiguration)
    );
    document["appearance"]["textSizePercent"] = json!(199);
    fs::write(store.file_path(), serde_json::to_vec(&document).unwrap()).unwrap();
    assert_eq!(
        store.read_existing(),
        Err(PreferencesError::InvalidConfiguration)
    );
}

#[test]
fn desktop_v1_meeting_presets_preserve_all_custom_profiles_and_their_selection() {
    let temp = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(temp.path());
    let mut writer = store.open_writer().unwrap();
    let mut original = DesktopSettings::default();
    original.preferences.profiles = (0..20)
        .map(|index| UserProfile::new(format!("Existing profile {index}")))
        .collect();
    let selected_custom = original.preferences.profiles[0].id;
    original.preferences.selected_profile_id = Some(selected_custom);
    writer.save(&original).unwrap();
    let mut settings = store.read_existing().unwrap();
    assert_eq!(settings, original);
    assert_eq!(settings.preferences.selected_meeting_preset(), None);

    for preset in MeetingContextPreset::ALL {
        let draft = settings.preferences.meeting_preset(preset);
        assert_eq!(draft.id, preset.id());
        assert_eq!(draft.custom_instructions, preset.default_instructions());
        settings
            .preferences
            .save_meeting_preset(preset, format!("Fixture instructions for {preset:?}"))
            .unwrap();
    }
    assert_eq!(
        settings.preferences.selected_profile_id,
        Some(selected_custom)
    );
    assert_eq!(
        settings.preferences.profiles[..20],
        original.preferences.profiles[..]
    );
    writer.save(&settings).unwrap();

    let preset = MeetingContextPreset::Interview;
    settings.preferences.select_meeting_preset(preset).unwrap();
    writer.save(&settings).unwrap();
    let restored = store.read_existing().unwrap();
    assert_eq!(restored, settings);
    assert_eq!(restored.preferences.selected_meeting_preset(), Some(preset));
    assert_eq!(
        restored
            .preferences
            .selected_profile()
            .unwrap()
            .custom_instructions,
        "Fixture instructions for Interview"
    );

    assert_eq!(
        settings.preferences.save_meeting_preset(
            preset,
            "x".repeat(MeetingContextPreset::MAX_INSTRUCTIONS_BYTES + 1),
        ),
        Err(PreferencesError::ProfileTooLarge)
    );
    assert_eq!(settings, restored);
    let bytes = fs::read(store.file_path()).unwrap();
    let document: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(document["schemaVersion"], DESKTOP_SETTINGS_SCHEMA_VERSION);
}

#[test]
fn meeting_preset_keeps_multiline_instructions_within_the_profile_context_share() {
    let mut preferences = AppPreferences::default();
    let preset = MeetingContextPreset::LanguageLearning;
    let instructions = format!("{}Последнее правило.", "Уточни смысл.\n".repeat(51));
    preferences
        .save_meeting_preset(preset, instructions.clone())
        .unwrap();
    let profile = preferences.meeting_preset(preset);
    let selected = profile.selected_context("What did they say?", 2_000);
    assert_eq!(
        selected.text,
        format!("User custom instructions:\n{instructions}")
    );
    assert_eq!(selected.omitted_paragraph_count, 0);
}

#[test]
fn desktop_local_speech_defaults_to_parakeet_and_saves_an_exact_whisper_id() {
    let temp = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(temp.path());
    let mut writer = store.open_writer().unwrap();
    writer.save(&DesktopSettings::default()).unwrap();
    let original: Value = serde_json::from_slice(&fs::read(store.file_path()).unwrap()).unwrap();
    assert!(original.get("localSpeech").is_none());
    let mut settings = store.read_existing().unwrap();
    assert_eq!(settings.local_speech, DesktopLocalSpeechModel::Parakeet);

    settings.preferences.audio.speech_language = "ru".into();
    settings.local_speech = DesktopLocalSpeechModel::Whisper {
        model_id: "whisper-base-q5_1".into(),
    };
    writer.save(&settings).unwrap();
    let bytes = fs::read(store.file_path()).unwrap();
    let document: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        document["localSpeech"],
        json!({"kind": "whisper", "modelId": "whisper-base-q5_1"})
    );
    assert_eq!(store.read_existing().unwrap(), settings);

    settings.local_speech = DesktopLocalSpeechModel::Whisper {
        model_id: "whisper-../base.en".into(),
    };
    assert!(matches!(
        writer.save(&settings),
        Err(PreferencesError::InvalidConfiguration)
    ));
    assert_eq!(fs::read(store.file_path()).unwrap(), bytes);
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
fn cloud_speech_route_persists_metadata_independently_of_answer_billing() {
    let temp = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(temp.path());
    let mut writer = store.open_writer().unwrap();
    let mut settings = store.read_existing().unwrap();
    assert!(settings.cloud_speech.is_none());
    let speech = CloudSpeechSettings::new(
        CloudSpeechProvider::Deepgram,
        CloudSpeechRegion::EuropeanUnion,
        "nova-3".into(),
    );
    settings.cloud_speech = Some(speech.clone());
    settings.api_answer = Some(ApiAnswerSettings::new(
        ApiAnswerProvider::Anthropic,
        "exact-model".into(),
    ));
    writer.save(&settings).unwrap();
    assert_eq!(store.read_existing().unwrap(), settings);
    let mut value: Value = serde_json::from_slice(&fs::read(store.file_path()).unwrap()).unwrap();
    assert_eq!(
        value["cloudSpeech"],
        json!({
            "provider": "deepgram",
            "region": "europeanUnion",
            "credentialId": speech.credential_id,
            "model": "nova-3",
        })
    );
    settings.cloud_speech.as_mut().unwrap().provider = CloudSpeechProvider::OpenAiRealtime;
    assert!(matches!(
        writer.save(&settings),
        Err(PreferencesError::InvalidConfiguration)
    ));
    value["cloudSpeech"]["apiKey"] = json!("inline-fixture-key");
    fs::write(store.file_path(), serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(matches!(
        store.read_existing(),
        Err(PreferencesError::CorruptConfiguration)
    ));
}

#[test]
fn desktop_v1_uses_its_own_path_and_preserves_old_settings() {
    let temp = TempDir::new().unwrap();
    let freely = temp.path().join("Freely");
    let legacy = temp.path().join("MeetingCopilot");
    let desktop = freely.join("Desktop");
    fs::create_dir_all(&legacy).unwrap();
    fs::create_dir_all(&freely).unwrap();
    let old_settings = [
        freely.join("preferences.json"),
        legacy.join("preferences.json"),
    ];
    for path in &old_settings {
        fs::write(path, b"existing settings").unwrap();
    }
    assert!(DesktopSettingsStore::default_directory()
        .unwrap()
        .ends_with(Path::new("Freely").join("Desktop")));

    let store = DesktopSettingsStore::new(&desktop);
    assert_eq!(store.file_path(), desktop.join("settings.json"));
    let mut settings = store.read_existing().unwrap();
    assert!(!desktop.exists());
    assert!(!settings.preferences.onboarding_completed);
    assert!(!settings.preferences.ai.automatic_answers);
    assert!(!settings.preferences.grok_build_connected);
    assert_eq!(
        settings.preferences.audio.system_scope,
        SystemAudioScope::Application
    );

    settings.interface_language = InterfaceLanguage::Russian;
    settings.preferences.audio.speech_language = "en-US".to_owned();
    settings.preferences.ai.answer_language = "Serbian".to_owned();
    let mut writer = store.open_writer().unwrap();
    writer.save(&settings).unwrap();

    let bytes = fs::read(store.file_path()).unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(json["format"], DESKTOP_SETTINGS_FORMAT);
    assert_eq!(json["schemaVersion"], DESKTOP_SETTINGS_SCHEMA_VERSION);
    assert_eq!(json["interfaceLanguage"], "ru");
    assert_eq!(json["preferences"]["audio"]["speechLanguage"], "en-US");
    assert_eq!(json["preferences"]["ai"]["answerLanguage"], "Serbian");
    assert!(json["preferences"].get("schemaVersion").is_none());
    assert_eq!(store.read_existing().unwrap(), settings);

    writer.clear_configuration().unwrap();
    writer.clear_configuration().unwrap();
    assert_eq!(store.read_existing().unwrap(), DesktopSettings::default());
    for path in &old_settings {
        assert_eq!(fs::read(path).unwrap(), b"existing settings");
    }
}

#[test]
fn one_writer_owns_recovery_and_readers_see_the_last_commit() {
    let temp = TempDir::new().unwrap();
    let directory = temp.path();
    let primary = DesktopSettingsStore::new(directory);
    let reader = DesktopSettingsStore::new(directory);
    let staged = directory.join(".settings.json.tmp");

    let mut settings = DesktopSettings::default();
    settings.preferences.audio.speech_language = "ru".to_owned();
    let mut writer = primary.open_writer().unwrap();
    writer.save(&settings).unwrap();
    assert!(matches!(
        reader.open_writer(),
        Err(PreferencesError::SettingsInUse)
    ));
    assert_eq!(reader.read_existing().unwrap(), settings);
    drop(writer);

    let committed = fs::read(primary.file_path()).unwrap();
    fs::write(&staged, br#"{"format":"freely-desktop""#).unwrap();
    assert_eq!(reader.read_existing().unwrap(), settings);
    let mut writer = reader.open_writer().unwrap();
    assert!(!staged.exists());
    assert_eq!(fs::read(primary.file_path()).unwrap(), committed);

    settings.interface_language = InterfaceLanguage::Russian;
    writer.save(&settings).unwrap();
    assert_eq!(primary.read_existing().unwrap(), settings);
    assert!(!staged.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(primary.file_path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[test]
fn incompatible_or_corrupt_documents_require_an_explicit_reset() {
    let temp = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(temp.path());
    let mut legacy_json = serde_json::to_value(AppPreferences::default()).unwrap();
    legacy_json["schemaVersion"] = json!(1);
    let future = json!({"format": DESKTOP_SETTINGS_FORMAT, "schemaVersion": 2});
    let mut unexpected = serde_json::to_value(DesktopSettings::default()).unwrap();
    unexpected["unknown"] = json!("unknown setting");
    let mut writer = store.open_writer().unwrap();

    for (bytes, expected) in [
        (
            serde_json::to_vec(&legacy_json).unwrap(),
            PreferencesError::CorruptConfiguration,
        ),
        (
            serde_json::to_vec(&future).unwrap(),
            PreferencesError::UnsupportedVersion(2),
        ),
        (
            serde_json::to_vec(&unexpected).unwrap(),
            PreferencesError::CorruptConfiguration,
        ),
        (b"{partial".to_vec(), PreferencesError::CorruptConfiguration),
    ] {
        fs::write(store.file_path(), &bytes).unwrap();
        assert_eq!(store.read_existing(), Err(expected.clone()));
        assert_eq!(writer.save(&DesktopSettings::default()), Err(expected));
        assert_eq!(fs::read(store.file_path()).unwrap(), bytes);
    }

    writer.clear_configuration().unwrap();
    writer.save(&DesktopSettings::default()).unwrap();
    assert_eq!(store.read_existing().unwrap(), DesktopSettings::default());
}

#[test]
fn unreadable_settings_are_preserved_on_save_and_clear() {
    let temp = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(temp.path());
    fs::create_dir(store.file_path()).unwrap();
    let contents = store.file_path().join("user-data");
    fs::write(&contents, b"keep this").unwrap();
    let mut writer = store.open_writer().unwrap();
    assert_eq!(
        store.read_existing(),
        Err(PreferencesError::StorageUnavailable)
    );
    assert_eq!(
        writer.save(&DesktopSettings::default()),
        Err(PreferencesError::StorageUnavailable)
    );
    assert_eq!(
        writer.clear_configuration(),
        Err(PreferencesError::StorageUnavailable)
    );
    assert_eq!(fs::read(contents).unwrap(), b"keep this");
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

const PLAN_SUBJECT: &str = "Account:Tenant/Mixed-Case";
const PLAN_SLUG: &str = "Plan:Publisher/Cafe\u{301}:V1";

fn pending_chatgpt(issued_client_id: &str) -> ChatGptPendingRegistration {
    ChatGptPendingRegistration {
        account_id: Uuid::new_v4(),
        issued_client_id: issued_client_id.into(),
    }
}

fn registered_chatgpt(
    metadata: &mut ChatGptPlanMetadata,
    client: &str,
    subject: &str,
) -> ChatGptAccountRegistration {
    let pending = pending_chatgpt(client);
    metadata.set_pending_registration(pending.clone()).unwrap();
    metadata
        .finish_pending_registration(&pending, subject.to_owned())
        .unwrap()
}

fn selected_plan(account_id: Uuid) -> ChatGptPlanAnswerSettings {
    ChatGptPlanAnswerSettings {
        account_id,
        model_slug: PLAN_SLUG.into(),
    }
}

#[test]
fn chatgpt_pending_registration_is_durable_before_an_answer_can_be_selected() {
    let temp = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(temp.path());
    let mut writer = store.open_writer().unwrap();
    let mut settings = DesktopSettings::default();
    writer.save(&settings).unwrap();
    let old_v1: Value = serde_json::from_slice(&fs::read(store.file_path()).unwrap()).unwrap();
    assert_eq!(old_v1["schemaVersion"], DESKTOP_SETTINGS_SCHEMA_VERSION);
    assert!(old_v1.get("chatgpt").is_none());
    assert!(old_v1.get("chatgptAnswer").is_none());

    let host_id = Uuid::new_v4();
    let pending = pending_chatgpt("oaiapp_Fixture.V1");
    let mut metadata = ChatGptPlanMetadata::new(host_id).unwrap();
    metadata.set_pending_registration(pending.clone()).unwrap();
    settings.chatgpt = Some(metadata);
    writer.save(&settings).unwrap();
    let pending_json: Value =
        serde_json::from_slice(&fs::read(store.file_path()).unwrap()).unwrap();
    assert_eq!(
        pending_json["chatgpt"],
        json!({
            "hostId": host_id,
            "pendingRegistration": {
                "accountId": pending.account_id,
                "issuedClientId": "oaiapp_Fixture.V1",
            },
        }),
    );
    assert!(pending_json.get("chatgptAnswer").is_none());
    let mut reopened = store.read_existing().unwrap();
    let saved = reopened.chatgpt.as_ref().unwrap();
    assert_eq!(saved.host_id(), host_id);
    assert_eq!(saved.pending_registration(), Some(&pending));
    assert!(saved.accounts().is_empty());
    assert!(saved.account(pending.account_id).is_none());
    assert_eq!(
        reopened.select_chatgpt_answer(Some(selected_plan(pending.account_id))),
        Err(PreferencesError::InvalidConfiguration)
    );
    assert!(reopened.chatgpt_answer.is_none());

    let account = reopened
        .chatgpt
        .as_mut()
        .unwrap()
        .finish_pending_registration(&pending, PLAN_SUBJECT.into())
        .unwrap();
    assert_eq!(account.account_id, pending.account_id);
    assert_eq!(account.issued_client_id, pending.issued_client_id);
    assert_eq!(account.subject, PLAN_SUBJECT);
    reopened
        .select_chatgpt_answer(Some(selected_plan(account.account_id)))
        .unwrap();
    writer.save(&reopened).unwrap();
    let saved = store.read_existing().unwrap();
    assert_eq!(saved, reopened);
    let document: Value = serde_json::from_slice(&fs::read(store.file_path()).unwrap()).unwrap();
    assert_eq!(document["schemaVersion"], DESKTOP_SETTINGS_SCHEMA_VERSION);
    assert_eq!(document["chatgpt"]["hostId"], json!(host_id));
    assert!(document["chatgpt"].get("pendingRegistration").is_none());
    assert_eq!(
        document["chatgpt"]["accounts"][0],
        json!({
            "accountId": account.account_id,
            "issuedClientId": "oaiapp_Fixture.V1",
            "subject": PLAN_SUBJECT,
        }),
    );
    assert_eq!(
        document["chatgptAnswer"],
        json!({"accountId": account.account_id, "modelSlug": PLAN_SLUG}),
    );
    assert_eq!(
        saved.chatgpt_answer.unwrap().model_slug.as_bytes(),
        PLAN_SLUG.as_bytes()
    );
    assert!(saved.chatgpt.unwrap().pending_registration().is_none());
}

#[test]
fn chatgpt_stale_operations_cannot_rewrite_or_remove_the_pending_registration() {
    let mut metadata = ChatGptPlanMetadata::new(Uuid::new_v4()).unwrap();
    let first = pending_chatgpt("oaiapp_earlier");
    let current = pending_chatgpt("oaiapp_current");
    metadata.set_pending_registration(first.clone()).unwrap();
    metadata.cancel_pending_registration(&first).unwrap();
    metadata.set_pending_registration(current.clone()).unwrap();

    assert_eq!(
        metadata.set_pending_registration(first.clone()),
        Err(PreferencesError::InvalidConfiguration)
    );
    assert!(matches!(
        metadata.finish_pending_registration(&first, PLAN_SUBJECT.into()),
        Err(PreferencesError::InvalidConfiguration)
    ));
    let wrong_issued_client = ChatGptPendingRegistration {
        account_id: current.account_id,
        issued_client_id: first.issued_client_id.clone(),
    };
    assert_eq!(
        metadata.cancel_pending_registration(&wrong_issued_client),
        Err(PreferencesError::InvalidConfiguration)
    );
    assert_eq!(metadata.pending_registration(), Some(&current));
    assert!(metadata.accounts().is_empty());
    metadata.cancel_pending_registration(&current).unwrap();
    assert!(metadata.pending_registration().is_none());
}

#[test]
fn chatgpt_keeps_distinct_issued_clients_for_one_verified_subject() {
    let temp = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(temp.path());
    let mut writer = store.open_writer().unwrap();
    let mut metadata = ChatGptPlanMetadata::new(Uuid::new_v4()).unwrap();
    let first = registered_chatgpt(&mut metadata, "oaiapp_Case-A", PLAN_SUBJECT);
    let second = registered_chatgpt(&mut metadata, "oaiapp_Case-B", PLAN_SUBJECT);
    assert_ne!(first.account_id, second.account_id);
    let mut settings = DesktopSettings::default();
    settings.chatgpt = Some(metadata);
    settings
        .select_chatgpt_answer(Some(selected_plan(second.account_id)))
        .unwrap();
    writer.save(&settings).unwrap();

    let saved = store.read_existing().unwrap();
    let metadata = saved.chatgpt.unwrap();
    assert_eq!(metadata.accounts().len(), 2);
    assert_eq!(metadata.account(first.account_id), Some(&first));
    assert_eq!(metadata.account(second.account_id), Some(&second));
    assert_eq!(saved.chatgpt_answer.unwrap().account_id, second.account_id);
}

#[test]
fn chatgpt_selection_requires_explicit_switch_away_from_other_answer_routes() {
    let temp = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(temp.path());
    let mut writer = store.open_writer().unwrap();
    let mut metadata = ChatGptPlanMetadata::new(Uuid::new_v4()).unwrap();
    let account = registered_chatgpt(&mut metadata, "oaiapp_fixture", PLAN_SUBJECT);
    let plan = selected_plan(account.account_id);
    let api = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "gpt-fixture".into());
    let local = LocalAnswerSettings {
        profile: LocalAnswerProfile::Ollama,
        endpoint: "http://127.0.0.1:11434".into(),
        model: "local-fixture".into(),
    };

    for (local, api) in [(Some(local), None), (None, Some(api))] {
        let mut settings = DesktopSettings::default();
        settings.chatgpt = Some(metadata.clone());
        settings.local_answer = local.clone();
        settings.api_answer = api.clone();
        settings.select_chatgpt_answer(None).unwrap();
        assert_eq!(
            settings.select_chatgpt_answer(Some(selected_plan(Uuid::new_v4()))),
            Err(PreferencesError::InvalidConfiguration),
        );
        assert!(settings.chatgpt_answer.is_none());
        assert_eq!(settings.local_answer, local);
        assert_eq!(settings.api_answer, api);

        writer.save(&settings).unwrap();
        let before = fs::read(store.file_path()).unwrap();
        settings.chatgpt_answer = Some(plan.clone());
        assert_eq!(
            writer.save(&settings),
            Err(PreferencesError::InvalidConfiguration)
        );
        assert_eq!(fs::read(store.file_path()).unwrap(), before);

        settings.select_chatgpt_answer(Some(plan.clone())).unwrap();
        assert!(settings.local_answer.is_none());
        assert!(settings.api_answer.is_none());
        writer.save(&settings).unwrap();
        assert_eq!(
            store.read_existing().unwrap().chatgpt_answer,
            Some(plan.clone())
        );
    }
}

#[test]
fn desktop_store_rejects_invalid_plan_records_and_unknown_secret_fields() {
    let temp = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(temp.path());
    let mut writer = store.open_writer().unwrap();
    let mut metadata = ChatGptPlanMetadata::new(Uuid::new_v4()).unwrap();
    let account = registered_chatgpt(&mut metadata, "oaiapp_fixture", PLAN_SUBJECT);
    let pending = pending_chatgpt("oaiapp_pending");
    metadata.set_pending_registration(pending.clone()).unwrap();
    let mut settings = DesktopSettings::default();
    settings.chatgpt = Some(metadata);
    settings
        .select_chatgpt_answer(Some(selected_plan(account.account_id)))
        .unwrap();
    writer.save(&settings).unwrap();
    let valid: Value = serde_json::from_slice(&fs::read(store.file_path()).unwrap()).unwrap();

    for (pointer, key) in [
        ("/chatgpt", "password"),
        ("/chatgpt/pendingRegistration", "nonce"),
        ("/chatgpt/accounts/0", "accessToken"),
        ("/chatgptAnswer", "refreshToken"),
    ] {
        let mut document = valid.clone();
        document.pointer_mut(pointer).unwrap()[key] = json!("synthetic-inline-secret");
        let bytes = serde_json::to_vec(&document).unwrap();
        fs::write(store.file_path(), &bytes).unwrap();
        assert_eq!(
            store.read_existing(),
            Err(PreferencesError::CorruptConfiguration)
        );
        assert_eq!(
            writer.save(&settings),
            Err(PreferencesError::CorruptConfiguration)
        );
        assert_eq!(fs::read(store.file_path()).unwrap(), bytes);
    }

    for (pointer, value) in [
        ("/chatgpt/hostId", json!(Uuid::nil())),
        ("/chatgptAnswer/accountId", json!(pending.account_id)),
        ("/chatgptAnswer/modelSlug", json!("plan\nmodel")),
        ("/chatgpt/accounts/0/issuedClientId", json!("")),
        (
            "/chatgpt/pendingRegistration/accountId",
            json!(account.account_id),
        ),
        (
            "/chatgpt/pendingRegistration/issuedClientId",
            json!(account.issued_client_id),
        ),
        (
            "/chatgpt/accounts",
            json!([
                valid["chatgpt"]["accounts"][0].clone(),
                valid["chatgpt"]["accounts"][0].clone()
            ]),
        ),
    ] {
        let mut document = valid.clone();
        *document.pointer_mut(pointer).unwrap() = value;
        fs::write(store.file_path(), serde_json::to_vec(&document).unwrap()).unwrap();
        assert_eq!(
            store.read_existing(),
            Err(PreferencesError::InvalidConfiguration),
            "{pointer}",
        );
    }
}
