//! Translate GPUI's UTF-16 offsets at the input boundary. Secret fields
//! expose only ASCII masks, and a provisional IME value cannot submit.
use super::history::difference;
use super::layout::FieldLayout;
use super::{tsf, FieldKind, MarkedText, SubmitQuestion, TextField};
use crate::windows_app::keyboard::command_key;
use gpui::{
    point, px, Bounds, ClipboardItem, Context, EntityInputHandler, KeyDownEvent, Pixels, Point,
    UTF16Selection, Window,
};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;
use zeroize::{Zeroize, Zeroizing};

impl TextField {
    pub(super) fn edit(&mut self, range: Range<usize>, text: &str) -> bool {
        let retained = self.value.len() - range.len();
        if !self.kind.fits(text, retained) {
            self.refused = self.kind.too_many(text, retained);
            return false;
        }
        self.settle();
        if !self.kind.is_secret() {
            let selection = [self.anchor, self.caret];
            self.history
                .note(range.start, &self.value[range.clone()], text, selection);
        }
        self.apply_edit(range, text);
        true
    }

    /// Keeps what an input method was composing, as one step to take back.
    pub(super) fn settle(&mut self) {
        if let Some((old, selection)) = self.composed_over.take() {
            let (at, removed, added) = difference(&old, &self.value);
            self.history.note_composed(at, removed, added, selection);
        }
        if let Some(marked) = self.marked.take() {
            let text = &self.value[marked.range.clone()];
            let selection = marked.selection_before;
            self.history
                .note_composed(marked.range.start, &marked.replaced, text, selection);
        }
    }

    fn step_back(&mut self, forward: bool) {
        self.settle();
        let selection = match forward {
            false => self.history.undo(&mut self.value),
            true => self.history.redo(&mut self.value),
        };
        if let Some([anchor, caret]) = selection {
            [self.anchor, self.caret] = [anchor, caret];
            self.refused = None;
            self.layout = None;
            self.reveal();
        }
    }

    fn apply_edit(&mut self, range: Range<usize>, text: &str) {
        if self.kind.is_secret() {
            let mut updated = String::with_capacity(self.value.len() - range.len() + text.len());
            updated.push_str(&self.value[..range.start]);
            updated.push_str(text);
            updated.push_str(&self.value[range.end..]);
            self.value.zeroize();
            self.value = updated;
        } else {
            self.value.replace_range(range.clone(), text);
        }
        self.caret = range.start + text.len();
        self.anchor = self.caret;
        self.marked = None;
        self.refused = None;
        self.layout = None;
        self.reveal();
    }

    /// The caret has moved, so its line has to be in sight: in the field, and
    /// on the page around it.
    pub(super) fn reveal(&mut self) {
        self.reveal_caret |= self.kind.scrollable();
        self.reveal_field |= !self.kind.bare();
    }

    fn finish_composition(&mut self, text: &str) -> bool {
        let Some(marked) = self.marked.take() else {
            return false;
        };
        let (at, old) = (marked.range.start, marked.replaced.clone());
        let (rest, selection) = (
            self.value.len() - marked.range.len(),
            marked.selection_before,
        );
        [self.anchor, self.caret] = marked.finish(self.kind, &mut self.value, text);
        let new = &self.value[at..at + self.value.len() - rest];
        self.history.note_composed(at, &old, new, selection);
        // The words that did not go in are counted, as after a paste.
        let refused = !self.kind.fits(text, rest);
        self.refused = refused.then(|| self.kind.too_many(text, rest)).flatten();
        self.layout = None;
        self.reveal();
        true
    }

    fn edit_range(&self, range: Option<Range<usize>>) -> Range<usize> {
        range
            .map(|range| utf8_range(&self.value, range))
            .or_else(|| self.marked.as_ref().map(|marked| marked.range.clone()))
            .unwrap_or_else(|| self.selection())
    }

