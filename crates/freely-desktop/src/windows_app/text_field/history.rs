//! What a person changed in a field, step by step, so that they can take it
//! back. A field with a secret notes nothing here.
use unicode_segmentation::UnicodeSegmentation;

/// How many steps a field remembers.
const STEPS: usize = 100;

/// Where a selection begins and where its caret is.
type Selection = [usize; 2];

/// Text that took the place of other text.
struct Change {
    at: usize,
    removed: String,
    added: String,
    /// What was selected before it.
    selection: Selection,
    /// One key made it, so the next letter can belong to it.
    typed: bool,
}

impl Change {
    /// Takes in the next letter that is typed or deleted, for as long as it
    /// goes on where this one ended. A word is one step.
    fn goes_on(&mut self, next: &Change) -> bool {
        if !self.typed || !next.typed {
            return false;
        }
        if next.removed.is_empty() {
            let gap = |text: &str| text.ends_with(char::is_whitespace);
            let joins = next.at == self.at + self.added.len()
                && !self.added.is_empty()
                && (gap(&next.added) || !gap(&self.added));
            if joins {
                self.added.push_str(&next.added);
            }
            return joins;
        }
        if !self.added.is_empty() || !next.added.is_empty() {
            return false;
        }
        if next.at == self.at {
            // Delete takes the letters behind the caret.
            self.removed.push_str(&next.removed);
        } else if next.at + next.removed.len() == self.at {
            self.removed.insert_str(0, &next.removed);
            self.at = next.at;
        } else {
            return false;
        }
        true
    }
}

#[derive(Default)]
pub(super) struct History {
    done: Vec<Change>,
    undone: Vec<Change>,
}

impl History {
    /// `added` takes the place of `removed`, which begins at `at`.
    pub(super) fn note(&mut self, at: usize, removed: &str, added: &str, selection: Selection) {
        let letters = |text: &str| text.graphemes(true).take(2).count();
        let typed = letters(added) + letters(removed) == 1 && added != "\n";
        self.keep(at, removed, added, selection, typed);
    }

    /// The same for what an input method composed. It is a step of its own,
    /// even if it is one letter: Chinese has no spaces to stop at.
    pub(super) fn note_composed(
        &mut self,
        at: usize,
        removed: &str,
        added: &str,
        selection: Selection,
    ) {
        self.keep(at, removed, added, selection, false);
    }

    fn keep(&mut self, at: usize, removed: &str, added: &str, selection: Selection, typed: bool) {
        if removed == added {
            return;
        }
        self.undone.clear();
        let change = Change {
            at,
            removed: removed.to_owned(),
            added: added.to_owned(),
            selection,
            typed,
        };
        if self
            .done
            .last_mut()
            .is_some_and(|last| last.goes_on(&change))
        {
            return;
        }
        if self.done.len() == STEPS {
            self.done.remove(0);
        }
        self.done.push(change);
    }

    /// Takes the last step back in `value`, and tells what was selected then.
    pub(super) fn undo(&mut self, value: &mut String) -> Option<Selection> {
        let mut change = self.done.pop()?;
        change.typed = false;
        if !replace(value, change.at, &change.added, &change.removed) {
            return self.lose();
        }
        // What is typed now begins a step of its own.
        if let Some(last) = self.done.last_mut() {
            last.typed = false;
        }
        let selection = change.selection;
        self.undone.push(change);
        Some(selection)
    }

    /// Does it again.
    pub(super) fn redo(&mut self, value: &mut String) -> Option<Selection> {
        let change = self.undone.pop()?;
        if !replace(value, change.at, &change.removed, &change.added) {
            return self.lose();
        }
        let end = change.at + change.added.len();
        self.done.push(change);
        Some([end, end])
    }

    /// The text is not the one these steps were made in.
    fn lose(&mut self) -> Option<Selection> {
        *self = Self::default();
        None
    }
}

fn replace(value: &mut String, at: usize, old: &str, new: &str) -> bool {
    let range = at..at + old.len();
    let found = value.get(range.clone()) == Some(old);
    if found {
        value.replace_range(range, new);
    }
    found
}

