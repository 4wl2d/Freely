use freely_storage::{
    AppPreferences, DesktopSettings, DesktopSettingsStore, DisplayShareStore, LegacyDataMigration,
    PreferencesError, PreferencesStore,
};
use serde_json::json;
use std::fs;
use tempfile::TempDir;

#[test]
fn a_parakeet_record_cannot_hide_unrecognized_fields() {
    let root = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(root.path());
    let mut document = serde_json::to_value(DesktopSettings::default()).unwrap();
    document["localSpeech"] = json!({"kind":"parakeet","modelId":"future-model"});
    let bytes = serde_json::to_vec(&document).unwrap();
    fs::write(store.file_path(), &bytes).unwrap();
    let mut writer = store.open_writer().unwrap();
    assert_eq!(
        store.read_existing(),
        Err(PreferencesError::CorruptConfiguration)
    );
    assert_eq!(
        writer.save(&DesktopSettings::default()),
        Err(PreferencesError::CorruptConfiguration)
    );
    assert_eq!(fs::read(store.file_path()).unwrap(), bytes);
}

#[test]
fn legacy_writer_rechecks_changes_before_overwriting_a_document() {
    let root = TempDir::new().unwrap();
    let mut store = PreferencesStore::new(root.path());
    let preferences = store.load().unwrap();
    let bytes = br#"{"schemaVersion":999}"#;
    fs::write(store.file_path(), bytes).unwrap();
    assert_eq!(
        store.save(&preferences),
        Err(PreferencesError::UnsupportedVersion(999))
    );
    assert_eq!(fs::read(store.file_path()).unwrap(), bytes);
    store.clear_configuration().unwrap();
    store.save(&AppPreferences::default()).unwrap();
}

#[cfg(unix)]
#[test]
fn desktop_settings_do_not_follow_a_linked_document_or_lock() {
    use std::os::unix::fs::symlink;
    let root = TempDir::new().unwrap();
    let store = DesktopSettingsStore::new(root.path());
    let other = root.path().join("unrelated");
    let bytes = serde_json::to_vec(&DesktopSettings::default()).unwrap();
    fs::write(&other, &bytes).unwrap();
    symlink(&other, store.file_path()).unwrap();
    assert!(store.read_existing().is_err());
    assert!(store
        .open_writer()
        .unwrap()
        .save(&DesktopSettings::default())
        .is_err());
    assert!(store.file_path().is_symlink());
    fs::remove_file(root.path().join(".settings.lock")).unwrap();
    symlink(&other, root.path().join(".settings.lock")).unwrap();
    assert!(store.open_writer().is_err());
    assert_eq!(fs::read(&other).unwrap(), bytes);
}

#[test]
fn a_failed_migration_does_not_mark_data_imported() {
    let root = TempDir::new().unwrap();
    let legacy = root.path().join("MeetingCopilot");
    let destination = root.path().join("Freely");
    fs::write(&legacy, b"inaccessible tree").unwrap();
    assert_eq!(
        LegacyDataMigration::copy_if_needed(&destination, &legacy),
        Err(PreferencesError::StorageUnavailable),
    );
    assert!(!destination.join(LegacyDataMigration::MARKER).exists());

    fs::remove_file(&legacy).unwrap();
    fs::create_dir(&legacy).unwrap();
    fs::write(legacy.join("preferences.json"), b"fixture").unwrap();
    assert!(LegacyDataMigration::copy_if_needed(&destination, &legacy).unwrap());
    assert_eq!(
        fs::read(destination.join("preferences.json")).unwrap(),
        b"fixture"
    );
}

#[cfg(unix)]
#[test]
fn linked_app_directories_are_neither_read_nor_modified() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    for linked in ["Freely", "Freely/Desktop"] {
        let root = TempDir::new().unwrap();
        let original = root.path().join("other");
        fs::create_dir(&original).unwrap();
        fs::set_permissions(&original, fs::Permissions::from_mode(0o750)).unwrap();
        let path = root.path().join(linked);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        symlink(&original, path).unwrap();

        let desktop = root.path().join("Freely/Desktop");
        let store = DesktopSettingsStore::new(&desktop);
        assert!(store.read_existing().is_err());
        assert!(store.open_writer().is_err());
        assert!(DisplayShareStore::open(&desktop).is_err());
        assert_eq!(
            fs::metadata(&original).unwrap().permissions().mode() & 0o777,
            0o750
        );
        assert_eq!(fs::read_dir(&original).unwrap().count(), 0);
    }
}

#[test]
fn oversized_files_do_not_replace_last_known_visibility_or_advance_a_writer() {
    let root = TempDir::new().unwrap();
    let mut owner = DisplayShareStore::open(root.path()).unwrap();
    assert_eq!(owner.begin(), Ok(true));
    fs::write(root.path().join("display-share.json"), [b'x'; 513]).unwrap();
    assert_eq!(owner.reload(), Err(PreferencesError::CorruptConfiguration));
    assert!(owner.mode().is_hidden());
    assert_eq!(owner.unlock(), Err(PreferencesError::CorruptConfiguration));

    let store = DesktopSettingsStore::new(root.path());
    let file = fs::File::create(store.file_path()).unwrap();
    let too_large = 4 * 1_024 * 1_024 + 1;
    file.set_len(too_large).unwrap();
    drop(file);
    let mut writer = store.open_writer().unwrap();
    assert_eq!(
        writer.save(&DesktopSettings::default()),
        Err(PreferencesError::CorruptConfiguration)
    );
    assert_eq!(fs::metadata(store.file_path()).unwrap().len(), too_large);
    writer.clear_configuration().unwrap();
    assert_eq!(
        store.read_with_revision().unwrap(),
        (DesktopSettings::default(), None)
    );
}

#[cfg(unix)]
#[test]
fn saving_panel_position_preserves_linked_paths_and_staged_user_data() {
    use std::os::unix::fs::symlink;
    let root = TempDir::new().unwrap();
    let other = root.path().join("other");
    let store = DesktopSettingsStore::new(root.path());
    let position = freely_storage::WindowsPanelPosition { x: 30, y: 40 };
    fs::write(&other, b"preserve").unwrap();
    for name in [
        "windows-panel-position-v1.json",
        ".windows-panel-position-v1.tmp",
        "windows-expanded-position-v1.json",
        ".windows-expanded-position-v1.tmp",
    ] {
        let path = root.path().join(name);
        symlink(&other, &path).unwrap();
        let result = if name.contains("expanded") {
            store.save_windows_expanded_position(position)
        } else {
            store.save_windows_panel_position(position)
        };
        assert!(result.is_err());
        assert!(path.is_symlink());
        assert_eq!(fs::read(&other).unwrap(), b"preserve");
        fs::remove_file(path).unwrap();
    }
}
