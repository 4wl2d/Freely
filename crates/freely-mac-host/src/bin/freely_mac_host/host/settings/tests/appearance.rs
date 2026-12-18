use super::*;
use crate::host::settings::placement::save_panel_placement;
use freely_storage::{HotkeyAction, PanelGeometry, DEFAULT_TEXT_SIZE_PERCENT};

#[test]
fn dragging_and_locking_during_launch_preserves_start_until_the_first_snapshot() {
    let (_directory, store) = fixture_store();
    let committed = save_meeting_preparation(
        &store,
        MeetingPreparation {
            onboarding_completed: true,
            interface_language: MeetingLanguage::English,
            speech_language: Some("en".into()),
            microphone: MeetingMicrophone::SystemDefault,
            system_audio: MeetingSystemAudio::Off,
        },
        None,
        false,
        None,
    )
    .unwrap();
    let mut geometry = PanelGeometry {
        display_id: 3,
        expanded: true,
        x: 24.0,
        y: 36.0,
        width: 720.0,
        height: 520.0,
        display_uuid: None,
    };
    let mut writes = PanelWrites::default();
    writes.moved(geometry.clone());
    geometry.x = 66.0;
    writes.moved(geometry.clone());
    writes.lock = Some((8, true));
    assert_eq!(writes.flush(Some(&store), true), None);
    assert_eq!(
        store.read_with_revision().unwrap().1,
        Some(committed.settings_revision)
    );
    assert_eq!(writes.flush(Some(&store), false), Some((8, Ok(true))));
    let settings = store.read_existing().unwrap();
    assert_eq!(settings.preferences.panel.geometries, [geometry]);
    assert!(settings.preferences.panel.position_locked);
    assert!(settings.preferences.audio.microphone_enabled);
    assert!(!settings.preferences.audio.system_audio_enabled);
}

#[test]
fn saving_compact_placement_preserves_expanded_and_disconnected_frames() {
    let (_directory, store) = fixture_store();
    let mut settings = store.read_existing().unwrap();
    let compact = PanelGeometry {
        display_id: 1,
        expanded: false,
        x: 24.0,
        y: 36.0,
        width: 720.0,
        height: 128.0,
        display_uuid: Some("00000000-0000-0000-0000-000000000001".into()),
    };
    let expanded = PanelGeometry {
        expanded: true,
        height: 520.0,
        ..compact.clone()
    };
    let disconnected = PanelGeometry {
        display_id: 2,
        display_uuid: Some("00000000-0000-0000-0000-000000000002".into()),
        ..compact.clone()
    };
    settings.preferences.panel.geometries =
        vec![expanded.clone(), disconnected.clone(), compact.clone()];
    store.open_writer().unwrap().save(&settings).unwrap();

    let moved = PanelGeometry {
        display_id: 3,
        x: -510.0,
        ..compact
    };
    save_panel_placement(Some(&store), moved.clone());

    let panel = store.read_existing().unwrap().preferences.panel;
    assert_eq!(last_panel_placement(&panel, false), Some(&moved));
    assert_eq!(last_panel_placement(&panel, true), Some(&expanded));
    let new_expanded = PanelGeometry {
        expanded: true,
        height: 612.0,
        ..moved.clone()
    };
    save_panel_placement(Some(&store), new_expanded.clone());
    store.save_panel_position_lock(true).unwrap();
    let stale = PanelGeometry {
        x: 700.0,
        ..moved.clone()
    };
    save_panel_placement(Some(&store), stale);
    let locked = store.read_existing().unwrap().preferences.panel;
    assert_eq!(last_panel_placement(&locked, false), Some(&moved));
    assert_eq!(last_panel_placement(&locked, true), Some(&new_expanded));
    assert_eq!(panel.geometries, vec![expanded, disconnected, moved]);
    assert_eq!(
        store.read_existing().unwrap().api_answer,
        settings.api_answer
    );
}

