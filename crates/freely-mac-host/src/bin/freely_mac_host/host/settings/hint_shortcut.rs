use freely_mac_host::protocol::{HintShortcutError, DEFAULT_HINT_SHORTCUT, HINT_SHORTCUT_CHOICES};
use freely_storage::{
    DesktopSettingsStore, HotkeyAction, ShortcutBinding, ShortcutChord, ShortcutKey,
    ShortcutModifiers,
};

// Desktop inherited this default from Preview. Keep the stored binding shape
// and preserve all other assignments when interpreting the Desktop default.
const LEGACY_HINT: ShortcutChord = ShortcutChord::from_key(
    ShortcutKey::Three,
    ShortcutModifiers::COMMAND
        .union(ShortcutModifiers::CONTROL)
        .union(ShortcutModifiers::OPTION),
);

pub(in crate::host) fn desktop_shortcuts(
    mut shortcuts: Vec<ShortcutBinding>,
) -> Vec<ShortcutBinding> {
    if let Some(hint) = shortcuts
        .iter_mut()
        .find(|binding| binding.action == HotkeyAction::AnswerNow)
    {
        if hint.chord == Some(LEGACY_HINT) {
            hint.chord = Some(DEFAULT_HINT_SHORTCUT);
        }
    }
    shortcuts
}

pub(super) fn save_hint_shortcut(
    store: &DesktopSettingsStore,
    expected: Option<ShortcutChord>,
    selected: Option<ShortcutChord>,
) -> Result<Vec<ShortcutBinding>, HintShortcutError> {
    if !HINT_SHORTCUT_CHOICES.contains(&selected) {
        return Err(HintShortcutError::Unsupported);
    }
    let mut writer = store.open_writer().map_err(|_| HintShortcutError::Busy)?;
    let mut settings = store
        .read_existing()
        .map_err(|_| HintShortcutError::SaveFailed)?;
    let before = desktop_shortcuts(settings.preferences.shortcuts.clone());
    let current = before
        .iter()
        .find(|binding| binding.action == HotkeyAction::AnswerNow)
        .and_then(|binding| binding.chord);
    if current != expected {
        return Err(HintShortcutError::ReloadRequired);
    }
    if selected.is_some()
        && before
            .iter()
            .any(|binding| binding.action != HotkeyAction::AnswerNow && binding.chord == selected)
    {
        return Err(HintShortcutError::Conflict);
    }
    let hint = settings
        .preferences
        .shortcuts
        .iter_mut()
        .find(|binding| binding.action == HotkeyAction::AnswerNow)
        .ok_or(HintShortcutError::SaveFailed)?;
    hint.chord = selected;
    let intended = desktop_shortcuts(settings.preferences.shortcuts.clone());
    let saved = writer.save(&settings).is_ok();
    let readback = store
        .read_existing()
        .map(|settings| desktop_shortcuts(settings.preferences.shortcuts));
    match readback {
        Ok(shortcuts) if saved && shortcuts == intended => Ok(shortcuts),
        Ok(shortcuts) if !saved && shortcuts == before && before != intended => {
            Err(HintShortcutError::SaveFailed)
        }
        _ => Err(HintShortcutError::ReloadRequired),
    }
}
