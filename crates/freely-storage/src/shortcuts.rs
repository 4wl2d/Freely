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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum ShortcutKey {
    A = 0,
    S = 1,
    D = 2,
    F = 3,
    H = 4,
    G = 5,
    Z = 6,
    X = 7,
    C = 8,
    V = 9,
    B = 11,
    Q = 12,
    W = 13,
    E = 14,
    R = 15,
    Y = 16,
    T = 17,
    One = 18,
    Two = 19,
    Three = 20,
    Four = 21,
    Six = 22,
    Five = 23,
    Nine = 25,
    Seven = 26,
    Eight = 28,
    Zero = 29,
    O = 31,
    U = 32,
    I = 34,
    P = 35,
    Return = 36,
    L = 37,
    J = 38,
    K = 40,
    N = 45,
    M = 46,
    Space = 49,
    Escape = 53,
    F1 = 122,
    F2 = 120,
    F3 = 99,
    F4 = 118,
    F5 = 96,
    F6 = 97,
    F7 = 98,
    F8 = 100,
    F9 = 101,
    F10 = 109,
    F11 = 103,
    F12 = 111,
}

impl ShortcutKey {
    pub fn from_raw(code: u32) -> Option<Self> {
        Some(match code {
            0 => Self::A,
            1 => Self::S,
            2 => Self::D,
            3 => Self::F,
            4 => Self::H,
            5 => Self::G,
            6 => Self::Z,
            7 => Self::X,
            8 => Self::C,
            9 => Self::V,
            11 => Self::B,
            12 => Self::Q,
            13 => Self::W,
            14 => Self::E,
            15 => Self::R,
            16 => Self::Y,
            17 => Self::T,
            18 => Self::One,
            19 => Self::Two,
            20 => Self::Three,
            21 => Self::Four,
            22 => Self::Six,
            23 => Self::Five,
            25 => Self::Nine,
            26 => Self::Seven,
            28 => Self::Eight,
            29 => Self::Zero,
            31 => Self::O,
            32 => Self::U,
            34 => Self::I,
            35 => Self::P,
            36 => Self::Return,
            37 => Self::L,
            38 => Self::J,
            40 => Self::K,
            45 => Self::N,
            46 => Self::M,
            49 => Self::Space,
            53 => Self::Escape,
            122 => Self::F1,
            120 => Self::F2,
            99 => Self::F3,
            118 => Self::F4,
            96 => Self::F5,
            97 => Self::F6,
            98 => Self::F7,
            100 => Self::F8,
            101 => Self::F9,
            109 => Self::F10,
            103 => Self::F11,
            111 => Self::F12,
            _ => return None,
        })
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::One => "1",
            Self::Two => "2",
            Self::Three => "3",
            Self::Four => "4",
            Self::Five => "5",
            Self::Six => "6",
            Self::Seven => "7",
            Self::Eight => "8",
            Self::Nine => "9",
            Self::Zero => "0",
            Self::Return => "Return",
            Self::Space => "Space",
            Self::Escape => "Escape",
            Self::A => "A",
            Self::S => "S",
            Self::D => "D",
            Self::F => "F",
            Self::H => "H",
            Self::G => "G",
            Self::Z => "Z",
            Self::X => "X",
            Self::C => "C",
            Self::V => "V",
            Self::B => "B",
            Self::Q => "Q",
            Self::W => "W",
            Self::E => "E",
            Self::R => "R",
            Self::Y => "Y",
            Self::T => "T",
            Self::O => "O",
            Self::U => "U",
            Self::I => "I",
            Self::P => "P",
            Self::L => "L",
            Self::J => "J",
            Self::K => "K",
            Self::N => "N",
            Self::M => "M",
            Self::F1 => "F1",
            Self::F2 => "F2",
            Self::F3 => "F3",
            Self::F4 => "F4",
            Self::F5 => "F5",
            Self::F6 => "F6",
            Self::F7 => "F7",
            Self::F8 => "F8",
            Self::F9 => "F9",
            Self::F10 => "F10",
            Self::F11 => "F11",
            Self::F12 => "F12",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShortcutChord {
    pub key_code: u32,
    pub modifiers: ShortcutModifiers,
}

impl ShortcutChord {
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
    pub fn defaults() -> Vec<Self> {
        let cmd_ctrl_opt = ShortcutModifiers::COMMAND
            .union(ShortcutModifiers::CONTROL)
            .union(ShortcutModifiers::OPTION);
        let ctrl_opt = ShortcutModifiers::CONTROL.union(ShortcutModifiers::OPTION);
        let keys = [
            ShortcutKey::One,
            ShortcutKey::Two,
            ShortcutKey::Three,
            ShortcutKey::Four,
            ShortcutKey::Five,
            ShortcutKey::Six,
            ShortcutKey::Seven,
            ShortcutKey::Eight,
            ShortcutKey::Nine,
            ShortcutKey::Zero,
        ];
        let mut bindings: Vec<Self> = HotkeyAction::ALL[..10]
            .iter()
            .zip(keys)
            .map(|(&action, key)| Self {
                action,
                chord: Some(ShortcutChord::from_key(key, cmd_ctrl_opt)),
            })
            .collect();
        bindings[1].chord = Some(ShortcutChord::from_key(ShortcutKey::Space, ctrl_opt));
        bindings.push(Self {
            action: HotkeyAction::FocusQuestion,
            chord: Some(ShortcutChord::from_key(ShortcutKey::Return, ctrl_opt)),
        });
        bindings.push(Self {
            action: HotkeyAction::TogglePresentationUI,
            chord: None,
        });
        bindings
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
