//! What is selected in the answer or the transcript. Only offsets live on the
//! panel: a selection must never retain private text across a replaced
//! answer, an evicted transcript row or the end of a meeting.
use std::ops::Range;
use uuid::Uuid;

#[derive(Clone, Debug)]
pub(in crate::windows_app) struct Selection {
    /// A button painted for one selection never copies another.
    pub(in crate::windows_app) id: Uuid,
    anchor: usize,
    head: usize,
    dragging: bool,
}

impl Selection {
    /// Begins where the pointer went down.
    pub(in crate::windows_app) fn at(offset: usize) -> Self {
        Self {
            id: Uuid::new_v4(),
            anchor: offset,
            head: offset,
            dragging: true,
        }
    }

    pub(in crate::windows_app) fn all(length: usize) -> Option<Self> {
        (length > 0).then(|| Self {
            id: Uuid::new_v4(),
            anchor: 0,
            head: length,
            dragging: false,
        })
    }

    /// Follows the pointer. Says whether anything changed.
    pub(in crate::windows_app) fn drag(&mut self, offset: usize) -> bool {
        let moved = self.dragging && self.head != offset;
        if moved {
            self.head = offset;
        }
        moved
    }

    /// Ends the drag. Says whether something is selected, or None when no
    /// drag was going on.
    pub(in crate::windows_app) fn finish(&mut self) -> Option<bool> {
        std::mem::take(&mut self.dragging).then(|| !self.range().is_empty())
    }

    /// Words that can be copied now.
    pub(in crate::windows_app) fn settled(&self) -> bool {
        !self.dragging && !self.range().is_empty()
    }

    pub(in crate::windows_app) fn range(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    /// Whether the selected words are still there: text may only have been
    /// added after them.
    pub(in crate::windows_app) fn survives(&self, before: &str, now: &str) -> bool {
        let end = self.range().end;
        before == now || (before.get(..end).is_some() && before.get(..end) == now.get(..end))
    }

    /// The selected part of a piece of text that starts at the byte `base` of
    /// the whole.
    pub(in crate::windows_app) fn fragment(&self, base: usize, text: &str) -> Option<Range<usize>> {
        let range = self.range();
        let local =
            range.start.saturating_sub(base)..range.end.saturating_sub(base).min(text.len());
        text.get(local.clone())
            .filter(|words| !words.is_empty())
            .map(|_| local)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selection(anchor: usize, head: usize) -> Selection {
        Selection {
            id: Uuid::new_v4(),
            anchor,
            head,
            dragging: false,
        }
    }

    #[test]
    fn reversed_drag_across_multibyte_fragments_uses_utf8_boundaries() {
        let selection = selection(11, 2);
        assert_eq!(selection.fragment(0, "абв"), Some(2..6));
        assert_eq!(selection.fragment(7, "где"), Some(0..4));
        assert_eq!(selection.fragment(19, "next"), None);
        assert_eq!(selection.fragment(8, "где"), None);
    }

    #[test]
    fn words_added_after_a_selection_keep_it_and_changed_ones_do_not() {
        let selected = selection(0, 5);
        assert!(selected.survives("Ready", "Ready to begin"));
        assert!(!selected.survives("Ready", "Replacement"));
        assert!(!selected.survives("Ready", "Rea"));
        // The end may not fall inside a letter of the new text.
        assert!(!selection(0, 1).survives("a", "я"));
    }

    #[test]
    fn a_press_without_a_drag_selects_nothing() {
        let mut pressed = Selection::at(4);
        assert!(!pressed.settled());
        assert_eq!(pressed.finish(), Some(false));
        let mut dragged = Selection::at(4);
        assert!(dragged.drag(9) && !dragged.drag(9));
        assert!(!dragged.settled());
        assert_eq!(dragged.finish(), Some(true));
        assert!(dragged.settled() && !dragged.drag(2));
        assert_eq!(dragged.finish(), None);
        assert!(Selection::all(0).is_none());
    }
}
