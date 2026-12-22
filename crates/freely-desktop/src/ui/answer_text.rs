//! How an answer reads: the words to say now first and larger, then the
//! support, then the points.
//!
//! The answer itself stays one plain text. Every block is a byte range of it,
//! so selection, Copy and screen readers keep the exact words and offsets.
use crate::theme::Theme;
use gpui::{FontWeight, HighlightStyle};
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// The first line: what to say now. The request asks for a short one.
    Lead,
    Body,
    /// A point of a list. Its marker is drawn as a dot or a number.
    Item,
    /// A line of a fenced code block, with its fences.
    Code,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub part: Part,
    /// The line's bytes in the answer, without its line break.
    pub range: Range<usize>,
    /// The bytes of a list marker with its space, such as "- " or "2. ".
    /// Empty for every other part.
    pub marker: Range<usize>,
    /// Whether an empty line or the start of a list separates this block
    /// from the one before it.
    pub apart: bool,
}

/// Splits an answer into lines with a role. Empty lines are gaps, not
/// blocks. A role is final from the first word of its line: whatever is
/// still written after it, the words that someone is reading aloud keep
/// their size and place.
pub fn blocks(answer: &str) -> Vec<Block> {
    let mut blocks: Vec<Block> = Vec::new();
    let mut fenced = false;
    let mut gap = false;
    let mut start = 0;
    for line in answer.split('\n') {
        let range = start..start + line.trim_end_matches('\r').len();
        start += line.len() + 1;
        let fence = line.trim_start().starts_with("```");
        if line.trim().is_empty() && !fenced {
            gap = true;
            continue;
        }
        let marker = if fenced || fence { 0 } else { marker(line) };
        let part = if fenced || fence {
            Part::Code
        } else if marker > 0 {
            Part::Item
        } else {
            Part::Body
        };
        if fence {
            fenced = !fenced;
        }
        let apart = blocks.last().is_some_and(|last| gap || (last.part != part));
        blocks.push(Block {
            part,
            marker: range.start..range.start + marker,
            range,
            apart,
        });
        gap = false;
    }
    if let Some(first) = blocks.first_mut().filter(|block| block.part == Part::Body) {
        first.part = Part::Lead;
        if let Some(next) = blocks.get_mut(1) {
            next.apart = true;
        }
    }
    blocks
}

/// The words between a pair of "**", without the marks. The request asks for
/// plain text and models still write them. The marks stay in the text, so
/// they are drawn faintly instead of being taken out.
struct Strong {
    words: Range<usize>,
}

impl Strong {
    const MARK: &'static str = "**";

    fn marks(&self) -> [Range<usize>; 2] {
        let mark = Self::MARK.len();
        [
            self.words.start - mark..self.words.start,
            self.words.end..self.words.end + mark,
        ]
    }
}

/// Finds the strong words of one line or paragraph. A pair that is not
/// closed yet is left as it was written.
fn strong(text: &str) -> Vec<Strong> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(open) = text[from..].find(Strong::MARK) {
        let start = from + open + Strong::MARK.len();
        let line = text[start..].split('\n').next().unwrap_or_default();
        let Some(length) = line.find(Strong::MARK) else {
            from = start;
            continue;
        };
        let words = &line[..length];
        from = start + length + Strong::MARK.len();
        if words.is_empty() || words.trim() != words {
            // "2 ** 3 ** 4" is arithmetic. The second mark may open a pair.
            from = start;
            continue;
        }
        found.push(Strong {
            words: start..start + length,
        });
    }
    found
}

/// How the strong words of a paragraph look, with their marks.
pub fn strong_looks(theme: Theme, text: &str) -> Vec<(Range<usize>, HighlightStyle)> {
    let mark = HighlightStyle {
        fade_out: (!theme.contrast).then_some(0.65),
        ..Default::default()
    };
    let words = HighlightStyle {
        font_weight: Some(FontWeight::SEMIBOLD),
        ..Default::default()
    };
    strong(text)
        .into_iter()
        .flat_map(|strong| {
            let [open, close] = strong.marks();
            [(open, mark), (strong.words, words), (close, mark)]
        })
        .collect()
}

