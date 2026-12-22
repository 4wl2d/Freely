//! How much of a text field's limit is left, and the words that say so.

/// How much of a field's limit is left, in characters like those already in
/// it. A person hears of it only when it starts to matter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextRoom {
    #[default]
    Plenty,
    Left(usize),
    Over(usize),
    /// What was typed or pasted last did not go in: it was this much longer
    /// than the room.
    Refused(usize),
}

impl TextRoom {
    /// `limit` counts UTF-8 bytes, so a Cyrillic letter takes two.
    pub fn of(text: &str, limit: usize) -> Self {
        let bytes = text.len();
        if bytes <= limit - limit / 5 {
            return Self::Plenty;
        }
        let exact = |apart: usize| apart * text.chars().count();
        match bytes.checked_sub(limit) {
            None | Some(0) => Self::Left(exact(limit - bytes) / bytes),
            Some(over) => Self::Over(exact(over).div_ceil(bytes)),
        }
    }

    pub fn too_long(self) -> bool {
        matches!(self, Self::Over(_))
    }

    /// Nothing while there is plenty.
    pub fn words(self, russian: bool) -> Option<String> {
        match self {
            Self::Plenty => None,
            Self::Left(0) if russian => Some("Больше не поместится".into()),
            Self::Left(0) => Some("No room left".into()),
            Self::Left(left) if russian => Some(format!("Поместится ещё знаков: {left}")),
            Self::Left(1) => Some("Room for 1 more character".into()),
            Self::Left(left) => Some(format!("Room for {left} more characters")),
            Self::Over(over) if russian => Some(format!("Лишних знаков: {over}")),
            Self::Over(1) => Some("1 character too many".into()),
            Self::Over(over) => Some(format!("{over} characters too many")),
            Self::Refused(over) if russian => {
                Some(format!("Текст не поместился, лишних знаков: {over}"))
            }
            Self::Refused(1) => Some("That didn't fit: 1 character too many".into()),
            Self::Refused(over) => Some(format!("That didn't fit: {over} characters too many")),
        }
    }

    /// The same beside a name in a window with room for few words.
    pub fn short_words(self, russian: bool) -> Option<String> {
        let (words, count) = match self {
            Self::Plenty => return None,
            Self::Left(left) if russian => ("Ещё", left),
            Self::Left(left) => ("Left", left),
            Self::Over(over) | Self::Refused(over) if russian => ("Лишних", over),
            Self::Over(over) | Self::Refused(over) => ("Too many", over),
        };
        Some(format!("{words}: {count}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_room_left_is_told_only_when_it_runs_short() {
        assert_eq!(TextRoom::of("", 900), TextRoom::Plenty);
        assert_eq!(TextRoom::of(&"a".repeat(720), 900), TextRoom::Plenty);
        assert_eq!(TextRoom::of(&"a".repeat(721), 900), TextRoom::Left(179));
        assert_eq!(TextRoom::of(&"a".repeat(800), 900), TextRoom::Left(100));
        // A Cyrillic letter takes two bytes, so half as many still fit.
        assert_eq!(TextRoom::of(&"я".repeat(400), 900), TextRoom::Left(50));
        assert_eq!(TextRoom::of(&"a".repeat(900), 900), TextRoom::Left(0));
        assert_eq!(TextRoom::of(&"a".repeat(901), 900), TextRoom::Over(1));
        assert_eq!(TextRoom::of(&"я".repeat(460), 900), TextRoom::Over(10));
        assert!(TextRoom::Over(10).too_long());
        // What did not go in changes nothing about the text that is there.
        assert!(!TextRoom::Refused(10).too_long());
        for russian in [false, true] {
            assert!(TextRoom::Plenty.words(russian).is_none());
            assert!(TextRoom::Plenty.short_words(russian).is_none());
            for room in [
                TextRoom::Left(0),
                TextRoom::Left(12),
                TextRoom::Over(12),
                TextRoom::Refused(12),
            ] {
                assert!(room.words(russian).is_some());
                assert!(room.short_words(russian).is_some());
            }
        }
    }

    #[test]
    fn the_words_name_the_same_letters_in_both_languages() {
        let words = |room: TextRoom| [false, true].map(|russian| room.words(russian).unwrap());
        assert_eq!(
            words(TextRoom::Left(35)),
            ["Room for 35 more characters", "Поместится ещё знаков: 35"]
        );
        assert_eq!(
            words(TextRoom::Left(0)),
            ["No room left", "Больше не поместится"]
        );
        assert_eq!(
            words(TextRoom::Over(12)),
            ["12 characters too many", "Лишних знаков: 12"]
        );
    }
}
