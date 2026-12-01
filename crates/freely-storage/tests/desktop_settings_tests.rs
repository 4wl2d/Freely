use freely_storage::{
    ApiAnswerProvider, ApiAnswerSettings, AppPreferences, CloudSpeechProvider, CloudSpeechRegion,
    CloudSpeechSettings, DesktopSettings, DesktopSettingsStore, InterfaceLanguage,
    LocalAnswerProfile, LocalAnswerSettings, PreferencesError, SystemAudioScope,
    DESKTOP_SETTINGS_FORMAT, DESKTOP_SETTINGS_SCHEMA_VERSION,
};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use tempfile::TempDir;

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
