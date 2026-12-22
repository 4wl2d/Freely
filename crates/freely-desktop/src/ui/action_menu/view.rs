//! GPUI composition only. Keyboard, mouse and accessibility all use Menu::input.
use super::{Group, Input, Menu};
use crate::icons::{icon_sized, Icon};
use crate::kit::{self, BorderTint};
use crate::page::whole_lines::thumb;
use crate::theme::{radius, space, text, weight, Theme, Tone};
use gpui::{
    canvas, div, fill, linear_color_stop, linear_gradient, point, prelude::*, px, rems, rgb, size,
    App, Bounds, Corners, Div, FontWeight, MouseButton, Rgba, ScrollHandle, Window,
};

/// The most rows a tall window shows, in rems.
const TALLEST: f32 = 40.;
/// The least space between the sheet and the window's edge.
const SHEET_MARGIN: f32 = 12.;
/// A row's fill stands this far inside the sheet, and its icon this far
/// inside the fill. The search icon and the headings share that line.
pub(super) const ROW_MARGIN: f32 = 6.;
const ROW_PADDING: f32 = 10.;
/// A sheet narrower than this, in rems, has no room for the keys beside a
/// name, or for more than one word in the search row.
const NARROW: f32 = 14.;

impl<T: Copy> Menu<T> {
    pub fn render(
        &self,
        window: &Window,
        theme: Theme,
        send: impl Fn(Input, &mut Window, &mut App) + Clone + 'static,
    ) -> Div {
        self.render_with_rows(window, theme, send, |_, _, _, _| None)
    }