    pub(super) fn index_at(&self, position: Point<Pixels>) -> usize {
        self.layout.as_ref().map_or(self.caret, |layout| {
            let position = if !self.kind.multiline() {
                point(position.x, layout.bounds.top())
            } else {
                position
            };
            self.value.floor_char_boundary(layout.index_at(position))
        })
    }

    /// Where the caret is drawn. The end of a line that wraps and the start of
    /// the next one are the same place in the text.
    pub(super) fn caret_position(&self, layout: &FieldLayout) -> Point<Pixels> {
        match self.leads == Some(self.caret) {
            true => layout.leading_position(self.caret),
            false => layout.position(self.caret),
        }
    }

    /// The edge of the line with the caret, as it is on screen.
    fn line_edge(&self, end: bool) -> usize {
        let Some(layout) = self.layout.as_ref().filter(|_| self.kind.multiline()) else {
            // Not drawn since the last change, or a single line.
            return written_edge(&self.value, self.caret, end);
        };
        let row = self.caret_position(layout).y + layout.line_height * 0.5;
        let x = if end { Pixels::MAX } else { Pixels::MIN };
        self.index_at(point(x, row))
    }

    /// The caret's place after a key that moves it. With a selection, an
    /// arrow only leaves it.
    fn moved(&self, key: &str, by_words: bool, extends: bool) -> Option<usize> {
        let (text, caret, selected) = (self.value.as_str(), self.caret, self.selection());
        let leaves = !extends && !by_words && !selected.is_empty();
        Some(match key {
            "left" if leaves => selected.start,
            "right" if leaves => selected.end,
            // How many words a secret has is a secret as well.
            "left" if by_words && self.kind.is_secret() => 0,
            "right" if by_words && self.kind.is_secret() => text.len(),
            "left" if by_words => word_before(text, caret),
            "right" if by_words => word_after(text, caret),
            "left" => caret - last_letter(&text[..caret]).len(),
            "right" => caret + text[caret..].graphemes(true).next().map_or(0, str::len),
            "home" if by_words => 0,
            "end" if by_words => text.len(),
            "home" | "end" => self.line_edge(key == "end"),
            _ => return None,
        })
    }

