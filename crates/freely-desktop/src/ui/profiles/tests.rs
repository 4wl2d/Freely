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

#[test]
fn field_limits_match_profile_validation_and_count_cyrillic_as_two_bytes() {
    for field in Field::ALL {
        let mut profile = UserProfile {
            name: "Limits".into(),
            ..UserProfile::default()
        };
        *field.value(&mut profile) = "a".repeat(field.limit());
        assert!(profile.validate().is_ok(), "{}", field.label(false));
        field.value(&mut profile).push('a');
        assert!(profile.validate().is_err(), "{}", field.label(false));
    }
    assert_eq!(Field::Name.remaining("Name"), 116);
    assert_eq!(Field::Name.remaining("Имя"), 114);
    assert_eq!(Field::Name.remaining(&"я".repeat(61)), -2);
}

#[test]
fn a_field_list_row_opens_its_field_and_keeps_the_text_like_next_field() {
    let mut editor = Editor::new(&AppPreferences::default());
    apply(&mut editor, Action::New);
    let revision = editor.revision();
    assert_eq!(
        editor.select_field(revision, Field::Vocabulary, Some("Support".into())),
        Effect::Refresh
    );
    assert_eq!(editor.field(), Some(Field::Vocabulary));
    assert_eq!(
        editor.select_field(revision, Field::Stack, Some("stale".into())),
        Effect::Keep
    );
    assert_eq!(editor.field(), Some(Field::Vocabulary));
    assert_eq!(
        editor.select_field(editor.revision(), Field::Name, Some("Rust".into())),
        Effect::Refresh
    );
    assert_eq!(editor.value(), Some("Support"));
    assert_eq!(
        editor.select_field(editor.revision(), Field::Role, None),
        Effect::Keep
    );
    assert_eq!(editor.field(), Some(Field::Name));
    assert_eq!(
        editor.select_field(editor.revision(), Field::Role, Some(String::new())),
        Effect::Keep
    );
    assert_eq!(editor.field(), Some(Field::Name));
}

#[test]
fn unsaved_changes_follow_the_typed_text_and_the_profile_list() {
    let dir = tempfile::tempdir().unwrap();
    let store = DesktopSettingsStore::new(dir.path());
    let mut editor = Editor::new(&AppPreferences::default());
    assert!(!editor.has_unsaved_changes(None));
    apply(&mut editor, Action::New);
    assert!(editor.has_unsaved_changes(Some("")));
    assert_eq!(
        editor.act(editor.revision(), Action::Save, Some("Kept".into())),
        Effect::Save
    );
    editor.save(&store).unwrap();
    assert!(!editor.has_unsaved_changes(Some("Kept")));
    assert!(editor.has_unsaved_changes(Some("Kept, then edited")));
    // Text still being composed cannot be compared, so it counts.
    assert!(editor.has_unsaved_changes(None));
}

#[test]
fn a_list_row_chooses_its_profile_and_can_return_to_the_preset() {
    let mut preferences = AppPreferences::default();
    let preset = MeetingContextPreset::Interview;
    preferences.selected_profile_id = Some(preset.id());
    let mut editor = Editor::new(&preferences);
    assert_eq!(editor.saved_preset(), Some(preset));
    apply(&mut editor, Action::New);
    let first = editor.selected().unwrap();
    let revision = editor.revision();
    assert_eq!(
        editor.act(revision, Action::New, Some("Research".into())),
        Effect::Refresh
    );
    // The text of the open field goes with its own profile.
    assert_eq!(
        editor.select(editor.revision(), first, Some("Support".into())),
        Effect::Refresh
    );
    let names: Vec<_> = editor
        .entries()
        .map(|(_, name, _)| name.to_owned())
        .collect();
    assert_eq!(names, ["Research", "Support"]);
    assert!(editor.filled(Field::Name) && !editor.filled(Field::Role));
    // A name that cannot be saved keeps its profile open.
    assert_eq!(
        editor.select(editor.revision(), preset.id(), Some(String::new())),
        Effect::Keep
    );
    assert_eq!(editor.selected(), Some(first));
    // A row drawn before the last change does nothing, nor does one that is
    // not in the list.
    let name = || Some("Research".to_owned());
    assert_eq!(editor.select(revision, preset.id(), name()), Effect::Keep);
    assert_eq!(
        editor.select(
            editor.revision(),
            MeetingContextPreset::General.id(),
            name()
        ),
        Effect::Keep
    );
    assert_eq!(
        editor.select(editor.revision(), preset.id(), name()),
        Effect::Refresh
    );
    assert_eq!(editor.selected(), Some(preset.id()));
    assert!(editor.field().is_none());
    apply(&mut editor, Action::Next);
    apply(&mut editor, Action::Delete);
    assert_eq!(editor.deleting(), Some("Research"));
    // The question comes first.
    assert_eq!(
        editor.select(editor.revision(), preset.id(), None),
        Effect::Keep
    );
}

#[test]
fn a_new_profile_is_named_in_the_language_of_the_interface() {
    for (russian, name) in [(false, "New profile"), (true, "Новый профиль")] {
        let mut editor = Editor::new(&AppPreferences::default());
        assert_eq!(editor.add(Uuid::new_v4(), None, russian), Effect::Keep);
        assert_eq!(
            editor.add(editor.revision(), None, russian),
            Effect::Refresh
        );
        assert_eq!(editor.value(), Some(name));
        // The next one keeps what was typed over the first name.
        editor.add(editor.revision(), Some("Work".into()), russian);
        let names: Vec<_> = editor.entries().map(|(_, name, _)| name).collect();
        assert_eq!(names, ["Work", name]);
    }
}