    /// An opaque sheet over the panel's scrim: a search row and the grouped
    /// commands. An unavailable command keeps its reason in its row, and
    /// Enter on one raises that reason to a warning. A command that loses
    /// something asks in its own row.
    pub fn render_with_rows(
        &self,
        window: &Window,
        theme: Theme,
        send: impl Fn(Input, &mut Window, &mut App) + Clone + 'static,
        mark: impl Fn(uuid::Uuid, usize, &'static str, bool) -> Option<gpui::AnyElement>,
    ) -> Div {
        self.render_with_marks(window, theme, send, mark, || None)
    }

    /// As [`Self::render_with_rows`], with an accessibility marker for the
    /// visible close control as well.
    pub fn render_with_marks(
        &self,
        window: &Window,
        theme: Theme,
        send: impl Fn(Input, &mut Window, &mut App) + Clone + 'static,
        mark: impl Fn(uuid::Uuid, usize, &'static str, bool) -> Option<gpui::AnyElement>,
        mark_close: impl FnOnce() -> Option<gpui::AnyElement>,
    ) -> Div {
        let p = theme.palette;
        let id = self.id;
        let viewport = window.viewport_size();
        let width = (window.rem_size() * 27.5).min(viewport.width - px(2. * SHEET_MARGIN));
        let narrow = width < window.rem_size() * NARROW;
        let tallest = (window.rem_size() * TALLEST).min(viewport.height - px(2. * SHEET_MARGIN));
        // A short list ends where its rows end, while the search row stays
        // where a full list has it.
        let top = (viewport.height - tallest) / 2.;
        let left = (viewport.width - width) / 2.;
        let close = send.clone();
        let dismiss = send.clone();
        let outline = if theme.contrast {
            p.outline_strong
        } else {
            p.outline
        };

        // The search row shows the typed query with a caret, or the
        // placeholder after the caret when nothing is typed yet.
        let caret = div()
            .flex_none()
            .w(px(2.))
            .h(rems(1.125))
            .rounded_full()
            .bg(rgb(p.accent));
        let query = if self.query.is_empty() {
            div()
                .flex()
                .items_center()
                .min_w_0()
                .flex_1()
                .child(caret)
                .child(
                    div()
                        .pl(px(space::XXS))
                        .truncate()
                        .text_color(rgb(p.muted))
                        .child(self.placeholder(narrow)),
                )
        } else {
            div()
                .flex()
                .items_center()
                .min_w_0()
                .flex_1()
                .child(
                    div()
                        .truncate()
                        .text_color(rgb(p.ink))
                        .child(self.query.clone()),
                )
                .child(caret)
        };
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(space::M + 2.))
            .pl(px(ROW_MARGIN + ROW_PADDING))
            .pr(px(space::L))
            .min_h(rems(2.875))
            .border_b_1()
            .border_tint(rgb(outline))
            .text_size(text::lead())
            .child(icon_sized(Icon::Search, rems(1.)).text_color(rgb(p.muted)))
            .child(query)
            .child(
                div()
                    .id("actions-dismiss")
                    .relative()
                    .flex_none()
                    .cursor_pointer()
                    .child(kit::keycap(theme, "esc"))
                    .tooltip(kit::tooltip(
                        theme,
                        self.label(("Close Actions", "Закрыть действия")),
                    ))
                    .on_click(move |_, window, cx| close(Input::Dismiss, window, cx))
                    .children(mark_close()),
            );

        let system = theme.system_colors;
        let rows = self.matches.iter().enumerate().map(|(position, &index)| {
            let row = &self.rows[index];
            let send = send.clone();
            let selected = position == self.selected;
            let enabled = row.action.is_some();
            // A row that asks whether to lose something wears the colour of
            // loss until it is answered.
            let verb = self.verb(index);
            let asking = verb.is_some();
            let destructive = asking || (row.group == Some(Group::End) && enabled);
            let ink = if enabled { p.ink } else { p.muted };
            // AI commands carry the sunrise, ending carries the warning
            // colour of loss; the rest stay quiet.
            let glyph_ink = if !enabled {
                p.disabled
            } else if destructive {
                p.danger
            } else if row.group == Some(Group::AI) {
                p.tone(Tone::Insight)
            } else if selected {
                p.accent
            } else {
                p.muted
            };
            let glyph = div()
                .flex_none()
                .size(rems(1.))
                .when_some(row.icon, |slot, glyph| {
                    slot.child(icon_sized(glyph, rems(1.)).text_color(rgb(glyph_ink)))
                });
            // What a command changes, or why it cannot run now, stands at
            // the end of the row and goes under the name without room.
            let refused = self.explained == Some(index);
            let aside = self.row_aside(index).map(|words| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(space::XS))
                    .max_w_full()
                    .text_size(text::caption())
                    .text_color(rgb(if refused {
                        p.tone(Tone::Warning)
                    } else {
                        p.muted
                    }))
                    .when(refused, |aside| {
                        aside.child(
                            icon_sized(Icon::Warning, rems(0.875))
                                .text_color(rgb(p.tone(Tone::Warning))),
                        )
                    })
                    .child(div().min_w_0().child(words))
            });
            let keys = row.shortcut.clone();
            let (under, beside) = if narrow { (keys, None) } else { (None, keys) };
            let item = div()
                .id(("action-row", index))
                .relative()
                .flex()
                .items_center()
                .gap(px(space::M + 2.))
                .min_h(kit::Size::Regular.height())
                .mx(px(ROW_MARGIN))
                .px(px(ROW_PADDING - 1.))
                .py(px(space::XS))
                .rounded(px(radius::CONTROL))
                .border_1()
                // System colours pair Highlight only with HighlightText, and
                // the row keeps WindowText, so a high-contrast hover draws
                // the Highlight outline on an opaque row instead of a fill.
                .when(system && !selected, |item| item.bg(rgb(p.card)))
                .border_color(gpui::transparent_black())
                .text_size(text::body())
                .text_color(rgb(ink))
                .cursor_pointer()
                .when(selected, |item| {
                    let (tone, edge) = if asking {
                        (Tone::Danger, p.danger_fill)
                    } else {
                        (Tone::Accent, p.accent_fill)
                    };
                    item.bg(theme.soft_fill(tone))
                        // The tint alone is too close to the sheet for high
                        // contrast.
                        .when(theme.contrast, |item| item.border_color(rgb(edge)))
                })
                .when(!selected, |item| {
                    let hover = p.control_hover;
                    let highlight = p.focus;
                    item.hover(move |style| {
                        if system {
                            style.border_color(rgb(highlight))
                        } else {
                            style.bg(rgb(hover))
                        }
                    })
                })
                .child(glyph)
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .justify_between()
                        .gap_x(px(space::L))
                        .child(
                            div()
                                .max_w_full()
                                .when(selected, |label| label.font_weight(weight::NAME))
                                .child(self.title(index)),
                        )
                        .children(aside)
                        .children(under.map(|keys| kit::keycap(theme, keys))),
                )
                .children(beside.map(|keys| kit::keycap(theme, keys)))
                .children(verb.map(|verb| {
                    // The whole row answers; this says what pressing it does.
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .h(rems(1.375))
                        .px(px(space::M))
                        .rounded(px(radius::SMALL + 2.))
                        .bg(theme.destructive_fill())
                        .text_size(text::caption())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.on_danger))
                        .child(verb)
                }))
                .children(mark(id, index, self.title(index), enabled))
                .on_click(move |event, window, cx| {
                    // The second half of a double-click is not an answer.
                    if event.click_count() < 2 {
                        send(Input::Click(id, index), window, cx);
                    }
                });
            div()
                .flex_none()
                .when(self.divider(position), |block| {
                    block.child(
                        div()
                            .px(px(ROW_MARGIN + ROW_PADDING))
                            .py(px(space::S))
                            .child(kit::divider(theme)),
                    )
                })
                .when_some(self.heading(position), |block, title| {
                    block.child(
                        kit::eyebrow(theme, title)
                            .px(px(ROW_MARGIN + ROW_PADDING))
                            .pt(px(if position == 0 { space::XS } else { space::L }))
                            .pb(px(space::XS)),
                    )
                })
                .child(item)
        });
        let list = div()
            .id("actions-list")
            .flex()
            .flex_col()
            .min_h_0()
            .py(px(ROW_MARGIN))
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .when(self.matches.is_empty(), |list| {
                let (found, suggestion) = self.nothing_found();
                list.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_none()
                        .gap(px(space::XXS))
                        .px(px(ROW_MARGIN + ROW_PADDING))
                        .py(px(space::M))
                        .text_size(text::body())
                        .child(kit::row_title(theme, found))
                        .child(kit::help(theme, suggestion)),
                )
            })
            .children(rows);

        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .bg(theme.scrim())
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                dismiss(Input::Dismiss, window, cx);
            })
            .child(
                kit::sheet(theme)
                    .absolute()
                    .left(left)
                    .top(top)
                    .w(width)
                    .max_h(tallest)
                    .overflow_hidden()
                    .text_color(rgb(p.ink))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(header)
                    .child(list)
                    .child(more_rows(theme, self.scroll.clone(), self.matches.len())),
            )
    }
}