#[test]
fn upgraded_opacity_is_editable_against_the_displayed_value() {
    let (_directory, store) = fixture_store();
    let mut settings = store.read_existing().unwrap();
    settings.preferences.overlay.opacity = 0.94;
    store.open_writer().unwrap().save(&settings).unwrap();
    assert_eq!(save_panel_opacity(&store, 0.76, 1.0), Ok(1.0));
    assert_eq!(save_panel_opacity(&store, 1.0, 0.76), Ok(0.76));
    assert_eq!(
        store.read_existing().unwrap().preferences.overlay.opacity,
        0.76
    );
}

#[test]
fn saving_panel_opacity_compares_the_existing_setting_and_keeps_other_preferences() {
    let (_directory, store) = fixture_store();
    let mut settings = store.read_existing().unwrap();
    settings.preferences.overlay.opacity = 0.42;
    settings.preferences.audio.speech_language = "ru".into();
    store.open_writer().unwrap().save(&settings).unwrap();

    assert_eq!(
        save_panel_opacity(&store, 0.94, 0.85),
        Err(PanelOpacityError::ReloadRequired)
    );
    assert_eq!(
        save_panel_opacity(&store, 0.42, 0.34),
        Err(PanelOpacityError::InvalidSelection)
    );
    assert_eq!(store.read_existing().unwrap(), settings);

    assert_eq!(save_panel_opacity(&store, 0.42, 0.85), Ok(0.85));
    settings.preferences.overlay.opacity = 0.85;
    assert_eq!(store.read_existing().unwrap(), settings);
}

#[test]
fn saving_text_size_rejects_a_stale_panel_without_replacing_other_settings() {
    let (_directory, store) = fixture_store();
    let mut settings = store.read_existing().unwrap();
    settings.preferences.overlay.opacity = 0.42;
    store.open_writer().unwrap().save(&settings).unwrap();

    assert_eq!(
        save_text_size(&store, DEFAULT_TEXT_SIZE_PERCENT, 150),
        Ok(150)
    );
    settings.appearance.text_size_percent = 150;
    assert_eq!(store.read_existing().unwrap(), settings);
    assert_eq!(
        save_text_size(&store, DEFAULT_TEXT_SIZE_PERCENT, 200),
        Err(TextSizeError::ReloadRequired)
    );
    assert_eq!(
        save_text_size(&store, 150, 201),
        Err(TextSizeError::InvalidSelection)
    );
    assert_eq!(store.read_existing().unwrap(), settings);
}

#[test]
fn upgrades_only_the_legacy_toggle_on_disk_once() {
    use freely_storage::{ShortcutBinding, ShortcutModifiers};

    let (_directory, store) = fixture_store();
    let fresh = load_desktop_shortcuts(&store).unwrap();
    assert!(!store.file_path().exists());
    let mut settings = store.read_existing().unwrap();
    settings.preferences.shortcuts = ShortcutBinding::defaults();
    settings.preferences.shortcuts.reverse();
    settings.preferences.audio.speech_language = "ru".into();
    settings
        .preferences
        .shortcuts
        .iter_mut()
        .find(|binding| binding.action == HotkeyAction::FocusQuestion)
        .unwrap()
        .chord = Some(ShortcutChord::new(13, ShortcutModifiers::COMMAND));
    store.open_writer().unwrap().save(&settings).unwrap();
    let original = settings.clone();
    let toggle = settings
        .preferences
        .shortcuts
        .iter_mut()
        .find(|binding| binding.action == HotkeyAction::ToggleOverlay)
        .unwrap();
    assert_eq!(toggle.chord.unwrap().label(), "⌃⌥Space");
    toggle.chord = Some(ShortcutChord::MACOS_TOGGLE);
    let effective = desktop_shortcuts(settings.preferences.shortcuts.clone());
    assert_eq!(
        fresh
            .iter()
            .find(|b| b.action == HotkeyAction::ToggleOverlay)
            .unwrap()
            .chord,
        Some(ShortcutChord::MACOS_TOGGLE)
    );

    // A busy settings writer must not block the new binding or lose edits.
    let writer = store.open_writer().unwrap();
    assert_eq!(load_desktop_shortcuts(&store).unwrap(), effective);
    assert_eq!(store.read_existing().unwrap(), original);
    assert_eq!(desktop_shortcuts(original.preferences.shortcuts), effective);
    drop(writer);
    assert_eq!(load_desktop_shortcuts(&store).unwrap(), effective);
    assert_eq!(store.read_existing().unwrap(), settings);
    let before = std::fs::metadata(store.file_path()).unwrap();
    assert_eq!(load_desktop_shortcuts(&store).unwrap(), effective);
    use std::os::unix::fs::MetadataExt;
    assert_eq!(
        std::fs::metadata(store.file_path()).unwrap().ino(),
        before.ino()
    );
}

