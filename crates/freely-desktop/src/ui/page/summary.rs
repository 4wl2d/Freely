//! The rows that say what a meeting will use, one decision each. A row that
//! is fine is silent: only what waits or needs the person speaks up.
use super::{adaptive, hairline, theme, Adaptive, ROW_REACH};
use crate::icons::{icon_sized, Icon};
use crate::kit::{self, Mark};
use crate::theme::{space, text, Tone};
use gpui::{div, prelude::*, px, rems, rgb, AnyElement, Div, ElementId, SharedString, Stateful};

/// How a row stands.
#[derive(Clone, Debug, PartialEq)]
pub enum RowState {
    Fine,
    /// Freely is busy with it, with the share done when it is known.
    Working(String, Option<f32>),
    Trouble(Tone, String),
}

/// One line of the setup: what the meeting uses, in human words.
#[derive(Clone, Debug)]
pub struct SummaryRow {
    pub glyph: Icon,
    /// AI is connected, so its sun is up.
    pub lit: bool,
    pub title: &'static str,
    pub value: String,
    /// The value only says that there is nothing, so it steps back.
    pub empty: bool,
    /// Exact names and addresses, for the row's tooltip.
    pub hint: Option<String>,
    pub state: RowState,
}

impl SummaryRow {
    /// Fills `row`, the hit area that opens the row's choices. `marker` is
    /// what a screen reader announces when it appears on the row, and `fix`
    /// the one control that settles the row's problem without leaving the
    /// page.
    pub fn draw(
        &self,
        row: Stateful<Div>,
        marker: Option<AnyElement>,
        fix: Option<AnyElement>,
    ) -> Adaptive {
        let theme = theme();
        let p = theme.palette;
        let glyph = icon_sized(self.glyph, rems(1.125))
            .flex_none()
            .text_color(rgb(if self.lit { p.insight } else { p.muted }));
        // The names never change, so the eye goes to what does.
        let title = super::sentence(self.title);
        let words = match &self.state {
            RowState::Fine => super::paragraph(
                self.value.clone(),
                text::body(),
                rems(1.25),
                if self.empty { p.muted } else { p.ink },
            )
            .into_any_element(),
            RowState::Working(words, share) => {
                working(self.title, words.clone(), *share).into_any_element()
            }
            RowState::Trouble(tone, words) => {
                super::status(*tone, words.clone()).into_any_element()
            }
        };
        let words = super::stack()
            .relative()
            .min_w_0()
            .whitespace_normal()
            .children(marker)
            .child(words);
        let row = row.when_some(self.hint.clone(), |row, hint| {
            row.tooltip(kit::tooltip(theme, hint))
        });
        // What the button has to leave room for.
        let said = match &self.state {
            RowState::Fine => &self.value,
            RowState::Working(words, _) | RowState::Trouble(_, words) => words,
        };
        let said = fix.is_some().then(|| said.clone());
        adaptive(move |room, window| {
            let beside = said.is_none_or(|words| super::fix_fits_beside(&words, room, window));
            let label = div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(space::L))
                .child(glyph)
                .child(title);
            let row = if room.wide() {
                let row = row.child(label.w(rems(10.)));
                let fix = fix.map(super::whole);
                if beside {
                    row.child(words.flex_1()).children(fix)
                } else {
                    row.child(
                        super::stack()
                            .py(px(space::XS))
                            .flex_1()
                            .min_w_0()
                            .items_start()
                            .gap(px(space::S))
                            .child(words.w_full())
                            .children(fix),
                    )
                }
            } else {
                row.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .child(label)
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_start()
                                .gap(px(space::S))
                                .pl(rems(1.125))
                                .ml(px(space::L))
                                .child(words.w_full())
                                .children(fix.map(super::whole)),
                        ),
                )
            };
            // In a short panel all four rows still stand above the water, and
            // with large text three of them do.
            let row = match (room.tight(), room.wide()) {
                (false, _) => row.min_h(rems(3.25)),
                (true, true) => row.min_h(rems(3.)),
                (true, false) => row.min_h(rems(2.6875)).py(px(space::XXS)),
            };
            super::opens(row)
        })
    }

    pub fn spoken(&self) -> String {
        match &self.state {
            RowState::Fine => format!("{}: {}", self.title, self.value),
            RowState::Working(words, _) | RowState::Trouble(_, words) => {
                format!("{}: {words}", self.title)
            }
        }
    }

    /// The row needs the person, or a download has to finish first.
    pub fn unfinished(&self) -> bool {
        matches!(
            self.state,
            RowState::Trouble(..) | RowState::Working(_, Some(_))
        )
    }
}

/// Work in progress inside a row: a bar when the share is known.
fn working(id: &'static str, words: String, share: Option<f32>) -> Div {
    match share {
        None => super::working(id, words),
        Some(share) => div()
            .flex()
            .flex_col()
            .gap(px(space::XS))
            .max_w(rems(17.5))
            .child(super::sentence(words))
            .child(super::whole(kit::progress(theme(), share))),
    }
}

/// What happened, over the summary rows it is not about: in the tone's
/// colour, with its `controls` at the end or, in a small panel, under the
/// words. The last control is a small icon. The mark, the words and that icon
/// stand in line with those of the rows.
pub fn over_rows(
    tone: Tone,
    copy: impl Into<SharedString>,
    controls: impl IntoElement + 'static,
) -> Adaptive {
    let copy = copy.into();
    adaptive(move |room, _| {
        let indent = 18. * room.scale + space::L;
        let words = super::stack()
            .flex_1()
            .min_w(rems(9.))
            .ml(px(-indent))
            .line_height(rems(1.125))
            .child(super::lines(text::body(), move || {
                // The mark is 14 points wide and stands under one of 18.
                kit::status_line(theme(), tone, copy.clone())
                    .pl(rems(0.125))
                    .gap(px(indent - 16. * room.scale))
            }));
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(px(space::XL))
            .gap_y(px(space::S))
            .pl(px(indent))
            .child(words)
            .child(super::whole(
                div().ml(rems(-0.5625)).mr(rems(-0.3125)).child(controls),
            ))
    })
}

/// The hit area of a summary row, before its marker and its words.
pub fn row_area(id: impl Into<ElementId>, held: bool) -> Stateful<Div> {
    kit::choice_row(theme(), id, Mark::Disclosure, false, held).gap(px(space::L))
}

/// Summary rows on the open sky, parted by hairlines.
pub fn row_list(rows: impl IntoIterator<Item = Adaptive>) -> Div {
    let theme = theme();
    let mut list = super::rows();
    for (index, row) in rows.into_iter().enumerate() {
        // High contrast outlines each row instead.
        if index > 0 && !theme.contrast {
            list = list.child(hairline(theme).px(px(ROW_REACH)));
        }
        list = list.child(row);
    }
    list
}