    fn handle_command(&mut self, key: &str, extends: bool, cx: &mut Context<Self>) -> bool {
        let selected = self.selection();
        let answer = self.kind == FieldKind::Answer;
        let shortcut = if answer && key == "insert" { "c" } else { key };
        match shortcut {
            "a" => {
                self.anchor = 0;
                self.caret = self.value.len();
            }
            "x" | "v" if answer => {}
            "c" | "x" if !selected.is_empty() => {
                cx.write_to_clipboard(ClipboardItem::new_string(
                    self.value[selected.clone()].to_owned(),
                ));
                if shortcut == "x" {
                    self.edit(selected, "");
                }
            }
            "c" | "x" => {}
            "v" => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    // Windows clipboard text represents line breaks with CRLF.
                    let text = if self.kind.multiline() {
                        text.replace("\r\n", "\n")
                    } else {
                        text
                    };
                    if self.kind.is_secret() {
                        self.edit(selected, &Zeroizing::new(text));
                    } else {
                        self.edit(selected, &text);
                    }
                }
            }
            "z" => self.step_back(extends),
            "y" => self.step_back(true),
            "backspace" | "delete" => self.delete(key, true),
            _ => return self.move_caret(key, true, extends),
        }
        true
    }

    /// Takes away what is selected, or the letter or the word beside the caret.
    fn delete(&mut self, key: &str, by_words: bool) {
        let mut range = self.selection();
        if range.is_empty() {
            let caret = self.caret;
            let to = match key {
                "backspace" if by_words => self.moved("left", true, false),
                "backspace" => Some(caret - erased(&self.value[..caret]).len()),
                _ => self.moved("right", by_words, false),
            };
            let to = to.unwrap_or(caret);
            range = caret.min(to)..caret.max(to);
        }
        self.edit(range, "");
    }

    fn move_caret(&mut self, key: &str, by_words: bool, extends: bool) -> bool {
        let Some(caret) = self.moved(key, by_words, extends) else {
            return false;
        };
        self.go_to(caret, key == "home", extends);
        self.reveal();
        true
    }

    fn go_to(&mut self, caret: usize, leads: bool, extends: bool) {
        self.caret = caret;
        self.leads = leads.then_some(caret);
        if !extends {
            self.anchor = caret;
        }
    }

    /// Puts the caret where the pointer is, or a line above or below.
    pub(super) fn go_to_position(&mut self, position: Point<Pixels>, extends: bool) {
        let caret = self.index_at(position);
        let leads = self
            .layout
            .as_ref()
            .is_some_and(|layout| layout.leading_position(caret).y <= position.y);
        self.go_to(caret, leads, extends);
    }

    pub(super) fn key_down(
        &mut self,
        event: &KeyDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = &event.keystroke;
        let modifiers = key.modifiers;
        // Let the platform input handler own keys while it is composing text.
        if self.composing() {
            // Bubble handlers must not leave the editor while the IME owns these keys.
            if matches!(key.key.as_str(), "escape" | "tab")
                || (modifiers.control && command_key(&key.key) == "[")
            {
                cx.stop_propagation();
            }
            return;
        }
        if modifiers.alt {
            return;
        }
        let command = modifiers.control || modifiers.platform;
        let shortcut = if command {
            command_key(&key.key)
        } else {
            key.key.as_str()
        };
        if self.kind.is_secret()
            && ((command && matches!(shortcut, "c" | "x" | "insert"))
                || (modifiers.shift && key.key == "delete"))
        {
            cx.stop_propagation();
            return;
        }
        if command {
            if !self.handle_command(shortcut, modifiers.shift, cx) {
                return;
            }
        } else {
            let selected = self.selection();
            let answer = self.kind == FieldKind::Answer;
            match key.key.as_str() {
                "enter" if self.kind == FieldKind::Question => {
                    if modifiers.shift {
                        self.edit(selected, "\n");
                    } else if !event.is_held && self.question_to_send().is_some() {
                        cx.emit(SubmitQuestion);
                    }
                }
                "enter" if self.kind.scrollable() && !answer => {
                    self.edit(selected, "\n");
                }
                "up" | "down" if self.kind.multiline() => {
                    if let Some(layout) = &self.layout {
                        let position = self.caret_position(layout);
                        let dy = if key.key == "up" { -1. } else { 1. };
                        let position = position + point(px(0.), layout.line_height * dy);
                        self.go_to_position(position, modifiers.shift);
                        self.reveal();
                    }
                }
                key @ ("backspace" | "delete") => self.delete(key, false),
                key => {
                    if !self.move_caret(key, false, modifiers.shift) {
                        return;
                    }
                }
            }
        }
        cx.stop_propagation();
        self.changed(cx);
    }
}

/// What a step by words does not stop inside of.
#[derive(PartialEq)]
enum Piece {
    Space,
    LineEnd,
    Word,
    Sign,
}

/// By its first character, so a sign over a letter belongs to its word.
fn piece(letter: &str) -> Piece {
    match letter.chars().next() {
        Some('\n' | '\r') => Piece::LineEnd,
        Some(first) if first.is_whitespace() => Piece::Space,
        Some(first) if first.is_alphanumeric() || first == '_' => Piece::Word,
        _ => Piece::Sign,
    }
}

/// The last letter as people see it: an emoji or a letter with its accent is
/// one, however many characters it has.
fn last_letter(text: &str) -> &str {
    text.graphemes(true).next_back().unwrap_or_default()
}

