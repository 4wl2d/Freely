//! GPUI composition only. Keyboard, mouse and accessibility all use Menu::input.
use super::{Group, Input, Menu};
use gpui::{div, prelude::*, px, rgb, rgba, App, Div, MouseButton, Window};

#[derive(Clone, Copy)]
pub struct Colors {
    pub panel: u32,
    pub ink: u32,
    pub muted: u32,
    pub accent: u32,
    pub danger: u32,
}

impl<T: Copy> Menu<T> {
    pub fn render(
        &self,
        window: &Window,
        colors: Colors,
        send: impl Fn(Input, &mut Window, &mut App) + Clone + 'static,
    ) -> Div {
        self.render_with_rows(window, colors, send, |_, _, _, _| None)
    }

    pub fn render_with_rows(
        &self,
        window: &Window,
        colors: Colors,
        send: impl Fn(Input, &mut Window, &mut App) + Clone + 'static,
        mark: impl Fn(uuid::Uuid, usize, &'static str, bool) -> Option<gpui::AnyElement>,
    ) -> Div {
        let id = self.id;
        let viewport = window.viewport_size();
        let width = (window.rem_size() * 21.25).min(viewport.width - px(24.));
        let height = (window.rem_size() * 29.).min(viewport.height - px(24.));
        let close = send.clone();
        let dismiss = send.clone();

        let header = div()
            .flex()
            .items_center()
            .px_3()
            .py_2()
            .flex_none()
            .border_b_1()
            .border_color(rgb(colors.muted))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(colors.accent))
                    .child(self.filter_text()),
            )
            .child(
                div()
                    .id("actions-dismiss")
                    .cursor_pointer()
                    .px_2()
                    .child("Esc")
                    .on_click(move |_, window, cx| close(Input::Dismiss, window, cx)),
            );

        let rows = self.matches.iter().enumerate().map(|(position, &index)| {
            let row = &self.rows[index];
            let send = send.clone();
            let selected = position == self.selected;
            let destructive = row.group == Some(Group::End);
            let accent = if destructive {
                colors.danger
            } else {
                colors.accent
            };
            let item = div()
                .id(("action-row", index))
                .relative()
                .rounded_md()
                .px_3()
                .py_1()
                .when(destructive, |item| item.text_color(rgb(colors.danger)))
                .when(selected, |item| {
                    item.bg(rgb(accent)).text_color(rgb(colors.panel))
                })
                .child(div().child(self.label(row.name)))
                .children(mark(id, index, self.label(row.name), row.action.is_some()))
                .when(row.action.is_none(), |item| {
                    item.child(
                        div()
                            .text_sm()
                            .when(!selected, |d| d.text_color(rgb(colors.muted)))
                            .child(self.label(row.reason)),
                    )
                })
                .when(row.action.is_some(), |item| {
                    item.cursor_pointer()
                        .when(!selected, |item| {
                            item.hover(move |style| style.bg(rgba((accent << 8) | 0x1c)))
                        })
                        .on_click(move |_, window, cx| send(Input::Click(id, index), window, cx))
                });
            div()
                .px_1()
                .when_some(self.heading(position), |block, title| {
                    block.child(
                        div()
                            .pt_2()
                            .pb_1()
                            .px_3()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(colors.muted))
                            .child(title),
                    )
                })
                .child(item)
        });
        let list = div()
            .id("actions-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .when(self.matches.is_empty(), |list| {
                list.child(div().p_3().child(self.selection_text()))
            })
            .children(rows);

        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .bg(rgba(0x00000044))
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                dismiss(Input::Dismiss, window, cx);
            })
            .child(
                div()
                    .absolute()
                    .right(px(12.))
                    .bottom(px(12.))
                    .w(width)
                    .h(height)
                    .flex()
                    .flex_col()
                    .rounded_lg()
                    .overflow_hidden()
                    .bg(rgb(colors.panel))
                    .text_color(rgb(colors.ink))
                    .border_1()
                    .border_color(rgb(colors.muted))
                    .shadow_lg()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(header)
                    .child(list),
            )
    }
}
