//! How a Settings page is built: a small heading over one card, and in the
//! card rows with hairlines between them. A row has its label at the left
//! with at most one short line of help, and its control at the right.
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, States};
use freely_desktop::page::{heading, stack, whole, Room, MARGIN};
use freely_desktop::theme::{radius, space, text, Theme, Tone};
use gpui::{div, prelude::*, px, rems, rgb, AnyElement, Div, SharedString, Stateful};

/// Points between the window's edge and the page.
pub(in crate::windows_app) const PAGE_MARGIN: f32 = space::XL + space::XS;
/// The width of the window's list of sections in rems. The short names stay
/// on one line in it; the title of the page carries the full one.
pub(in crate::windows_app) const LIST: f32 = 10.5;
/// The least width of the window, in points at 100% text, that shows the list
/// beside a page whose rows keep their controls at the right.
pub(in crate::windows_app) const BESIDE: f32 = 620.;
/// The greatest width of a page in rems. A longer row parts a label from its
/// control.
pub(in crate::windows_app) const COLUMN: f32 = 46.;

/// Points between a card's edge and the words of its rows.
const ROW_MARGIN: f32 = space::L + space::XXS;
/// Points between a card's edge and the fill of a row that can be pressed.
/// With it the fill's corners run parallel to the card's.
const ROW_INSET: f32 = radius::CARD - radius::CONTROL;

/// Points at 100% text between the margins of a row, at least: the page may
/// stand beside the window's list of sections.
pub(in crate::windows_app) fn width(room: Room) -> f32 {
    let list = if room.width < BESIDE { 0. } else { LIST * 16. };
    room.width.min(COLUMN * 16. + list)
        - list
        - (2. * (PAGE_MARGIN + ROW_MARGIN) + space::S) / room.scale
}

/// A small heading over one card whose rows are separated by hairlines.
pub(in crate::windows_app) struct Group {
    heading: Option<SharedString>,
    rows: Vec<AnyElement>,
}

pub(in crate::windows_app) fn group(heading: impl Into<SharedString>) -> Group {
    Group {
        heading: Some(heading.into()),
        rows: Vec::new(),
    }
}

/// A group that the title of its page already names.
pub(in crate::windows_app) fn untitled() -> Group {
    Group {
        heading: None,
        rows: Vec::new(),
    }
}

impl Group {
    pub(in crate::windows_app) fn row(mut self, row: impl IntoElement) -> Self {
        self.rows.push(row.into_any_element());
        self
    }

    pub(in crate::windows_app) fn row_when(self, row: Option<impl IntoElement>) -> Self {
        match row {
            Some(row) => self.row(row),
            None => self,
        }
    }

    pub(in crate::windows_app) fn build(self, theme: Theme) -> Div {
        // Without a row under it the top edge of the card is a heading alone.
        let edge = MARGIN + 1.;
        let mut card = kit::pane(theme)
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .child(
                div()
                    .absolute()
                    .top(px(-edge))
                    .child(heading(div().h(px(edge)))),
            );
        for (index, row) in self.rows.into_iter().enumerate() {
            if index > 0 {
                card = card.child(
                    div()
                        .flex_none()
                        .mx(px(ROW_MARGIN))
                        .child(kit::divider(theme)),
                );
            }
            card = card.child(whole(row));
        }
        stack()
            .flex_none()
            .gap(px(space::M))
            .children(self.heading.map(|name| heading(kit::heading(theme, name))))
            .child(card)
    }
}

/// One row of a group. What it stacks, such as a label with its control and
/// the note that explains a problem with it, belongs together.
pub(in crate::windows_app) fn row() -> Div {
    stack()
        .relative()
        .flex_none()
        .justify_center()
        .gap(px(space::M))
        .min_h(rems(2.75))
        .text_size(text::body())
        .px(px(ROW_MARGIN))
        .py(px(space::M + space::XXS))
}

