use freely_storage::{ShortcutChord, ShortcutKey, ShortcutModifiers};
use serde::{Deserialize, Serialize};

pub const DEFAULT_HINT_SHORTCUT: ShortcutChord =
    ShortcutChord::from_key(ShortcutKey::Return, ShortcutModifiers::COMMAND);

pub const HINT_SHORTCUT_CHOICES: [Option<ShortcutChord>; 5] = [
    Some(DEFAULT_HINT_SHORTCUT),
    Some(ShortcutChord::from_key(
        ShortcutKey::Return,
        ShortcutModifiers::COMMAND.union(ShortcutModifiers::SHIFT),
    )),
    Some(ShortcutChord::from_key(
        ShortcutKey::Return,
        ShortcutModifiers::CONTROL,
    )),
    Some(ShortcutChord::from_key(
        ShortcutKey::Return,
        ShortcutModifiers::CONTROL.union(ShortcutModifiers::SHIFT),
    )),
    None,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HintShortcutAvailability {
    Available,
    Disabled,
    Conflict,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortcutState {
    pub chord: Option<ShortcutChord>,
    pub availability: HintShortcutAvailability,
}

pub type HintShortcutState = ShortcutState;
pub type ToggleShortcutState = ShortcutState;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HintShortcutError {
    Unsupported,
    Conflict,
    Busy,
    SaveFailed,
    ReloadRequired,
}
