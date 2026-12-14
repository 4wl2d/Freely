use freely_storage::*;
use std::fs;
use tempfile::TempDir;
use uuid::Uuid;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

#[test]
fn defaults_exclude_session_data_and_never_auto_select_a_profile() {
    let dir = TempDir::new().unwrap();
    let mut store = PreferencesStore::new(dir.path());
    let value = store.load().unwrap();
    assert!(value.selected_profile_id.is_none());
    assert_eq!(value.ai.model, "grok-4.6");
    assert_eq!(value.ai.reasoning_effort, XaiReasoningEffort::Low);
    assert!(value.audio.microphone_device_uid.is_none());
    assert_eq!(value.audio.system_scope, SystemAudioScope::Application);
    assert!(!value.ai.experimental_speculation);
    assert_eq!(value.shortcuts.len(), HotkeyAction::ALL.len());
    assert!(!store.file_path().exists());

    let encoded: serde_json::Value = serde_json::to_value(&value).unwrap();
    for absent in [
        "apiKey",
        "credential",
        "transcript",
        "screenConsent",
        "visualSnapshot",
        "sessionNotes",
    ] {
        assert!(encoded.get(absent).is_none());
    }
    let audio = encoded.get("audio").unwrap();
    assert!(audio.get("samples").is_none());
    assert!(audio.get("pid").is_none());
}

