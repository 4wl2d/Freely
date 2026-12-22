use freely_storage::{
    ApiAnswerProvider, ApiAnswerSettings, AppPreferences, CloudSpeechProvider, CloudSpeechRegion,
    CloudSpeechSettings, DesktopLocalSpeechModel, DesktopSettings, DesktopSettingsStore,
    MeetingContextPreset, PreferencesError, UserProfile, DEFAULT_TEXT_SIZE_PERCENT,
    DESKTOP_SETTINGS_SCHEMA_VERSION,
};
use serde_json::{json, Value};
use std::fs;
use tempfile::TempDir;

#[test]
fn new_and_upgraded_panels_share_the_default_without_rewriting_existing_choices() {
    let mut settings = DesktopSettings::default();
    assert_eq!(settings.preferences.overlay.opacity, 0.76);
    for (saved, displayed) in [(0.94, 0.76), (0.85, 0.85), (1., 1.), (0.42, 0.42)] {
        settings.preferences.overlay.opacity = saved;
        assert_eq!(settings.panel_opacity(), displayed);
        assert_eq!(settings.preferences.overlay.opacity, saved);
    }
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
