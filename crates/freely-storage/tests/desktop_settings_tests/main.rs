//! Desktop v1 persistence, upgrade and concurrent writer contracts.

mod answers;
mod chatgpt;
mod preferences;

use freely_storage::{
    AppPreferences, DesktopSettings, DesktopSettingsStore, InterfaceLanguage, PreferencesError,
    SystemAudioScope, WindowsPanelPosition, DESKTOP_SETTINGS_FORMAT,
    DESKTOP_SETTINGS_SCHEMA_VERSION,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use tempfile::TempDir;

#[test]
fn hosted_windows_upgrade_seed_is_valid_desktop_v1_settings() {
    let root = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(root.path());
    fs::write(
        store.file_path(),
        include_bytes!("../fixtures/windows-upgrade-v1.json"),
    )
    .unwrap();
    let settings = store.read_existing().unwrap();
    assert_eq!(settings.interface_language, InterfaceLanguage::Russian);
    assert!(settings.preferences.onboarding_completed);
    assert_eq!(settings.windows_setup, None);
}

#[test]
fn windows_progress_is_temporary_and_missing_in_legacy_profiles() {
    use freely_storage::WindowsSetup;
    let root = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(root.path());
    let mut settings = DesktopSettings::default();
    let save = |settings: &DesktopSettings| {
        store.open_writer().unwrap().save(settings).unwrap();
        assert_eq!(store.read_existing().unwrap(), *settings);
        serde_json::from_slice::<Value>(&fs::read(store.file_path()).unwrap()).unwrap()
    };
    assert!(save(&settings).get("windowsSetup").is_none());
    for step in [
        WindowsSetup::Audio,
        WindowsSetup::Speech,
        WindowsSetup::Answers,
    ] {
        settings.windows_setup = Some(step);
        assert!(save(&settings)["windowsSetup"].is_string());
    }
    settings.windows_setup = None;
    settings.preferences.onboarding_completed = true;
    assert!(save(&settings).get("windowsSetup").is_none());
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
    assert_eq!(store.read_windows_expanded_position().unwrap(), None);

    let position = WindowsPanelPosition { x: -1100, y: 210 };
    store.save_windows_panel_position(position).unwrap();
    let expanded = WindowsPanelPosition { x: 400, y: 32 };
    store.save_windows_expanded_position(expanded).unwrap();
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
    assert_eq!(
        reopened.read_windows_expanded_position().unwrap(),
        Some(expanded)
    );
    assert_eq!(reopened.read_with_revision().unwrap(), existing);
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