/// Lets rows that go on under the foot of the sheet sink into it, so a cut
/// row reads as a list that scrolls. High contrast has no half tones: there a
/// row that the foot would cut is left out until it is scrolled into sight,
/// and a thumb says that there is more.
fn more_rows(theme: Theme, scroll: ScrollHandle, rows: usize) -> impl IntoElement {
    let solid = rgb(theme.sheet_foot());
    canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            // The list was laid out in this frame, so it knows its height.
            if !theme.contrast && scroll.max_offset().height + scroll.offset().y <= px(1.) {
                return;
            }
            let corner = px(radius::SHEET - 1.);
            let foot = if theme.contrast {
                let offset = scroll.offset().y;
                let cut = (0..rows)
                    .filter_map(|row| scroll.bounds_for_item(row))
                    .map(|row| (row.top() + offset, row.bottom() + offset))
                    .find(|(top, bottom)| *top < bounds.bottom() && *bottom > bounds.bottom());
                let list = scroll.bounds();
                let content = Bounds::new(
                    list.origin + point(px(0.), offset),
                    list.size + size(px(0.), scroll.max_offset().height),
                );
                let wide = rems(0.1875).to_pixels(window.rem_size());
                if let Some(thumb) = thumb(content, list, wide, true) {
                    // Between the outline of a row and that of the sheet.
                    let thumb = thumb + point(px(1.5), px(0.));
                    let ink = rgb(theme.palette.muted);
                    window.paint_quad(fill(thumb, ink).corner_radii(wide / 2.));
                }
                let Some((top, _)) = cut else { return };
                fill(
                    Bounds::from_corners(
                        point(bounds.left(), top),
                        point(bounds.right() - wide - px(6.), bounds.bottom()),
                    ),
                    solid,
                )
            } else {
                fill(
                    bounds,
                    linear_gradient(
                        180.,
                        linear_color_stop(Rgba { a: 0., ..solid }, 0.),
                        linear_color_stop(solid, 1.),
                    ),
                )
            };
            window.paint_quad(foot.corner_radii(Corners {
                bottom_left: corner,
                bottom_right: corner,
                ..Default::default()
            }));
        },
    )
    .absolute()
    .left_0()
    .right_0()
    .bottom_0()
    .h(px(space::XXL))
}
