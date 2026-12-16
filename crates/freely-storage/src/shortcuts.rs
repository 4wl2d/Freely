use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HotkeyAction {
    StartStopSession,
    ToggleOverlay,
    AnswerNow,
    CaptureAnalyze,
    ExpandCollapse,
    ClearAnswer,
    PinUnpin,
    PauseResumeMicrophone,
    PauseResumeSystemAudio,
    EndSession,
    FocusQuestion,
    TogglePresentationUI,
}

impl HotkeyAction {
    pub const ALL: [Self; 12] = [
        Self::StartStopSession,
        Self::ToggleOverlay,
        Self::AnswerNow,
        Self::CaptureAnalyze,
        Self::ExpandCollapse,
        Self::ClearAnswer,
        Self::PinUnpin,
        Self::PauseResumeMicrophone,
        Self::PauseResumeSystemAudio,
        Self::EndSession,
        Self::FocusQuestion,
        Self::TogglePresentationUI,
    ];

    pub const fn title(self) -> &'static str {
        match self {
            Self::StartStopSession => "Start / stop session",
            Self::ToggleOverlay => "Show / hide Freely",
            Self::AnswerNow => "Answer now",
            Self::CaptureAnalyze => "Capture and analyze",
            Self::ExpandCollapse => "Expand / collapse answer",
            Self::ClearAnswer => "Clear answer",
            Self::PinUnpin => "Freeze / unfreeze answer",
            Self::PauseResumeMicrophone => "Pause / resume microphone",
            Self::PauseResumeSystemAudio => "Pause / resume system audio",
            Self::EndSession => "End session",
            Self::FocusQuestion => "Focus question",
            Self::TogglePresentationUI => "Show / hide Freely in presentation",
        }
    }
}

/// Physical modifier bitmask matching Swift's single-value `ShortcutModifiers` encoding.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ShortcutModifiers {
    pub raw_value: u8,
}

impl ShortcutModifiers {
    pub const COMMAND: Self = Self { raw_value: 1 };
    pub const CONTROL: Self = Self { raw_value: 2 };
    pub const OPTION: Self = Self { raw_value: 4 };
    pub const SHIFT: Self = Self { raw_value: 8 };
    pub const ALL: Self = Self {
        raw_value: 1 | 2 | 4 | 8,
    };

    pub const fn new(raw_value: u8) -> Self {
        Self { raw_value }
    }

    pub const fn union(self, other: Self) -> Self {
        Self {
            raw_value: self.raw_value | other.raw_value,
        }
    }

    pub const fn contains(self, other: Self) -> bool {
        (self.raw_value & other.raw_value) == other.raw_value
    }

    pub fn label(self) -> String {
        let mut s = String::new();
        if self.contains(Self::CONTROL) {
            s.push('⌃');
        }
        if self.contains(Self::OPTION) {
            s.push('⌥');
        }
        if self.contains(Self::SHIFT) {
            s.push('⇧');
        }
        if self.contains(Self::COMMAND) {
            s.push('⌘');
        }
        s
    }
}

impl Serialize for ShortcutModifiers {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u8(self.raw_value)
    }
}

impl<'de> Deserialize<'de> for ShortcutModifiers {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Num(u8),
            // Early Rust workspaces wrote this shape. Read it and write Swift's format.
            Obj {
                #[serde(rename = "rawValue")]
                raw_value: u8,
            },
        }
        match Repr::deserialize(deserializer)? {
            Repr::Obj { raw_value } | Repr::Num(raw_value) => Ok(Self { raw_value }),
        }
    }
}

// Keep the persisted physical code, display label and reverse lookup together.
// These codes follow the Swift/macOS keyboard format even in shared settings.
macro_rules! shortcut_keys {
    ($($name:ident = $code:literal => $label:literal),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[repr(u32)]
        pub enum ShortcutKey {
            $($name = $code,)+
        }

        impl ShortcutKey {
            pub fn from_raw(code: u32) -> Option<Self> {
                match code {
                    $($code => Some(Self::$name),)+
                    _ => None,
                }
            }

            pub const fn label(self) -> &'static str {
                match self {
                    $(Self::$name => $label,)+
                }
            }
        }
    };
}

