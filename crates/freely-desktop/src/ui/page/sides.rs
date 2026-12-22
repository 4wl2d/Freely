//! Two lists to choose from beside each other, such as the microphone and
//! the audio of the meeting, under the line that says what both add up to.
use super::{explained, list, stack, Adaptive, INSET, PANEL_INSET, ROW_REACH};
use crate::page::{adaptive, Room};
use crate::theme::space;
use gpui::{div, prelude::*, px, rems, AnyElement, Div, ElementId};

/// A list and its name, which may hold the control for the whole list.
pub struct Named {
    pub name: AnyElement,
    pub rows: Div,
}

/// Two lists beside each other, or one under the other where a side has less
/// than `least` points at 100% text.
pub struct Sides {
    pub lists: [Named; 2],
    pub least: f32,
}

impl Sides {
    /// Every list under its name. They all scroll together.
    pub fn flow(self) -> Div {
        let least = self.least;
        across()
            .flex_wrap()
            .items_start()
            .children(self.lists.map(|list| {
                side(
                    least,
                    stack()
                        .gap(px(space::XXS))
                        .child(list.name)
                        .child(list.rows),
                )
            }))
    }

    fn apart(self) -> [Div; 2] {
        let least = self.least;
        let [one, other] = self.lists;
        [
            across()
                .child(side(least, stack().child(one.name)))
                .child(side(least, stack().child(other.name))),
            across()
                .items_start()
                .child(side(least, one.rows))
                .child(side(least, other.rows)),
        ]
    }
}

fn across() -> Div {
    div().flex().gap(px(space::L))
}

/// A column that shares a line with something else, `least` points wide or
/// more, but never wider than the line. With wrapped lines in it, it would be
/// measured one letter wide there and reserve hundreds of empty points, so it
/// stands in a plain block.
pub fn side(least: f32, column: Div) -> Div {
    div()
        .flex_1()
        .flex_basis(rems(least / 16.))
        .min_w_0()
        .child(column)
}

/// Whether two rows of a page, each `least` points wide at 100% text, stand
/// beside each other.
fn beside(room: Room, least: f32) -> bool {
    let rows = room.width * room.scale - 2. * (PANEL_INSET + INSET - ROW_REACH);
    rows >= 2. * least * room.scale + space::L
}

/// The two lists under a line that stays in sight, because it says what the
/// choices add up to. So do the names of the lists, for in a long one nothing
/// else says which side it is. A panel without the height for that, or with
/// one list under the other, scrolls them all, and so does one with a
/// `message` for the whole page.
pub fn list_under(
    id: impl Into<ElementId>,
    message: Option<Div>,
    line: Div,
    sides: Sides,
) -> Adaptive {
    let id = id.into();
    adaptive(move |room, _| {
        let page = stack().flex_1().min_h_0();
        if message.is_some() || room.tight() || !beside(room, sides.least) {
            let choices = super::rows().child(sides.flow());
            return page.child(list(
                id,
                stack()
                    .children(message)
                    .child(explained(line, choices, space::M)),
            ));
        }
        let [names, rows] = sides.apart();
        page.child(line.flex_none().px(px(INSET)).pb(px(space::M)))
            .child(
                div()
                    .flex_none()
                    .px(px(INSET))
                    .pb(px(space::XXS))
                    .child(super::rows().child(names)),
            )
            .child(list(id, super::rows().child(rows)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_lists_stand_beside_each_other_only_with_room_for_both() {
        let at = |width: f32, scale: f32| {
            let room = Room {
                width: width / scale,
                height: 520.,
                scale,
            };
            beside(room, 220.)
        };
        assert!(at(720., 1.));
        assert!(at(520., 1.));
        assert!(!at(470., 1.));
        // Large text needs more points for the same words.
        assert!(!at(720., 2.));
        assert!(at(960., 2.));
    }
}