/// One line of an answer as other people read it, without the marks of
/// headings, strong and emphasized words, code and tables, and without the
/// address behind the words of a link. The panel keeps them, because its text
/// is selected and copied. A mark that may mean something stays, as in
/// "2 * 3 * 4", "*.rs" or "a | b", and code is never changed. A line that only
/// draws a table or a rule leaves nothing.
pub fn without_marks(line: &str) -> String {
    if line.contains(CODE) {
        return line.to_owned();
    }
    let (words, code) = set_aside_code(line);
    let words = left_out(&words, links(&words).into_iter().flatten());
    let words = without_table(&words);
    let words = with_bullet(without_heading(&words));
    let words = left_out(&words, strong(&words).iter().flat_map(Strong::marks));
    let words = left_out(&words, emphasis(&words).into_iter().flatten());
    let mut code = code.into_iter();
    let mut plain = String::with_capacity(line.len());
    for letter in words.chars() {
        match letter {
            CODE => plain.extend(code.next()),
            letter => plain.push(letter),
        }
    }
    plain
}

/// Stands for a piece of code while the marks around it are looked at.
const CODE: char = '\0';

/// The text without the bytes of `marks`, which come in order.
fn left_out(text: &str, marks: impl IntoIterator<Item = Range<usize>>) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut at = 0;
    for mark in marks {
        plain.push_str(&text[at..mark.start]);
        at = mark.end;
    }
    plain.push_str(&text[at..]);
    plain
}

/// Takes the code between backticks out of a line. A backtick that is not
/// closed stays.
fn set_aside_code(line: &str) -> (String, Vec<&str>) {
    let mut words = String::with_capacity(line.len());
    let mut code = Vec::new();
    let mut rest = line;
    while let Some(open) = rest.find('`') {
        let after = rest[open..].trim_start_matches('`');
        let mark = &rest[open..rest.len() - after.len()];
        words.push_str(&rest[..open]);
        // Code that has backticks in it stands between more of them.
        let close = after
            .match_indices(mark)
            .map(|(at, _)| at)
            .find(|at| !after[..*at].ends_with('`') && !after[at + mark.len()..].starts_with('`'));
        if let Some(close) = close {
            words.push(CODE);
            code.push(&after[..close]);
            rest = &after[close + mark.len()..];
        } else {
            words.push_str(mark);
            rest = after;
        }
    }
    words.push_str(rest);
    (words, code)
}

/// What stands around the words of every "[words](address)". An address has a
/// letter and one of its own signs in it, so "[a](b)" stays, and so do an
/// image and brackets right after a word, as in "row[0](cell.x)".
fn links(text: &str) -> Vec<[Range<usize>; 2]> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = text[from..].find("](") {
        let (start, close) = (from, from + at);
        from = close + 2;
        let mut inner = 0;
        let open = text[start..close].rfind(|letter| {
            match letter {
                ']' => inner += 1,
                '[' if inner == 0 => return true,
                '[' => inner -= 1,
                _ => {}
            }
            false
        });
        let mut inner = 0;
        let end = text[from..].find(|letter| {
            match letter {
                '(' => inner += 1,
                ')' if inner == 0 => return true,
                ')' => inner -= 1,
                _ => {}
            }
            false
        });
        let (Some(open), Some(end)) = (open.map(|open| start + open), end.map(|end| from + end))
        else {
            continue;
        };
        let glued =
            |letter: char| letter.is_alphanumeric() || "!])".contains(letter) || letter == CODE;
        let words = !text[open + 1..close].trim().is_empty();
        if words && is_address(&text[from..end]) && !text[..open].ends_with(glued) {
            found.push([open..open + 1, close..end + 1]);
            from = end + 1;
        }
    }
    found
}

/// Whether the round brackets of a link hold an address, with or without a
/// title in quotes.
fn is_address(text: &str) -> bool {
    let text = text.trim();
    let (address, title) = text.split_once(' ').unwrap_or((text, ""));
    let title = title.trim();
    address.contains(['.', '/', ':', '#'])
        && address.contains(char::is_alphabetic)
        && !text.contains(CODE)
        && (title.is_empty() || (title.len() > 1 && title.starts_with('"') && title.ends_with('"')))
}

/// The cells of a table's row in one line. The line under its head has none.
fn without_table(line: &str) -> String {
    let row = line.trim();
    let draws = row.starts_with("---") || (row.starts_with('|') && row.contains('-'));
    if draws && row.chars().all(|letter| "-:| ".contains(letter)) {
        return String::new();
    }
    // "|a| + |b|" is no row of a table.
    let cells = row
        .strip_prefix("| ")
        .and_then(|row| row.strip_suffix(" |"))
        .filter(|cells| !cells.contains("\\|"));
    let Some(cells) = cells else {
        return line.to_owned();
    };
    let cells = cells.split('|').map(str::trim);
    let cells: Vec<_> = cells.filter(|cell| !cell.is_empty()).collect();
    cells.join(" · ")
}