/// The label and help of a row at the left, its control at the right. A
/// narrow window and large text put the control under the label.
pub(in crate::windows_app) fn labelled(label: Div, control: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_x(px(space::XL))
        .gap_y(px(space::M))
        .child(div().flex_1().min_w(rems(10.)).child(label))
        .child(fitting(control))
}

/// A control as wide as its words, in a line of its own or beside others.
/// Words that are longer than the whole line wrap inside it.
pub(in crate::windows_app) fn fitting(control: impl IntoElement) -> Div {
    div().flex_none().max_w_full().child(control)
}

/// A row with one control and nothing under it.
pub(in crate::windows_app) fn setting(
    theme: Theme,
    title: impl Into<SharedString>,
    detail: Option<impl Into<SharedString>>,
    control: impl IntoElement,
) -> Div {
    row().child(labelled(kit::row_text(theme, title, detail), control))
}

/// A row that is one switch: pressing anywhere on it changes the setting.
pub(in crate::windows_app) fn switch_row(
    theme: Theme,
    id: &'static str,
    title: impl Into<SharedString>,
    detail: Option<impl Into<SharedString>>,
    on: bool,
) -> Stateful<Div> {
    let p = theme.palette;
    let (hover, system) = (theme.row_hover_fill(), theme.system_colors);
    let resting = system.then(|| rgb(p.card));
    let focus = kit::focus_look(theme, resting, p.control_hover, p.ink);
    div()
        .id(id)
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(space::XL))
        .m(px(ROW_INSET))
        .min_h(rems(2.25))
        .text_size(text::body())
        .px(px(ROW_MARGIN - ROW_INSET))
        .py(px(space::S))
        .rounded(px(radius::CONTROL))
        .child(kit::row_text(theme, title, detail))
        .child(kit::switch_track(theme, on))
        .tab_index(0)
        .cursor_pointer()
        // System colours pair Highlight only with HighlightText, while the
        // words here keep WindowText: the pointer gets an outline there.
        .when(system, |row| {
            row.border_1()
                .bg(rgb(p.card))
                .border_color(gpui::transparent_black())
        })
        .hover(move |style| {
            if system {
                style.border_color(rgb(p.focus))
            } else {
                style.bg(hover)
            }
        })
        .focused(&focus)
}

/// A note about the switch above it, inside the same row.
pub(in crate::windows_app) fn switch_note(note: impl IntoElement) -> Div {
    div()
        .flex_none()
        .px(px(ROW_MARGIN))
        .pb(px(space::M + space::XXS))
        .child(note)
}

/// What a setting cannot promise. The mark says it matters; the words stay
/// calm enough to read as a paragraph.
pub(in crate::windows_app) fn caution(
    theme: Theme,
    tone: Tone,
    copy: impl Into<SharedString>,
) -> Div {
    div()
        .flex()
        .items_start()
        .gap(px(space::M))
        .child(
            icon_sized(
                if tone == Tone::Warning {
                    Icon::Warning
                } else {
                    Icon::Info
                },
                rems(0.875),
            )
            .flex_none()
            .mt(rems(0.1875))
            .text_color(rgb(if tone == Tone::Neutral {
                theme.palette.muted
            } else {
                theme.palette.tone(tone)
            })),
        )
        .child(kit::help(theme, copy).flex_1().min_w_0())
}

/// A short list under its own title, each line with the same mark.
pub(in crate::windows_app) fn list<const N: usize>(
    theme: Theme,
    title: &'static str,
    lines: [&'static str; N],
    glyph: Icon,
    color: u32,
) -> Div {
    row()
        .gap(px(space::S))
        .child(kit::row_title(theme, title))
        .children(lines.map(|line| {
            div()
                .flex()
                .items_start()
                .gap(px(space::M))
                .text_color(rgb(theme.palette.muted))
                .child(
                    icon_sized(glyph, rems(0.875))
                        .flex_none()
                        .mt(rems(0.1875))
                        .text_color(rgb(color)),
                )
                .child(div().flex_1().min_w_0().child(line))
        }))
}
