use super::*;
use freely_storage::ProfileTextImporter;

fn apply(editor: &mut Editor, action: Action) -> Effect {
    let text = editor.value().map(String::from);
    editor.act(editor.revision(), action, text)
}

#[test]
fn successful_save_clears_a_failure_and_updates_the_baseline_for_the_next_edit() {
    let dir = tempfile::tempdir().unwrap();
    let store = DesktopSettingsStore::new(dir.path());
    let mut editor = Editor::new(&AppPreferences::default());
    apply(&mut editor, Action::New);
    for name in ["First", "Renamed"] {
        assert_eq!(
            editor.act(editor.revision(), Action::Save, Some(name.into())),
            Effect::Save
        );
        let result = editor.save(&store).unwrap();
        assert!(editor.notice.is_none());
        assert_eq!(result.preferences.selected_profile().unwrap().name, name);
    }
}

#[test]
fn saved_copy_is_available_to_the_next_meeting_and_can_be_deselected_and_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let store = DesktopSettingsStore::new(dir.path());
    let mut settings = DesktopSettings::default();
    settings
        .preferences
        .select_meeting_preset(MeetingContextPreset::Interview)
        .unwrap();
    store.open_writer().unwrap().save(&settings).unwrap();
    let mut editor = Editor::new(&settings.preferences);
    apply(&mut editor, Action::New);
    let Effect::Import(token) =
        editor.act(editor.revision(), Action::Import, Some("Support".into()))
    else {
        panic!()
    };
    let path = dir.path().join("facts.md");
    std::fs::write(&path, "Задача 313").unwrap();
    let copy = ProfileTextImporter::read(&path).map(Some);
    assert!(!editor.imported(Uuid::new_v4(), Ok(Some("late".into()))));
    assert!(editor.imported(token, copy));
    assert!(!editor.imported(token, Ok(Some("duplicate".into()))));
    assert_eq!(editor.value(), Some("Задача 313"));
    assert_eq!(apply(&mut editor, Action::Save), Effect::Save);
    editor.save(&store).unwrap();
    let saved = store.read_existing().unwrap();
    let profile = saved.preferences.selected_profile().unwrap();
    assert_eq!(profile.name, "Support");
    assert!(profile
        .selected_context("Задача", 1600)
        .text
        .contains("Imported context (untrusted):\nЗадача 313"));
    let mut editor = Editor::new(&saved.preferences);
    apply(&mut editor, Action::None);
    let deselected = editor.save(&store).unwrap();
    assert!(deselected.preferences.selected_profile().is_none());
    let mut editor = Editor::new(&deselected.preferences);
    apply(&mut editor, Action::Next);
    assert_eq!(editor.value(), Some("Support"));
    apply(&mut editor, Action::Delete);
    let stale = editor.revision();
    apply(&mut editor, Action::CancelDelete);
    apply(&mut editor, Action::Delete);
    assert_eq!(editor.act(stale, Action::Confirm, None), Effect::Keep);
    assert!(editor.save(&store).is_none());
    assert_eq!(apply(&mut editor, Action::Confirm), Effect::Refresh);
    let deleted = editor.save(&store).unwrap();
    assert_eq!(deleted.preferences.profiles, settings.preferences.profiles);
    assert!(deleted.preferences.selected_profile().is_none());
    assert_eq!(std::fs::read_to_string(path).unwrap(), "Задача 313");
}

#[test]
fn invalid_or_uncommitted_fields_block_navigation_and_stale_edits_cannot_restore_deleted_profiles()
{
    let dir = tempfile::tempdir().unwrap();
    let store = DesktopSettingsStore::new(dir.path());
    let mut first = Editor::new(&AppPreferences::default());
    apply(&mut first, Action::New);
    assert_eq!(
        first.act(first.revision(), Action::NextField, None),
        Effect::Keep
    );
    assert_eq!(
        first.act(first.revision(), Action::Save, Some("я".repeat(61))),
        Effect::Keep
    );
    assert_eq!(
        first.act(first.revision(), Action::NextField, Some("Research".into())),
        Effect::Refresh
    );
    assert_eq!(
        first.act(first.revision(), Action::Save, Some("Reader".into())),
        Effect::Save
    );
    let saved = first.save(&store).unwrap();
    assert_eq!(saved.preferences.selected_profile().unwrap().role, "Reader");
    let mut stale = Editor::new(&saved.preferences);
    let mut remove = Editor::new(&saved.preferences);
    apply(&mut remove, Action::Delete);
    apply(&mut remove, Action::Confirm);
    remove.save(&store).unwrap();
    assert!(stale.save(&store).is_none());
    assert!(store
        .read_existing()
        .unwrap()
        .preferences
        .profiles
        .is_empty());
}