fn without_heading(line: &str) -> &str {
    let words = line.trim_start_matches('#');
    if (1..=6).contains(&(line.len() - words.len())) && words.starts_with(' ') {
        words.trim_start()
    } else {
        line
    }
}

/// A point inside another one keeps its indent and gets a drawn bullet. The
/// outer points are blocks of their own.
fn with_bullet(line: &str) -> String {
    let point = line.trim_start();
    let words = point.strip_prefix("- ").or(point.strip_prefix("* "));
    match words.filter(|_| point.len() < line.len()) {
        Some(words) => format!("{}• {words}", &line[..line.len() - point.len()]),
        None => line.to_owned(),
    }
}

/// The marks around words between single "*", which hold on to the words
/// inside and to none outside.
fn emphasis(text: &str) -> Vec<[Range<usize>; 2]> {
    let word = |letter: char| letter.is_alphanumeric() || letter == CODE;
    let around = |at: usize| {
        (
            text[..at].chars().next_back(),
            text[at + 1..].chars().next(),
        )
    };
    let opens = |at: usize| {
        let (before, after) = around(at);
        before.is_none_or(|letter| !word(letter))
            && after.is_some_and(|letter| word(letter) || "«“\"'(".contains(letter))
    };
    let closes = |at: usize| {
        let (before, after) = around(at);
        before.is_some_and(|letter| !letter.is_whitespace())
            && after.is_none_or(|letter| !word(letter))
    };
    let mut alone = text
        .match_indices('*')
        .map(|(at, _)| at)
        .filter(|at| around(*at).0 != Some('*') && around(*at).1 != Some('*'))
        .peekable();
    let mut found = Vec::new();
    while let Some(open) = alone.next() {
        if let Some(close) = alone.next_if(|close| opens(open) && closes(*close)) {
            found.push([open..open + 1, close..close + 1]);
        }
    }
    found
}

/// The length of a list marker with its space, or 0.
fn marker(line: &str) -> usize {
    for bullet in ["- ", "• ", "* ", "– ", "— "] {
        if line.starts_with(bullet) {
            return bullet.len();
        }
    }
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    let rest = &line[digits..];
    if (1..=2).contains(&digits) && (rest.starts_with(". ") || rest.starts_with(") ")) {
        digits + 2
    } else {
        0
    }
}

/// Lines of an answer that are drawn as one: a paragraph, a point, or a
/// whole code block without its fences.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Piece {
    pub part: Part,
    pub range: Range<usize>,
    pub marker: Range<usize>,
    pub apart: bool,
}

/// Joins the lines of a code block. The fences are left out of the drawing
/// and stay in the text that is selected and copied.
pub fn pieces(answer: &str) -> Vec<Piece> {
    let mut pieces: Vec<Piece> = Vec::new();
    // Whether the last piece is a code block that is still open.
    let mut open = false;
    for Block {
        part,
        range,
        marker,
        apart,
    } in blocks(answer)
    {
        if part != Part::Code {
            open = false;
        } else if answer[range.clone()].trim_start().starts_with("```") {
            open = !open;
            if open {
                // The block begins on the line after its fence. Lines may
                // end with a carriage return, which no range holds.
                let start = answer[range.end..]
                    .find('\n')
                    .map_or(answer.len(), |end| range.end + end + 1);
                pieces.push(Piece {
                    part,
                    range: start..start,
                    marker: start..start,
                    apart: true,
                });
            }
            continue;
        } else if let Some(code) = pieces.last_mut().filter(|_| open) {
            code.range.end = range.end;
            continue;
        }
        pieces.push(Piece {
            part,
            range,
            marker,
            apart,
        });
    }
    pieces.retain(|piece| piece.part != Part::Code || !piece.range.is_empty());
    pieces
}

/// The first sentence of an answer, without its Markdown marks.
pub fn first_sentence(answer: &str) -> Option<String> {
    let line = answer
        .lines()
        // The fence of a code block says nothing.
        .filter(|line| !line.trim_start().starts_with("```"))
        .map(|line| {
            line.trim()
                .trim_start_matches(['#', '>', '-', '*', '•', '–', '—', ' '])
                .replace("**", "")
                .replace('`', "")
        })
        .find(|line| !line.trim().is_empty())?;
    let mut letters = line.char_indices().peekable();
    while let Some((at, letter)) = letters.next() {
        let ends = matches!(letter, '.' | '!' | '?' | '…')
            && letters.peek().is_some_and(|(_, next)| next.is_whitespace())
            // A short start such as "Yes." or "e.g." says too little.
            && line[..at].chars().count() >= 12;
        if ends {
            return Some(line[..at + letter.len_utf8()].to_owned());
        }
    }
    Some(line)
}

