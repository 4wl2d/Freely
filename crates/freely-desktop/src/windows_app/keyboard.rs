//! GPUI's Windows key names reflect the active layout. Normalize only
//! command chords, never text input, IME composition, or an AltGr character.
pub(super) fn command_key(key: &str) -> &str {
    match key {
        "ф" | "Ф" => "a",
        "с" | "С" => "c",
        "ч" | "Ч" => "x",
        "м" | "М" => "v",
        "л" | "Л" => "k",
        "х" | "Х" => "[",
        "б" | "Б" => ",",
        "я" | "Я" => "z",
        "н" | "Н" => "y",
        _ => key,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_and_panel_shortcuts_recognize_both_cases_of_the_russian_layout() {
        for (lower, upper, key) in [
            ("ф", "Ф", "a"),
            ("с", "С", "c"),
            ("ч", "Ч", "x"),
            ("м", "М", "v"),
            ("л", "Л", "k"),
            ("х", "Х", "["),
            ("б", "Б", ","),
            ("я", "Я", "z"),
            ("н", "Н", "y"),
        ] {
            assert_eq!(command_key(lower), key);
            assert_eq!(command_key(upper), key);
            assert_eq!(command_key(key), key);
        }
        assert_eq!(command_key("ж"), "ж");
        assert_eq!(command_key("enter"), "enter");
    }
}
