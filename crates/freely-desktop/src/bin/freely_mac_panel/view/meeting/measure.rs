//! Estimated widths of the page's words. GPUI lays text out only while it
//! paints, and a row decides before that what it has room for.
use freely_desktop::theme::space;

/// Between an icon and its word.
const GAP: f32 = space::S;

/// The advance of one character of the system font, in ems, at 14 points
/// and medium weight, where the font is spaced widest of all text sizes.
/// Each class holds letters whose measured widths lie within a few
/// hundredths of an em and takes the widest of them, so an estimate never
/// falls short of the real word and stays within 5% of it. A digit keeps
/// the width of tabular figures, which the meeting timer uses.
fn advance(letter: char) -> f32 {
    match letter {
        ' ' | 'i' | 'j' | 'l' | 'I' => 0.28,
        '.' | ',' | ':' | ';' | '·' | '\'' | '’' | '/' | '!' => 0.32,
        'f' | 't' | 'r' | '(' | ')' => 0.4,
        'г' | '-' => 0.47,
        'т' | '"' => 0.51,
        'ь' | 'з' | 's' | 'x' | 'z' | '?' => 0.54,
        'я' | 'в' | 'к' | 'х' | 'a' | 'c' | 'k' | 'v' | 'y' | 'J' => 0.56,
        'а' | 'с' | 'у' | 'э' | 'Г' | 'e' | 'F' | 'L' => 0.575,
        'е' | 'ё' | 'л' | 'ч' | 'n' | 'u' | '–' => 0.59,
        'о' | 'п' | 'h' | 'E' => 0.605,
        'б' | 'и' | 'й' | 'н' | 'Е' | 'Ё' | 'b' | 'd' | 'g' | 'o' | 'p' | 'q' => 0.62,
        'д' | 'р' | 'ц' | 'ъ' | 'Б' | 'З' | 'Р' | 'Т' | 'Ь' | 'P' | 'S' | 'T' | '+' | '0'..='9' => {
            0.65
        }
        'В' | 'К' | 'У' | 'Я' | 'B' | 'K' | 'R' | 'V' | 'Y' | 'Z' | '«' | '»' => 0.685,
        'А' | 'Л' | 'Х' | 'Ч' | 'A' | 'C' | 'X' | '&' => 0.715,
        'Д' | 'П' | 'С' | 'Э' | 'D' | 'G' | 'H' | 'N' | 'U' => 0.75,
        'м' | 'ф' | 'ы' | 'И' | 'Й' | 'Н' | 'О' | 'Ц' | 'Ъ' | 'O' | 'Q' => 0.78,
        'ж' | 'ю' | 'w' => 0.815,
        'ш' | 'щ' | 'Ф' | '…' => 0.865,
        'М' | 'm' | 'M' | '—' => 0.89,
        'Ш' | 'Ы' | 'W' | '%' => 0.98,
        'Ж' | 'Щ' | 'Ю' => 1.025,
        // The glyphs of a keycap.
        '⌘' | '⌃' | '␣' | '⎋' => 0.94,
        '↩' | '⌥' | '⇧' => 1.005,
        // Other symbols and scripts can take more than an em.
        _ => 1.05,
    }
}

/// A width for medium body text, which is 0.875 em, that is never short of
/// the drawn one and at most 5% over it at 100%.
pub(in crate::view) fn text_width(label: &str, rem: f32) -> f32 {
    label.chars().map(advance).sum::<f32>() * 0.875 * rem
}

/// A semibold label runs up to 2.6% wider than the medium one.
pub(super) const SEMIBOLD: f32 = 1.03;

/// The heading size, in body sizes: Ask, Hint and the view tabs.
pub(super) const HEADING: f32 = 0.9375 / 0.875;

/// A keycap as kit draws it: five points of padding on both sides, a
/// one-point border and caption-sized glyphs, which the system font spaces
/// a little wider than body text.
pub(in crate::view) fn keycap_width(keys: &str, rem: f32) -> f32 {
    let glyphs = keys.chars().map(advance).sum::<f32>();
    2.0 * (space::XS + 1.0) + 2.0 + 1.02 * 0.75 * rem * glyphs
}

