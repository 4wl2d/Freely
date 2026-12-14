//! Translate GPUI's UTF-16 offsets at the input boundary. Secret fields
//! expose only ASCII masks, and a provisional IME value cannot submit.
use super::{tsf, FieldKind, MarkedText, SubmitQuestion, TextField};
use crate::windows_app::keyboard::command_key;
use gpui::{
    point, px, Bounds, ClipboardItem, Context, EntityInputHandler, KeyDownEvent, Pixels, Point,
    UTF16Selection, Window,
};
use std::ops::Range;
use zeroize::{Zeroize, Zeroizing};

impl TextField {
    fn edit(&mut self, range: Range<usize>, text: &str) -> bool {
        if !self.kind.fits(text, self.value.len() - range.len()) {
            return false;
        }
        self.apply_edit(range, text);
        true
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
        self.layout = None;
        self.reveal_caret |= self.kind.scrollable();
    }

    fn finish_composition(&mut self, text: &str) -> bool {
        let Some(marked) = self.marked.take() else {
            return false;
        };
        [self.anchor, self.caret] = marked.finish(self.kind, &mut self.value, text);
        self.layout = None;
        self.reveal_caret |= self.kind.scrollable();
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

    fn handle_command(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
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
            _ => return false,
        }
        true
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
            if !self.handle_command(shortcut, cx) {
                return;
            }
        } else {
            let selected = self.selection();
            let previous = || {
                self.value[..self.caret]
                    .char_indices()
                    .next_back()
                    .map_or(0, |(index, _)| index)
            };
            let next = || {
                self.caret
                    + self.value[self.caret..]
                        .chars()
                        .next()
                        .map_or(0, char::len_utf8)
            };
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
                        let position = layout.position(self.caret);
                        let dy = if key.key == "up" { -1. } else { 1. };
                        self.caret =
                            self.index_at(position + point(px(0.), layout.line_height * dy));
                        if !modifiers.shift {
                            self.anchor = self.caret;
                        }
                    }
                }
                "left" | "right" | "home" | "end" => {
                    self.caret = match key.key.as_str() {
                        "left" if !modifiers.shift && !selected.is_empty() => selected.start,
                        "right" if !modifiers.shift && !selected.is_empty() => selected.end,
                        "left" => previous(),
                        "right" => next(),
                        "home" => 0,
                        _ => self.value.len(),
                    };
                    if !modifiers.shift {
                        self.anchor = self.caret;
                    }
                }
                "backspace" | "delete" => {
                    let range = if !selected.is_empty() {
                        selected
                    } else if key.key == "backspace" {
                        previous()..self.caret
                    } else {
                        self.caret..next()
                    };
                    self.edit(range, "");
                }
                _ => return,
            }
            if self.kind.scrollable()
                && matches!(
                    key.key.as_str(),
                    "up" | "down" | "left" | "right" | "home" | "end"
                )
            {
                self.reveal_caret = true;
            }
        }
        cx.stop_propagation();
        self.changed(cx);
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
        self.marked = None;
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
        if self.edit(self.edit_range(range), text) {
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
        let marked = self
            .marked
            .take()
            .filter(|marked| marked.range == range)
            .unwrap_or_else(|| MarkedText {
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
}