shortcut_keys! {
    A = 0 => "A",
    S = 1 => "S",
    D = 2 => "D",
    F = 3 => "F",
    H = 4 => "H",
    G = 5 => "G",
    Z = 6 => "Z",
    X = 7 => "X",
    C = 8 => "C",
    V = 9 => "V",
    B = 11 => "B",
    Q = 12 => "Q",
    W = 13 => "W",
    E = 14 => "E",
    R = 15 => "R",
    Y = 16 => "Y",
    T = 17 => "T",
    One = 18 => "1",
    Two = 19 => "2",
    Three = 20 => "3",
    Four = 21 => "4",
    Six = 22 => "6",
    Five = 23 => "5",
    Nine = 25 => "9",
    Seven = 26 => "7",
    Eight = 28 => "8",
    Zero = 29 => "0",
    O = 31 => "O",
    U = 32 => "U",
    I = 34 => "I",
    P = 35 => "P",
    Return = 36 => "Return",
    L = 37 => "L",
    J = 38 => "J",
    K = 40 => "K",
    Backslash = 42 => "\\",
    N = 45 => "N",
    M = 46 => "M",
    Space = 49 => "Space",
    Escape = 53 => "Escape",
    F1 = 122 => "F1",
    F2 = 120 => "F2",
    F3 = 99 => "F3",
    F4 = 118 => "F4",
    F5 = 96 => "F5",
    F6 = 97 => "F6",
    F7 = 98 => "F7",
    F8 = 100 => "F8",
    F9 = 101 => "F9",
    F10 = 109 => "F10",
    F11 = 103 => "F11",
    F12 = 111 => "F12",
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShortcutChord {
    pub key_code: u32,
    pub modifiers: ShortcutModifiers,
}

impl ShortcutChord {
    #[cfg(target_os = "macos")]
    pub const MACOS_TOGGLE: Self =
        Self::from_key(ShortcutKey::Backslash, ShortcutModifiers::COMMAND);

    pub const fn new(key_code: u32, modifiers: ShortcutModifiers) -> Self {
        Self {
            key_code,
            modifiers,
        }
    }

    pub const fn from_key(key: ShortcutKey, modifiers: ShortcutModifiers) -> Self {
        Self {
            key_code: key as u32,
            modifiers,
        }
    }

    pub fn label(&self) -> String {
        let key_label = ShortcutKey::from_raw(self.key_code)
            .map(|k| k.label().to_string())
            .unwrap_or_else(|| format!("Key {}", self.key_code));
        format!("{}{}", self.modifiers.label(), key_label)
    }

    pub fn is_valid(&self) -> bool {
        self.key_code <= 127
            && !(54..=63).contains(&self.key_code)
            && (self.modifiers.raw_value & !ShortcutModifiers::ALL.raw_value) == 0
            && (self.modifiers.raw_value
                & (ShortcutModifiers::COMMAND.raw_value | ShortcutModifiers::CONTROL.raw_value))
                != 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShortcutBinding {
    pub action: HotkeyAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chord: Option<ShortcutChord>,
}

impl ShortcutBinding {
    /// Desktop 1.0 used the shared Control–Option–Space default. Leave the
    /// preview, custom chords, unbound actions and all other actions alone.
    #[cfg(target_os = "macos")]
    pub fn migrate_macos_toggle(bindings: &mut [Self]) -> bool {
        const OLD: ShortcutChord = ShortcutChord::from_key(
            ShortcutKey::Space,
            ShortcutModifiers::CONTROL.union(ShortcutModifiers::OPTION),
        );
        let Some(toggle) = bindings.iter_mut().find(|binding| {
            binding.action == HotkeyAction::ToggleOverlay && binding.chord == Some(OLD)
        }) else {
            return false;
        };
        toggle.chord = Some(ShortcutChord::MACOS_TOGGLE);
        true
    }

    pub fn defaults() -> Vec<Self> {
        HotkeyAction::ALL
            .into_iter()
            .map(|action| Self {
                action,
                chord: action.default_chord(),
            })
            .collect()
    }
}

impl HotkeyAction {
    fn default_chord(self) -> Option<ShortcutChord> {
        let ctrl_opt = ShortcutModifiers::CONTROL.union(ShortcutModifiers::OPTION);
        let cmd_ctrl_opt = ctrl_opt.union(ShortcutModifiers::COMMAND);
        let (key, modifiers) = match self {
            Self::StartStopSession => (ShortcutKey::One, cmd_ctrl_opt),
            Self::ToggleOverlay => (ShortcutKey::Space, ctrl_opt),
            Self::AnswerNow => (ShortcutKey::Three, cmd_ctrl_opt),
            Self::CaptureAnalyze => (ShortcutKey::Four, cmd_ctrl_opt),
            Self::ExpandCollapse => (ShortcutKey::Five, cmd_ctrl_opt),
            Self::ClearAnswer => (ShortcutKey::Six, cmd_ctrl_opt),
            Self::PinUnpin => (ShortcutKey::Seven, cmd_ctrl_opt),
            Self::PauseResumeMicrophone => (ShortcutKey::Eight, cmd_ctrl_opt),
            Self::PauseResumeSystemAudio => (ShortcutKey::Nine, cmd_ctrl_opt),
            Self::EndSession => (ShortcutKey::Zero, cmd_ctrl_opt),
            Self::FocusQuestion => (ShortcutKey::Return, ctrl_opt),
            Self::TogglePresentationUI => return None,
        };
        Some(ShortcutChord::from_key(key, modifiers))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeyRegistrationStatus {
    Registered,
    Disabled,
    InvalidChord,
    Duplicate,
    SystemReserved,
    Failed { status: i32 },
}

impl HotkeyRegistrationStatus {
    pub fn message(&self) -> String {
        match self {
            Self::Registered => "Registered".to_string(),
            Self::Disabled => "Disabled; available from the menu".to_string(),
            Self::InvalidChord => {
                "Use a key with Command or Control; available from the menu".to_string()
            }
            Self::Duplicate => {
                "Assigned more than once; choose a different shortcut or use the menu".to_string()
            }
            Self::SystemReserved => {
                "Reserved by OS; choose a different shortcut or use the menu".to_string()
            }
            Self::Failed { status } => format!(
                "Could not register this shortcut ({status}); another app or OS may reserve it. Use the menu or choose another shortcut."
            ),
        }
    }
}