/// A small button with an icon and a label, as kit draws it: half an
/// em of padding on both sides.
pub(in crate::view) fn labelled_width(label: &str, rem: f32, icon: bool) -> f32 {
    rem + if icon { 0.875 * rem + GAP } else { 0.0 } + text_width(label, rem)
}

/// Keycaps use symbols in every language.
pub(super) fn keycap_glyphs(label: &str) -> String {
    label
        .replace("Return", "↩")
        .replace("Escape", "⎋")
        .replace("Space", "␣")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The widths of the system font at body size (14 points, medium), as
    /// measured on macOS. Every estimate must cover the real word, or the
    /// bar keeps a part that then gets cut.
    const MEASURED: [(&str, f32); 24] = [
        ("Продолжить", 87.0),
        ("Пауза", 41.3),
        ("Что сказать", 81.9),
        ("Сказать", 55.4),
        ("Уточнить", 63.2),
        ("Итоги · 5 мин", 92.5),
        ("Итоги", 40.8),
        ("Завершить встречу…", 145.7),
        ("Завершить…", 87.7),
        ("Resume", 53.0),
        ("Pause", 40.1),
        ("What to say", 78.2),
        ("Say", 24.2),
        ("Clarify", 43.2),
        ("Summary · 5 min", 111.1),
        ("Summary", 63.0),
        ("End meeting…", 94.6),
        ("End…", 37.1),
        ("Ответ", 40.3),
        ("Транскрипт", 81.7),
        ("Answer", 49.3),
        ("Transcript", 67.3),
        ("Подсказать", 80.8),
        ("1:02:05", 50.2),
    ];

    /// The same labels where the app draws them semibold.
    const MEASURED_SEMIBOLD: [(&str, f32); 6] = [
        ("Ask", 25.2),
        ("Спросить", 67.7),
        ("Answer", 50.4),
        ("Transcript", 68.9),
        ("Ответ", 41.0),
        ("Транскрипт", 83.2),
    ];

    /// Keycap glyphs at caption size (12 points, medium).
    const MEASURED_KEYS: [(&str, f32); 7] = [
        ("↩", 12.0),
        ("⌘↩", 23.1),
        ("⌘K", 19.2),
        ("⌃⌥H", 31.5),
        ("⌃⌥␣", 33.5),
        ("⌥⌘P", 30.7),
        ("⌃⌥⌘↩", 45.6),
    ];

    #[test]
    fn estimates_never_fall_short_of_the_system_font() {
        // Conservative, but not so much that words go early.
        let covers = |label: &str, estimate: f32, measured: f32, slack: f32| {
            assert!(estimate >= measured, "{label}: {estimate} < {measured}");
            assert!(
                estimate <= slack * measured,
                "{label}: {estimate} is far over {measured}"
            );
        };
        for (label, measured) in MEASURED {
            // The timer measured here has proportional figures. The app
            // draws tabular ones, which are wider.
            let slack = if label.starts_with(char::is_numeric) {
                1.09
            } else {
                1.05
            };
            covers(label, text_width(label, 16.0), measured, slack);
        }
        covers("1:02:05", text_width("1:02:05", 16.0), 52.9, 1.05);
        for (label, measured) in MEASURED_SEMIBOLD {
            covers(label, SEMIBOLD * text_width(label, 16.0), measured, 1.07);
        }
        for (keys, measured) in MEASURED_KEYS {
            covers(keys, keycap_width(keys, 16.0) - 12.0, measured, 1.06);
        }
    }

    #[test]
    fn keycaps_use_symbols() {
        assert_eq!(keycap_glyphs("⌘Return"), "⌘↩");
        assert_eq!(keycap_glyphs("⌃⌥Space"), "⌃⌥␣");
        assert_eq!(keycap_glyphs("⌘H"), "⌘H");
    }
}