#[test]
fn custom_and_unbound_toggles_survive_startup_and_reloads() {
    use freely_storage::ShortcutModifiers;

    let (_directory, store) = fixture_store();
    for chord in [
        None,
        Some(ShortcutChord::new(49, ShortcutModifiers::COMMAND)),
        Some(ShortcutChord::new(19, ShortcutModifiers::new(7))),
        Some(ShortcutChord::new(42, ShortcutModifiers::new(6))),
    ] {
        let mut settings = store.read_existing().unwrap();
        for binding in &mut settings.preferences.shortcuts {
            match binding.action {
                HotkeyAction::ToggleOverlay => binding.chord = chord,
                HotkeyAction::FocusQuestion => {
                    binding.chord = Some(ShortcutChord::new(49, ShortcutModifiers::new(6)));
                }
                _ => {}
            }
        }
        store.open_writer().unwrap().save(&settings).unwrap();
        let effective = load_desktop_shortcuts(&store).unwrap();
        assert_eq!(store.read_existing().unwrap(), settings);
        assert_eq!(effective, desktop_shortcuts(settings.preferences.shortcuts));
        assert_eq!(
            effective
                .iter()
                .find(|b| b.action == HotkeyAction::ToggleOverlay)
                .unwrap()
                .chord,
            chord
        );
    }
}

#[test]
fn rejects_conflicts_and_stale_choices_before_saving_a_new_chord() {
    use freely_mac_host::protocol::{DEFAULT_HINT_SHORTCUT, HINT_SHORTCUT_CHOICES};

    let (_directory, store) = fixture_store();
    let selected = HINT_SHORTCUT_CHOICES[1];
    let mut settings = store.read_existing().unwrap();
    let other = settings
        .preferences
        .shortcuts
        .iter_mut()
        .find(|binding| binding.action == HotkeyAction::FocusQuestion)
        .unwrap();
    other.chord = selected;
    settings.preferences.audio.speech_language = "ru".into();
    store.open_writer().unwrap().save(&settings).unwrap();

    assert_eq!(
        save_hint_shortcut(&store, Some(DEFAULT_HINT_SHORTCUT), selected),
        Err(HintShortcutError::Conflict)
    );
    assert_eq!(
        save_hint_shortcut(&store, None, HINT_SHORTCUT_CHOICES[2]),
        Err(HintShortcutError::ReloadRequired)
    );
    assert_eq!(store.read_existing().unwrap(), settings);

    let selected = HINT_SHORTCUT_CHOICES[2];
    let effective = save_hint_shortcut(&store, Some(DEFAULT_HINT_SHORTCUT), selected).unwrap();
    let reloaded = store.read_existing().unwrap();
    assert_eq!(reloaded.preferences.audio.speech_language, "ru");
    assert_eq!(desktop_shortcuts(reloaded.preferences.shortcuts), effective);
    assert_eq!(
        effective
            .iter()
            .find(|binding| binding.action == HotkeyAction::AnswerNow)
            .and_then(|binding| binding.chord),
        selected
    );
}