/// What Backspace takes: an emoji whole, but only the last sign of a letter,
/// so an accent can be corrected without its letter.
fn erased(text: &str) -> &str {
    let letter = last_letter(text);
    match letter.chars().next().is_some_and(char::is_alphabetic) {
        true => &letter[letter.floor_char_boundary(letter.len() - 1)..],
        false => letter,
    }
}

/// How much of `kind` the text ends with.
fn ends_with(text: &str, kind: Piece) -> usize {
    let letters = text.graphemes(true).rev();
    let same = letters.take_while(|letter| piece(letter) == kind);
    same.map(str::len).sum()
}

/// How much of `kind` it begins with.
fn begins_with(text: &str, kind: Piece) -> usize {
    let same = text
        .graphemes(true)
        .take_while(|letter| piece(letter) == kind);
    same.map(str::len).sum()
}

/// The start of the word before `caret`. The start of a line is a stop too.
fn word_before(text: &str, caret: usize) -> usize {
    let at = caret - ends_with(&text[..caret], Piece::Space);
    let last = last_letter(&text[..at]);
    match piece(last) {
        _ if last.is_empty() => 0,
        Piece::LineEnd if at == caret => caret - last.len(),
        Piece::LineEnd => at,
        kind => at - ends_with(&text[..at], kind),
    }
}

/// The start of the word after `caret`, or the end of its line.
fn word_after(text: &str, caret: usize) -> usize {
    let tail = &text[caret..];
    let first = tail.graphemes(true).next().unwrap_or_default();
    let at = caret
        + match piece(first) {
            Piece::LineEnd => first.len(),
            kind => begins_with(tail, kind),
        };
    at + begins_with(&text[at..], Piece::Space)
}

/// The start or the end of the line as it was written, without the breaks
/// that the width of a field makes.
fn written_edge(text: &str, caret: usize, end: bool) -> usize {
    match end {
        false => text[..caret].rfind('\n').map_or(0, |at| at + 1),
        true => text[caret..].find('\n').map_or(text.len(), |at| caret + at),
    }
}

fn utf8_offset(text: &str, offset: usize) -> usize {
    let mut consumed = 0;
    for (byte_index, character) in text.char_indices() {
        consumed += character.len_utf16();
        if consumed > offset {
            return byte_index;
        }
    }
    text.len()
}

pub(super) fn utf8_range(text: &str, range: Range<usize>) -> Range<usize> {
    let start = utf8_offset(text, range.start);
    start..start.max(utf8_offset(text, range.end))
}

fn utf16_range(text: &str, range: Range<usize>) -> Range<usize> {
    text[..range.start].encode_utf16().count()..text[..range.end].encode_utf16().count()
}

impl EntityInputHandler for TextField {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = utf8_range(&self.value, range);
        *adjusted = Some(utf16_range(&self.value, range.clone()));
        Some(self.kind.displayed_text(&self.value[range]))
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: utf16_range(&self.value, self.selection()),
            reversed: self.caret < self.anchor,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked
            .as_ref()
            .map(|marked| utf16_range(&self.value, marked.range.clone()))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.settle();
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tsf.as_ref().is_some_and(tsf::Document::blocks_submit) {
            return;
        }
        if range.is_none() {
            if self.finish_composition(text) {
                cx.notify();
                return;
            }
            // With no active preview, IMM's empty cancellation is a no-op.
            if text.is_empty() {
                return;
            }
        }
        if self.edit(self.edit_range(range), text) || self.refused.is_some() {
            self.changed(cx);
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.kind.is_secret() {
            return;
        }
        if text.is_empty() {
            if self.finish_composition(text) {
                cx.notify();
            }
            return;
        }
        let range = self.edit_range(range);
        if !self.kind.fits(text, self.value.len() - range.len()) {
            return;
        }
        let start = range.start;
        if self
            .marked
            .as_ref()
            .is_some_and(|marked| marked.range != range)
        {
            self.settle();
        }
        let marked = self.marked.take().unwrap_or_else(|| MarkedText {
            range: range.clone(),
            replaced: self.value[range.clone()].to_owned(),
            selection_before: [self.anchor, self.caret],
        });
        self.apply_edit(range, text);
        self.marked = Some(MarkedText {
            range: start..self.caret,
            ..marked
        });
        if let Some(selection) = selection {
            let selection = utf8_range(text, selection);
            self.anchor = start + selection.start;
            self.caret = start + selection.end;
        }
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.layout.as_ref()?;
        let range = utf8_range(&self.value, range);
        Some(layout.text_bounds(range))
    }