/// Where something else has changed `old`, what it took away there and what
/// it added.
pub(super) fn difference<'a>(old: &'a str, new: &'a str) -> (usize, &'a str, &'a str) {
    let start: usize = old
        .chars()
        .zip(new.chars())
        .take_while(|(one, other)| one == other)
        .map(|(same, _)| same.len_utf8())
        .sum();
    let end: usize = old[start..]
        .chars()
        .rev()
        .zip(new[start..].chars().rev())
        .take_while(|(one, other)| one == other)
        .map(|(same, _)| same.len_utf8())
        .sum();
    (
        start,
        &old[start..old.len() - end],
        &new[start..new.len() - end],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ops::Range;

    /// Writes as the field does, and notes it.
    fn write(history: &mut History, value: &mut String, range: Range<usize>, text: &str) {
        let removed = value[range.clone()].to_owned();
        history.note(range.start, &removed, text, [range.start, range.end]);
        value.replace_range(range, text);
    }

    fn typed(history: &mut History, value: &mut String, text: &str) {
        for letter in text.chars() {
            let end = value.len();
            write(history, value, end..end, letter.encode_utf8(&mut [0; 4]));
        }
    }

    /// Ends a composition that made `text` out of the value.
    fn compose(history: &mut History, value: &mut String, text: &str) {
        let end = value.len();
        let (at, removed, added) = difference(value, text);
        history.note_composed(at, removed, added, [end, end]);
        *value = text.to_owned();
    }

    #[test]
    fn words_are_taken_back_one_by_one_and_come_again() {
        let (mut history, mut value) = (History::default(), String::new());
        typed(&mut history, &mut value, "мои заметки");
        assert_eq!(history.undo(&mut value), Some([7, 7]));
        assert_eq!(value, "мои ");
        assert_eq!(history.undo(&mut value), Some([0, 0]));
        assert_eq!(history.undo(&mut value), None);
        assert_eq!(value, "");
        assert_eq!(history.redo(&mut value), Some([7, 7]));
        assert_eq!(history.redo(&mut value), Some([21, 21]));
        assert_eq!(value, "мои заметки");
        assert_eq!(history.redo(&mut value), None);
    }

    #[test]
    fn a_page_that_one_key_replaced_comes_back_whole_and_selected() {
        let (mut history, mut value) = (History::default(), "A page of notes".to_owned());
        let all = 0..value.len();
        write(&mut history, &mut value, all, "x");
        typed(&mut history, &mut value, "y");
        assert_eq!(value, "xy");
        assert_eq!(history.undo(&mut value), Some([1, 1]));
        assert_eq!(history.undo(&mut value), Some([0, 15]));
        assert_eq!(value, "A page of notes");
    }

    #[test]
    fn deleted_letters_are_one_step_and_a_new_change_forgets_what_was_undone() {
        let (mut history, mut value) = (History::default(), "one two".to_owned());
        for end in [7, 6, 5] {
            write(&mut history, &mut value, end - 1..end, "");
        }
        assert_eq!(value, "one ");
        assert_eq!(history.undo(&mut value), Some([6, 7]));
        assert_eq!(value, "one two");
        write(&mut history, &mut value, 0..1, "");
        write(&mut history, &mut value, 0..1, "");
        assert_eq!(value, "e two");
        assert_eq!(history.redo(&mut value), None);
        history.undo(&mut value);
        assert_eq!(value, "one two");
    }

    #[test]
    fn a_text_that_an_input_method_changed_is_one_step() {
        assert_eq!(difference("я и ты", "я и мы"), (6, "т", "м"));
        assert_eq!(difference("aa", "aaa"), (2, "", "a"));
        let (mut history, mut value) = (History::default(), String::new());
        for text in ["日", "日本", "日本語"] {
            compose(&mut history, &mut value, text);
        }
        typed(&mut history, &mut value, "!");
        assert_eq!(history.undo(&mut value), Some([9, 9]));
        assert_eq!(history.undo(&mut value), Some([6, 6]));
        assert_eq!(value, "日本");
        assert_eq!(history.undo(&mut value), Some([3, 3]));
        assert_eq!(value, "日");
    }

    #[test]
    fn a_cancelled_composition_leaves_every_step_as_it_was() {
        let (mut history, mut value) = (History::default(), String::new());
        typed(&mut history, &mut value, "one two");
        history.undo(&mut value);
        let same = value.clone();
        compose(&mut history, &mut value, &same);
        assert_eq!(history.redo(&mut value), Some([7, 7]));
        assert_eq!(value, "one two");
    }

    #[test]
    fn a_paste_is_one_step_between_the_words_around_it() {
        let (mut history, mut value) = (History::default(), String::new());
        typed(&mut history, &mut value, "see");
        write(&mut history, &mut value, 3..3, " two\nlines ");
        typed(&mut history, &mut value, "ok");
        history.undo(&mut value);
        assert_eq!(value, "see two\nlines ");
        assert_eq!(history.undo(&mut value), Some([3, 3]));
        assert_eq!(value, "see");
        // Pasted over a selection, it gives back what was there.
        write(&mut history, &mut value, 0..3, "an address");
        assert_eq!(history.undo(&mut value), Some([0, 3]));
        assert_eq!(value, "see");
        assert_eq!(history.redo(&mut value), Some([10, 10]));
        assert_eq!(value, "an address");
    }

    #[test]
    fn a_letter_of_several_characters_is_one_letter_of_its_word() {
        let (mut history, mut value) = (History::default(), String::new());
        typed(&mut history, &mut value, "ok");
        for letter in ["👍🏽", "e", "\u{301}"] {
            let end = value.len();
            write(&mut history, &mut value, end..end, letter);
        }
        assert_eq!(value, "ok👍🏽e\u{301}");
        assert_eq!(history.undo(&mut value), Some([0, 0]));
        assert_eq!(history.redo(&mut value), Some([13, 13]));
        // Deleting begins at the end and takes them back together.
        write(&mut history, &mut value, 11..13, "");
        write(&mut history, &mut value, 10..11, "");
        write(&mut history, &mut value, 2..10, "");
        assert_eq!(value, "ok");
        history.undo(&mut value);
        assert_eq!(value, "ok👍🏽e\u{301}");
    }

    #[test]
    fn steps_of_another_text_change_nothing() {
        let (mut history, mut value) = (History::default(), String::new());
        typed(&mut history, &mut value, "note");
        let mut other = "я".to_owned();
        assert_eq!(history.undo(&mut other), None);
        assert_eq!(other, "я");
        assert_eq!(history.undo(&mut value), None);
    }

    #[test]
    fn a_field_remembers_only_so_many_steps() {
        let (mut history, mut value) = (History::default(), String::new());
        for _ in 0..STEPS + 5 {
            let end = value.len();
            write(&mut history, &mut value, end..end, "ab");
        }
        while history.undo(&mut value).is_some() {}
        assert_eq!(value.len(), 10);
    }
}