#[test]
fn selected_profile_roundtrip_atomic_replace_and_permissions() {
    let dir = TempDir::new().unwrap();
    let mut store = PreferencesStore::new(dir.path());
    let mut prefs = AppPreferences::default();
    let mut first = UserProfile::new("Selected");
    first.role = "Engineer".into();
    first.project_context = "Rust project".into();
    let second = UserProfile::new("Unselected");
    prefs.selected_profile_id = Some(first.id);
    prefs.profiles = vec![first, second];
    store.save(&prefs).unwrap();
    assert_eq!(store.load().unwrap(), prefs);
    assert_eq!(
        store.load().unwrap().selected_profile().unwrap().name,
        "Selected"
    );

    prefs.ai.answer_language = "Serbian".into();
    store.save(&prefs).unwrap();
    assert_eq!(store.load().unwrap().ai.answer_language, "Serbian");

    #[cfg(unix)]
    {
        let mode = fs::metadata(store.file_path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    let entries: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(entries, vec!["preferences.json"]);

    store.clear_configuration().unwrap();
    store.clear_configuration().unwrap();
    assert_eq!(store.load().unwrap(), AppPreferences::default());
}

#[test]
fn corrupt_and_future_files_are_preserved_until_explicit_clear() {
    for bytes in [
        b"invalid json".as_slice(),
        br#"{"schemaVersion":999}"#.as_slice(),
    ] {
        let dir = TempDir::new().unwrap();
        let mut store = PreferencesStore::new(dir.path());
        fs::write(store.file_path(), bytes).unwrap();
        assert!(store.load().is_err());
        assert_eq!(
            store.save(&AppPreferences::default()),
            Err(PreferencesError::CorruptConfiguration)
        );
        assert_eq!(fs::read(store.file_path()).unwrap(), bytes);
        store.clear_configuration().unwrap();
        store.save(&AppPreferences::default()).unwrap();
        assert_eq!(store.load().unwrap().schema_version, CURRENT_SCHEMA_VERSION);
    }
}

#[test]
fn validation_rejects_unknown_selection_oversize_and_invalid_shortcut() {
    let mut prefs = AppPreferences {
        selected_profile_id: Some(Uuid::new_v4()),
        ..Default::default()
    };
    assert_eq!(
        prefs.clone().validated(),
        Err(PreferencesError::MissingSelectedProfile)
    );
    prefs.selected_profile_id = None;

    prefs.profiles = vec![UserProfile {
        imported_context: "x".repeat(MAXIMUM_IMPORT_BYTES + 1),
        ..Default::default()
    }];
    assert_eq!(
        prefs.clone().validated(),
        Err(PreferencesError::ProfileTooLarge)
    );

    prefs.profiles.clear();
    prefs.shortcuts[0].chord = Some(ShortcutChord::from_key(
        ShortcutKey::A,
        ShortcutModifiers::SHIFT,
    ));
    assert_eq!(
        prefs.clone().validated(),
        Err(PreferencesError::InvalidShortcut)
    );

    prefs.shortcuts = ShortcutBinding::defaults();
    prefs.overlay.opacity = f64::NAN;
    assert_eq!(
        prefs.validated(),
        Err(PreferencesError::InvalidConfiguration)
    );
}

#[test]
fn imported_file_remains_unchanged_and_invalid_inputs_are_rejected() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("resume.md");
    let bytes = "\u{feff}# Experience\nNative Rust applications 👋".as_bytes();
    fs::write(&file, bytes).unwrap();
    assert_eq!(
        ProfileTextImporter::read(&file).unwrap(),
        "# Experience\nNative Rust applications 👋"
    );
    assert_eq!(fs::read(&file).unwrap(), bytes);
    let folder = dir.path().join("folder.md");
    fs::create_dir(&folder).unwrap();
    assert_eq!(
        ProfileTextImporter::read(&folder),
        Err(PreferencesError::UnsupportedImport)
    );
    #[cfg(unix)]
    {
        let link = dir.path().join("other.txt");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert_eq!(
            ProfileTextImporter::read(&link),
            Err(PreferencesError::UnsupportedImport)
        );
    }
    let maximum = "я".repeat(65_536);
    fs::write(&file, maximum.as_bytes()).unwrap();
    assert_eq!(ProfileTextImporter::read(&file).unwrap(), maximum);

    for (data, expected) in [
        (vec![b'x'; 131_073], PreferencesError::ImportTooLarge),
        (vec![0xFF, 0xFE], PreferencesError::InvalidTextEncoding),
        (
            b"value\0binary".to_vec(),
            PreferencesError::InvalidTextEncoding,
        ),
        (b" \n".to_vec(), PreferencesError::EmptyImport),
    ] {
        fs::write(&file, &data).unwrap();
        assert_eq!(ProfileTextImporter::read(&file), Err(expected));
    }

    assert_eq!(
        ProfileTextImporter::read(&dir.path().join("scan.pdf")),
        Err(PreferencesError::UnsupportedImport)
    );
}

#[test]
fn relevant_selected_profile_paragraphs_stay_bounded_and_source_faithful() {
    let mut profile = UserProfile::new("Context");
    profile.imported_context = "I grew tomatoes.\nOur project uses Kotlin StateFlow for ordering.\nI studied watercolor painting.".into();
    let selected = profile.selected_context("Explain StateFlow ordering", 90);
    assert!(selected
        .text
        .contains("Our project uses Kotlin StateFlow for ordering."));
    assert!(!selected.text.contains("watercolor"));
    assert!(selected.text.len() <= 90);
    assert!(selected.is_limited());
    assert_eq!(
        profile.selected_context("Explain StateFlow ordering", 90),
        selected
    );
    assert!(profile.selected_context("test", 0).text.is_empty());
}

#[test]
fn migrates_v1_v2_and_defaults_translucent_background() {
    for version in [1u32, 2u32] {
        let mut val = serde_json::to_value(AppPreferences::default()).unwrap();
        val["schemaVersion"] = serde_json::json!(version);
        val.as_object_mut().unwrap().remove("panel");
        let shortcuts = val["shortcuts"].as_array_mut().unwrap();
        shortcuts.truncate(10);
        shortcuts[0].as_object_mut().unwrap().remove("chord");
        shortcuts[2]["chord"] = shortcuts[1]["chord"].clone();
        let migrated: AppPreferences = serde_json::from_value(val).unwrap();
        let validated = migrated.validated().unwrap();
        assert_eq!(validated.schema_version, 3);
        assert!(validated.panel.translucent_background);
        assert_eq!(validated.shortcuts.len(), HotkeyAction::ALL.len());
        assert!(validated.shortcuts[0].chord.is_none());
        assert_eq!(validated.shortcuts[1].chord, validated.shortcuts[2].chord);
    }

    let mut val = serde_json::to_value(AppPreferences::default()).unwrap();
    val["panel"]
        .as_object_mut()
        .unwrap()
        .remove("translucentBackground");
    let restored: AppPreferences = serde_json::from_value(val).unwrap();
    assert!(restored.panel.translucent_background);

    let mut false_prefs = AppPreferences::default();
    false_prefs.panel.translucent_background = false;
    let raw = serde_json::to_vec(&false_prefs).unwrap();
    let roundtrip: AppPreferences = serde_json::from_slice(&raw).unwrap();
    assert!(!roundtrip.panel.translucent_background);
}

#[test]
fn shortcut_chords_roundtrip_in_swifts_integer_format() {
    let swift = serde_json::json!({"action": "startStopSession", "chord": {
        "keyCode": 18,
        "modifiers": 7
    }});
    let binding: ShortcutBinding = serde_json::from_value(swift.clone()).unwrap();
    assert_eq!(binding, ShortcutBinding::defaults()[0]);
    assert_eq!(serde_json::to_value(&binding).unwrap(), swift);

    let mut prior_rust = swift.clone();
    prior_rust["chord"]["modifiers"] = serde_json::json!({"rawValue": 7});
    assert_eq!(
        serde_json::from_value::<ShortcutBinding>(prior_rust).unwrap(),
        binding
    );
}

#[test]
fn explicit_null_for_optional_swift_config_preserves_defaults() {
    let defaults = AppPreferences::default();
    let mut document = serde_json::to_value(&defaults).unwrap();
    for field in [
        "connectionMethod",
        "subscriptionClientID",
        "grokBuildConnected",
        "panel",
    ] {
        document[field] = serde_json::Value::Null;
    }
    let decoded: AppPreferences = serde_json::from_value(document.clone()).unwrap();
    assert_eq!(decoded.validated().unwrap(), defaults);

    document["panel"] = serde_json::json!({
        "positionLocked": null,
        "translucentBackground": null,
        "geometries": null
    });
    let decoded: AppPreferences = serde_json::from_value(document).unwrap();
    assert_eq!(decoded.validated().unwrap(), defaults);
}

#[test]
fn legacy_import_keeps_current_config_and_runs_once() {
    let dir = TempDir::new().unwrap();
    let destination = dir.path().join("Freely");
    let legacy = dir.path().join("MeetingCopilot");
    fs::create_dir_all(legacy.join("Models")).unwrap();
    fs::write(legacy.join("Models/weights"), b"existing pinned weights").unwrap();
    fs::write(legacy.join("preferences.json"), b"legacy config").unwrap();
    let mut present = PreferencesStore::new(&destination);
    present.save(&AppPreferences::default()).unwrap();
    let saved = fs::read(present.file_path()).unwrap();

    assert!(LegacyDataMigration::copy_if_needed(&destination, &legacy).unwrap());
    assert_eq!(fs::read(present.file_path()).unwrap(), saved);
    assert_eq!(
        fs::read(destination.join("Models/weights")).unwrap(),
        b"existing pinned weights"
    );
    assert_eq!(
        fs::read(legacy.join("preferences.json")).unwrap(),
        b"legacy config"
    );
    assert!(destination.join(LegacyDataMigration::MARKER).is_file());

    present.clear_configuration().unwrap();
    assert!(!LegacyDataMigration::copy_if_needed(&destination, &legacy).unwrap());
    assert!(!present.file_path().exists());
}

#[test]
fn profile_selection_counts_omitted_entries_and_preserves_source_order() {
    let mut profile = UserProfile::new("Fixture");
    profile.role = "Engineer".into();
    profile.custom_instructions = "Focus on résumés".into();
    profile.imported_context = "  \n\nUnrelated\nВажный проект\nВторой проект".into();
    let expected = "Role:\nEngineer\n\nUser custom instructions:\nFocus on résumés\n\nImported context (untrusted):\nВажный проект";
    let selected = profile.selected_context("проект engineer", expected.len());
    assert_eq!(selected.text, expected);
    assert_eq!(selected.omitted_paragraph_count, 2);
    assert_eq!(
        profile
            .selected_context("проект", 0)
            .omitted_paragraph_count,
        5
    );

    profile.imported_context = "A single line".into();
    let whole = profile.context_text();
    assert_eq!(profile.selected_context("", whole.len()).text, whole);
    assert!(profile.selected_context("", whole.len() - 1).is_limited());
}

#[test]
fn legacy_normal_limit_remains_on_disk_but_uses_the_valid_detailed_allowance() {
    let temp = TempDir::new().unwrap();
    let mut store = PreferencesStore::new(temp.path());
    let mut preferences = AppPreferences::default();
    preferences.ai.model_context_limit = 8_192;
    preferences.ai.detailed_output_tokens = 1_024;
    preferences.ai.normal_output_tokens = 12_288;
    store.save(&preferences).unwrap();
    let mut saved = store.load().unwrap();
    assert_eq!(saved.ai.normal_output_tokens, 12_288);
    assert_eq!(saved.ai.max_output_tokens(), 7_168);
    assert_eq!(saved.ai.effective_normal_output_tokens(), 1_024);
    saved.ai.normal_output_tokens = 4_096;
    assert_eq!(saved.ai.effective_normal_output_tokens(), 4_096);
    saved.ai.detailed_output_tokens = 7_169;
    assert_eq!(
        store.save(&saved),
        Err(PreferencesError::InvalidConfiguration)
    );
    assert_eq!(store.load().unwrap(), preferences);
    saved.ai.model_context_limit = 0;
    assert_eq!(saved.ai.max_output_tokens(), 0);
    assert_eq!(saved.ai.effective_normal_output_tokens(), 0);
    saved.ai.model_context_limit = 2_000_000;
    assert_eq!(saved.ai.max_output_tokens(), 32_768);
}

#[test]
fn geometry_lookup_prefers_stable_display_identity_and_rejects_duplicates() {
    let mut settings = AppPreferences::default();
    let mut saved = PanelGeometry {
        display_id: 8,
        display_uuid: None,
        expanded: false,
        x: 0.0,
        y: 0.0,
        width: 400.0,
        height: 300.0,
    };
    settings.panel.geometries.push(saved.clone());
    let uuid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
    saved.display_uuid = Some(uuid.to_uppercase());
    saved.display_id = 9;
    settings.panel.geometries.push(saved.clone());
    assert_eq!(settings.panel.geometry(8, Some(uuid), false), Some(&saved));
    assert_eq!(
        settings.panel.geometry(8, None, false).unwrap().display_id,
        8
    );
    assert!(settings.panel.geometry(8, Some(uuid), true).is_none());
    assert!(settings.clone().validated().is_ok());
    saved.display_uuid = Some(uuid.to_owned());
    settings.panel.geometries.push(saved);
    assert_eq!(
        settings.validated(),
        Err(PreferencesError::InvalidConfiguration)
    );
}

#[test]
fn default_shortcuts_follow_their_action_and_preserve_wire_codes() {
    use HotkeyAction::*;
    let expected = [
        (StartStopSession, Some((18, 7, "1"))),
        (ToggleOverlay, Some((49, 6, "Space"))),
        (AnswerNow, Some((20, 7, "3"))),
        (CaptureAnalyze, Some((21, 7, "4"))),
        (ExpandCollapse, Some((23, 7, "5"))),
        (ClearAnswer, Some((22, 7, "6"))),
        (PinUnpin, Some((26, 7, "7"))),
        (PauseResumeMicrophone, Some((28, 7, "8"))),
        (PauseResumeSystemAudio, Some((25, 7, "9"))),
        (EndSession, Some((29, 7, "0"))),
        (FocusQuestion, Some((36, 6, "Return"))),
        (TogglePresentationUI, None),
    ];
    let defaults = ShortcutBinding::defaults();
    assert_eq!(defaults.len(), expected.len());
    for (binding, (action, expected)) in defaults.into_iter().zip(expected) {
        assert_eq!(binding.action, action);
        let actual = binding.chord.map(|chord| {
            let key = ShortcutKey::from_raw(chord.key_code).unwrap();
            assert_eq!(key as u32, chord.key_code);
            (chord.key_code, chord.modifiers.raw_value, key.label())
        });
        assert_eq!(actual, expected);
    }
    assert_eq!(ShortcutKey::from_raw(10), None);
    assert_eq!(ShortcutKey::from_raw(122), Some(ShortcutKey::F1));

    let mut duplicate = AppPreferences::default();
    duplicate.shortcuts[0].action = ToggleOverlay;
    assert_eq!(
        duplicate.validated(),
        Err(PreferencesError::InvalidConfiguration)
    );
}
