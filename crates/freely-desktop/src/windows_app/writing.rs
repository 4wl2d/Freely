//! A place to write on a page: its name, what to write, how much still fits,
//! and a field that takes the height the page has left.
use super::text_field::TextField;
use super::view::page::{self, Adaptive, Room, PANEL_INSET};
use super::view::setup::parts::{Kind, Ui};
use freely_desktop::horizon;
use freely_desktop::text_room::TextRoom;
use freely_desktop::theme::{space, text, weight};
use gpui::{div, prelude::*, px, rems, rgb, AnyElement, Div, Entity, Pixels, SharedString};

/// What is left in a field. Words that did not go in are told, too.
pub(super) fn room_in(field: &TextField, limit: usize) -> TextRoom {
    match field.refused() {
        Some(over) => TextRoom::Refused(over),
        None => TextRoom::of(field.value(), limit),
    }
}

/// The height of a page's list under a headline of one line, on the screen
/// of the panel. `voices` stand on the waterline while a meeting runs.
pub(super) fn page_height(room: Room, voices: bool) -> Pixels {
    let [top, header, gap] = if room.low() {
        [space::S, 1.625, space::S]
    } else if room.tight() {
        [space::L, 1.625, space::S]
    } else {
        [PANEL_INSET, 2.125, space::L]
    };
    // The page ends a strip above the water, and its list a little earlier.
    let voices = if voices {
        horizon::clearance(room.scale)
    } else {
        0.
    };
    let water = space::L.max(voices) + horizon::footer_height(room.scale);
    let rest = top + header * 16. * room.scale + gap + water + space::XS + 1.;
    px((room.height * room.scale - rest).max(0.))
}

/// The field with its name.
pub(super) struct Writing<'a> {
    pub(super) id: &'static str,
    pub(super) label: &'static str,
    /// What to write in it.
    pub(super) hint: Option<&'static str>,
    pub(super) field: &'a Entity<TextField>,
    /// The most it keeps, in UTF-8 bytes.
    pub(super) limit: usize,
    /// How much of the page's free height it takes, beside other fields.
    pub(super) share: f32,
    /// The least height of the text, in lines.
    pub(super) least: f32,
    /// A control about the text, at the end of the line with its name.
    pub(super) end: Option<AnyElement>,
}

impl Ui<'_> {
    /// A name over a sheet to write on. The name leads into the sheet, and
    /// UI Automation reads after it what is written.
    pub(super) fn writing(&self, writing: Writing<'_>) -> Div {
        let Writing {
            id,
            label,
            hint,
            field,
            limit,
            share,
            least,
            end,
        } = writing;
        let p = self.style.theme.palette;
        let russian = self.style.russian();
        let input = field.read(self.cx);
        let room_left = room_in(input, limit);
        let over = !matches!(room_left, TextRoom::Plenty | TextRoom::Left(_));
        let (words, short) = (room_left.words(russian), room_left.short_words(russian));
        let (name, hint) = match input.value().trim() {
            "" => (label.to_owned(), hint),
            // It has said what to write.
            held => (format!("{label} · {held}"), None),
        };
        let title = self.wire(
            div()
                .id(id)
                .flex_none()
                .cursor_pointer()
                .child(page::row_title(label)),
            name,
            Kind::Button,
            self.to(field),
        );
        let said = words.clone();
        let line = page::adaptive(move |room, _| {
            let words = if room.narrow() { short } else { words };
            let line = div()
                .flex()
                .flex_none()
                .items_baseline()
                .gap(px(space::M))
                .child(title);
            let beside = |copy: SharedString, ink: u32| {
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(text::body())
                    .text_color(rgb(ink))
                    .child(copy)
            };
            match (words, hint) {
                (Some(words), _) => line.child(
                    beside(words.into(), if over { p.danger } else { p.muted })
                        .text_right()
                        .when(over, |words| words.font_weight(weight::NAME)),
                ),
                (None, Some(hint)) if room.wide() => {
                    line.child(beside(hint.into(), p.muted).truncate())
                }
                _ => line.child(div().flex_1()),
            }
            .children(end)
        });
        let sheet = page::stack()
            .flex_grow()
            .flex_shrink_0()
            .min_h(rems(least * 1.25 + 0.875))
            .text_size(text::body())
            .line_height(rems(1.25))
            .text_color(rgb(p.ink))
            .child(field.clone());
        let mut block = page::stack()
            .flex_shrink_0()
            .gap(px(space::S))
            .child(self.room_read(page::whole(line), said))
            .child(sheet);
        block.style().flex_grow = Some(share);
        block
    }

    /// Reads what still fits where it is drawn.
    fn room_read(&self, line: impl IntoElement, said: Option<String>) -> Div {
        page::stack()
            .relative()
            .child(line)
            .children(said.and_then(|said| self.says(&said)))
    }

    /// A page body that is as tall as the page, so its fields can grow. In
    /// the Settings window, which scrolls everything, it takes its own height.
    pub(super) fn filled(&self, in_settings: bool, body: Div) -> Adaptive {
        let voices = self.style.voices;
        page::adaptive(move |room, _| {
            body.when(!in_settings, |body| body.min_h(page_height(room, voices)))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_leaves_its_fields_the_height_between_the_headline_and_the_water() {
        let room = |height, scale| Room {
            width: 640.,
            height,
            scale,
        };
        let height = |height, scale| f32::from(page_height(room(height, scale), false));
        assert!((300. ..325.).contains(&height(460., 1.)));
        assert!(height(460., 1.) > height(400., 1.) - 60.);
        assert!(height(280., 1.) > 100.);
        assert_eq!(height(60., 1.), 0.);
        // The box ends over the voices of a running meeting.
        let over_voices = f32::from(page_height(room(460., 1.), true));
        assert!(over_voices < height(460., 1.) - 5.);
    }
}