/// The last sentence of `speech` that ends with a question mark. "Right?"
/// alone means nothing without the sentence before it, so it brings it.
pub fn last_question(speech: &str) -> Option<&str> {
    const SHORT: usize = 12;
    let end = speech.rfind('?')? + 1;
    let mut start = 0;
    let ends = |letter: char| matches!(letter, '.' | '!' | '?' | '…');
    for (at, letter) in speech[..end - 1].char_indices().rev() {
        let after = at + letter.len_utf8();
        // A point inside a number or a name does not end a sentence.
        if ends(letter) && speech[after..].starts_with(char::is_whitespace) {
            let sentence = speech[after..end].trim();
            if sentence.chars().count() >= SHORT {
                start = after;
                break;
            }
        }
    }
    let question = speech[start..end].trim();
    (question.chars().any(char::is_alphabetic)).then_some(question)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(answer: &str) -> Vec<(Part, &str, bool)> {
        blocks(answer)
            .into_iter()
            .map(|block| (block.part, &answer[block.range], block.apart))
            .collect()
    }

    #[test]
    fn an_answer_reads_as_a_lead_its_support_and_its_points() {
        let answer =
            "Ten minutes.\n\nBoth run side by side.\n\n- Region one\n- Region two\nThen we decide.";
        assert_eq!(
            read(answer),
            [
                (Part::Lead, "Ten minutes.", false),
                (Part::Body, "Both run side by side.", true),
                (Part::Item, "- Region one", true),
                (Part::Item, "- Region two", false),
                (Part::Body, "Then we decide.", true),
            ]
        );
        for block in blocks(answer) {
            let marker = &answer[block.marker];
            assert_eq!(marker, if block.part == Part::Item { "- " } else { "" });
        }
    }

    #[test]
    fn the_first_line_leads_whatever_is_written_after_it() {
        // Someone reads the first words aloud while the rest arrives.
        let answer = format!(
            "Yes, by Friday.\nThe {} team is ready.\n\n- One\n```\ncode",
            "д".repeat(300)
        );
        let first = "Yes".len();
        for end in (first..answer.len()).filter(|end| answer.is_char_boundary(*end)) {
            assert_eq!(blocks(&answer[..end])[0].part, Part::Lead);
        }
        assert_eq!(read(&answer)[1].0, Part::Body);
        // The line under it is support, so it stands apart like any other.
        assert!(read(&answer)[1].2);
        assert_eq!(read(&"д".repeat(600))[0].0, Part::Lead);
        assert_eq!(read("1. First\n2. Second")[0].0, Part::Item);
        assert!(read("").is_empty());
        assert!(read("\n\n").is_empty());
    }

    #[test]
    fn numbers_and_dashes_inside_a_sentence_are_not_markers() {
        for line in [
            "2026 was good",
            "-5 degrees",
            "3.5 percent",
            "100. is odd",
            "*bold*",
        ] {
            assert_eq!(marker(line), 0, "{line}");
        }
        assert_eq!(marker("12) twelve"), 4);
        assert_eq!(marker("• точка"), "• ".len());
    }

    #[test]
    fn strong_words_are_found_and_their_marks_kept_in_place() {
        let words = |text: &'static str| -> Vec<&str> {
            strong(text).into_iter().map(|at| &text[at.words]).collect()
        };
        let text = "**Итог:** берём **Kafka**, не **";
        assert_eq!(words(text), ["Итог:", "Kafka"]);
        for mark in strong(text).iter().flat_map(Strong::marks) {
            assert_eq!(&text[mark], "**");
        }
        assert_eq!(without_marks(text), "Итог: берём Kafka, не **");
        for plain in ["2 ** 3 ** 4", "****", "**open", "a*b*c", "**one\ntwo**", ""] {
            assert!(words(plain).is_empty(), "{plain}");
            assert_eq!(without_marks(plain), plain);
        }
    }

    #[test]
    fn other_people_read_words_instead_of_marks() {
        for (line, words) in [
            ("### Next steps", "Next steps"),
            ("## **Итог**: `Kafka`", "Итог: Kafka"),
            (
                "This is *important* (*really*).",
                "This is important (really).",
            ),
            ("***Both*** at once, *«так»*", "Both at once, «так»"),
            (
                "Run `cargo test` and **`make *.rs`**",
                "Run cargo test and make *.rs",
            ),
            ("Use ``a `b` c`` here", "Use a `b` c here"),
            ("| Option | Cost |", "Option · Cost"),
            ("| **Queue** | `a | b` | |", "Queue · a | b"),
            ("|---|:--:|", ""),
            ("| - | - |", ""),
            ("---", ""),
            ("  - a *point* inside", "  • a point inside"),
            (
                "See [the plan](https://a.io/b_(c)) today.",
                "See the plan today.",
            ),
            (
                "**[Цены](docs/x.md)** и [почта](mailto:a@b.io)",
                "Цены и почта",
            ),
            ("[**One**](#one), [`two`](/two \"Two\")", "One, two"),
            ("- [[1]](https://a.io), [a [b]](b.io)", "- [1], a [b]"),
            ("| [Plan](https://a.io) | 2 |", "Plan · 2"),
        ] {
            assert_eq!(without_marks(line), words, "{line}");
        }
    }

    #[test]
    fn a_mark_that_may_mean_something_stays() {
        for line in [
            "2 * 3 * 4",
            "Copy *.rs and *.toml",
            "Price* and *terms",
            "*args and *kwargs",
            "SELECT * FROM orders",
            "C# and #1 priority",
            "#hashtag",
            "a | b",
            "|x| = 5",
            "|a| + |b|",
            "| 1 \\| 2 | 3 |",
            "snake_case and __init__",
            "An open ` stays",
            "Ends - like this -",
            "-- so be it",
            "https://a.io/b, <https://a.io> or (a.io)",
            "[ ] to do, [1] and [see below] (a.io)",
            "[a](b), row[0](cell.x), [see](the note.) and [0](1.5)",
            "![chart](a.png), [](a.io), [open](https://a.io",
        ] {
            assert_eq!(without_marks(line), line);
        }
        // Code is shown as it was written, whatever stands in it.
        assert_eq!(
            without_marks("`**kwargs**` and `a*b*c`"),
            "**kwargs** and a*b*c"
        );
        assert_eq!(
            without_marks("`# note` or `| a | b |`"),
            "# note or | a | b |"
        );
        assert_eq!(
            without_marks("`[a](b.io)`, [c](`d.io`) and [e](f.io)"),
            "[a](b.io), [c](d.io) and e"
        );
    }

    #[test]
    fn code_keeps_every_line_with_its_fences() {
        let answer = "Run this:\n```\n- not a list\n\nlet a = 1;\n```\nDone.";
        let parts: Vec<_> = read(answer).into_iter().map(|(part, ..)| part).collect();
        use Part::*;
        assert_eq!(parts, [Lead, Code, Code, Code, Code, Code, Body]);
    }

    #[test]
    fn windows_line_breaks_stay_outside_the_blocks() {
        assert_eq!(read("One.\r\n\r\nTwo.")[1], (Part::Body, "Two.", true));
        assert_eq!(read("One.\r\n\r\nTwo.")[0], (Part::Lead, "One.", false));
    }

    #[test]
    fn the_first_sentence_leaves_marks_and_short_starts_behind() {
        for (answer, first) in [
            (
                "**Rolling back** takes ten minutes. Then more.",
                "Rolling back takes ten minutes.",
            ),
            (
                "Yes. We can do it by Friday. Really.",
                "Yes. We can do it by Friday.",
            ),
            ("# Plan\n\nDo it.", "Plan"),
            ("```sh\nfreely --status\n```", "freely --status"),
            (
                "- Version 2.5 ships first, then the rest",
                "Version 2.5 ships first, then the rest",
            ),
            (
                "\n\nОткат занимает десять минут! Дальше…",
                "Откат занимает десять минут!",
            ),
        ] {
            assert_eq!(first_sentence(answer).as_deref(), Some(first));
        }
        assert_eq!(first_sentence(" \n "), None);
    }

    #[test]
    fn a_code_block_is_one_piece_without_its_fences() {
        let answer = "Run this:\n\n```sh\ncargo test\n\ncargo run\n```\nThen look.";
        let read: Vec<_> = pieces(answer)
            .into_iter()
            .map(|piece| (piece.part, &answer[piece.range]))
            .collect();
        assert_eq!(
            read,
            [
                (Part::Lead, "Run this:"),
                (Part::Code, "cargo test\n\ncargo run"),
                (Part::Body, "Then look."),
            ]
        );
        let returns = "```\r\nlet a\r\n```\r\nThen";
        let read: Vec<_> = pieces(returns)
            .into_iter()
            .map(|piece| &returns[piece.range])
            .collect();
        assert_eq!(read, ["let a", "Then"]);
        // While it is written, a fence without a line draws nothing and an
        // open block shows what has come.
        assert_eq!(pieces("```").len(), 0);
        let open = "```\nlet a";
        assert_eq!(&open[pieces(open)[0].range.clone()], "let a");
    }
}