    fn character_index_for_point(
        &mut self,
        position: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        self.layout.as_ref()?.bounds.localize(&position)?;
        Some(self.value[..self.index_at(position)].encode_utf16().count())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_ranges_are_clamped_to_character_boundaries() {
        let text = "a🧪д\n日";
        assert_eq!(utf8_range(text, 1..3), 1..5);
        assert_eq!(utf8_range(text, 2..99), 1..11);
        assert_eq!(utf16_range(text, 1..5), 1..3);
        assert_eq!(utf8_range(text, 5..6), 8..11);
    }

    #[test]
    fn a_step_by_words_stops_at_words_signs_and_lines() {
        let text = "Мой план,  one_two\n next";
        let stops = |from: usize, step: fn(&str, usize) -> usize, end: usize| {
            let mut stops = vec![from];
            while *stops.last().unwrap() != end {
                stops.push(step(text, *stops.last().unwrap()));
            }
            stops
        };
        // «Мой », «план», «,  », «one_two», the line end with its space, «next».
        assert_eq!(stops(0, word_after, text.len()), [0, 7, 15, 18, 25, 27, 31]);
        assert_eq!(
            stops(text.len(), word_before, 0),
            [31, 27, 26, 25, 18, 15, 7, 0]
        );
    }

    #[test]
    fn a_word_keeps_its_accents_and_an_emoji_all_of_its_parts() {
        // «мой» with its breve apart, a family and a flag.
        let text = "мои\u{306} 👨‍👩‍👧🇪🇸 cafe\u{301}";
        let (word, signs) = ("мои\u{306} ".len(), "👨‍👩‍👧🇪🇸 ".len());
        assert_eq!(word_after(text, 0), word);
        assert_eq!(word_after(text, word), word + signs);
        assert_eq!(word_before(text, text.len()), word + signs);
        assert_eq!(word_before(text, word + signs), word);
        assert_eq!(word_before(text, word), 0);

        assert_eq!(last_letter(text), "e\u{301}");
        assert_eq!(last_letter("👨‍👩‍👧🇪🇸"), "🇪🇸");
        assert_eq!(last_letter("a👨‍👩‍👧"), "👨‍👩‍👧");
        assert_eq!(last_letter(""), "");
    }

    #[test]
    fn backspace_takes_an_emoji_whole_and_an_accent_alone() {
        assert_eq!(erased("cafe\u{301}"), "\u{301}");
        assert_eq!(erased("cafe"), "e");
        assert_eq!(erased("заметки"), "и");
        for emoji in ["👨‍👩‍👧", "👍🏽", "🇪🇸", "1\u{fe0f}\u{20e3}"] {
            assert_eq!(erased(&format!("ok{emoji}")), emoji);
        }
        assert_eq!(erased("one\n"), "\n");
        assert_eq!(erased(""), "");
    }

    #[test]
    fn a_field_that_was_not_drawn_yet_still_has_lines() {
        let text = "Первая\nвторая\n";
        let second = "Первая\n".len();
        assert_eq!(written_edge(text, second + 4, false), second);
        assert_eq!(written_edge(text, second + 4, true), text.len() - 1);
        assert_eq!(written_edge(text, 2, false), 0);
        assert_eq!(written_edge(text, second, true), text.len() - 1);
        assert_eq!(written_edge(text, text.len(), false), text.len());
        assert_eq!(written_edge("one line", 3, true), 8);
    }
}
