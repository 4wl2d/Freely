//! Keeps the first line of a new answer in sight on a page that is too low
//! for the tabs and the words. They scroll there as one, so the tabs would
//! have the room.
use freely_core::GenerationId;
use freely_desktop::page::text_lines::Lines;
use gpui::{px, App, Bounds, Pixels, Point, ScrollHandle, Window};
use std::cell::Cell;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Place {
    /// The answer has not been brought into sight yet.
    Due,
    /// Where the page was brought to. The person has not scrolled while it is
    /// still there.
    At(Pixels),
    /// A message over the answer is read first.
    Message,
}

#[derive(Clone, Default)]
pub(in crate::windows_app) struct Follow(Rc<Cell<Option<(GenerationId, Place)>>>);

impl Follow {
    /// Follows `answer` from the moment it is on such a page. `told` says that
    /// a message has just appeared over it.
    pub(in crate::windows_app) fn answer(&self, answer: Option<GenerationId>, told: bool) {
        self.0.set(answer.map(|answer| match self.0.get() {
            _ if told => (answer, Place::Message),
            Some((before, place)) if before == answer => (answer, place),
            _ => (answer, Place::Due),
        }));
    }

    /// Brings the answer into sight once more, for what became of it.
    pub(in crate::windows_app) fn again(&self) {
        self.0
            .set(self.0.get().map(|(answer, _)| (answer, Place::Due)));
    }

    /// The tabs have a place of their own again and no longer scroll with the
    /// words. A page that nobody scrolled since begins at its first line.
    pub(in crate::windows_app) fn leave(&self, scroll: &ScrollHandle) {
        let Some((_, Place::At(left))) = self.0.take() else {
            return;
        };
        if (left - scroll.offset().y).abs() < px(1.) {
            scroll.set_offset(Point::default());
        }
    }

    /// Watches the parts of the reading. The first of them stands `over` the
    /// words, if there is such a line: it shows who asked, where the page has
    /// `least` points left under it.
    pub(in crate::windows_app) fn keep(
        &self,
        lines: Lines,
        scroll: ScrollHandle,
        over: bool,
        least: Pixels,
    ) -> impl Fn(Vec<Bounds<Pixels>>, &mut Window, &mut App) + 'static {
        let follow = self.0.clone();
        move |parts, window, _| {
            let Some((answer, place)) = follow.get() else {
                return;
            };
            let now = scroll.offset().y;
            let stays = match place {
                Place::Due => false,
                Place::At(left) => (left - now).abs() >= px(1.),
                Place::Message => true,
            };
            let (Some(first), Some(words)) = (parts.first(), parts.get(usize::from(over))) else {
                return;
            };
            if stays {
                return;
            }
            let room = scroll.bounds().size.height - (words.top() - first.top());
            let top = if room >= least { first } else { words }.top();
            let next = lines.bring(&scroll, top);
            follow.set(Some((answer, Place::At(next))));
            if next != now {
                window.on_next_frame(|window, _| window.refresh());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_answer_is_due_once_and_waits_for_a_message() {
        let follow = Follow::default();
        let [first, second] = [(); 2].map(|_| GenerationId::new());
        follow.answer(Some(first), false);
        assert_eq!(follow.0.get(), Some((first, Place::Due)));
        // It was brought into sight, and stays where it is.
        follow.0.set(Some((first, Place::At(px(-40.)))));
        follow.answer(Some(first), false);
        assert_eq!(follow.0.get(), Some((first, Place::At(px(-40.)))));
        follow.answer(Some(first), true);
        follow.answer(Some(first), false);
        assert_eq!(follow.0.get(), Some((first, Place::Message)));
        // What became of it, and another answer, are news themselves.
        follow.again();
        assert_eq!(follow.0.get(), Some((first, Place::Due)));
        follow.0.set(Some((first, Place::Message)));
        follow.answer(Some(second), false);
        assert_eq!(follow.0.get(), Some((second, Place::Due)));
        // A page with room for both follows nothing.
        follow.answer(None, false);
        follow.again();
        assert_eq!(follow.0.get(), None);
    }

    #[test]
    fn a_page_with_room_again_begins_at_its_first_line_unless_it_was_scrolled() {
        let follow = Follow::default();
        let scroll = ScrollHandle::new();
        let at = |y: f32| Point::new(px(0.), px(y));
        for (now, then) in [(-40., 0.), (-90., -90.)] {
            follow
                .0
                .set(Some((GenerationId::new(), Place::At(px(-40.)))));
            scroll.set_offset(at(now));
            follow.leave(&scroll);
            assert_eq!(scroll.offset(), at(then));
        }
        // It is left once. What is read there later stays.
        scroll.set_offset(at(-40.));
        follow.leave(&scroll);
        assert_eq!(scroll.offset(), at(-40.));
    }
}
