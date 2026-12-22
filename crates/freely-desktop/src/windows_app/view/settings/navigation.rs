//! The one navigation of the Settings window: a list beside the page, and
//! where the window has no room for both, one row over it.
use super::{page, Page};
use crate::windows_app::accessibility::{invoke_setup, Frame, Target};
use crate::windows_app::settings_window::rows::{BESIDE, COLUMN, LIST, PAGE_MARGIN};
use crate::windows_app::settings_window::{parts, Section};
use crate::windows_app::view::style::{faded, unavailable};
use crate::windows_app::view::Style;
use crate::windows_app::SetupWindow;
use freely_desktop::icons::icon_sized;
use freely_desktop::kit::{self, States};
use freely_desktop::page::{stack, words_width, Room, ROW_REACH};
use freely_desktop::theme::{radius, space, text, Theme, Tone};
use gpui::{div, prelude::*, px, rems, rgb, AnyElement, Context, Div, Stateful, Window};

/// Below this height the navigation scrolls away with the page.
const LOW: f32 = 300.;

/// The height of a tab's icon, in rems.
const TAB_ICON: f32 = 1.125;
const TAB_PADDING: f32 = space::S;
/// Room for the focus ring around a tab.
const TAB_ROW_PADDING: f32 = 3.;
/// The least width of a tab with its name under the icon, in rems.
const NAMED_TAB: f32 = 3.5;

/// How the navigation stands beside or over the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Shape {
    /// A list at the left of the page.
    Beside,
    /// One row over the page.
    Over,
    /// The same row, which scrolls away with the page.
    Within,
}

impl Shape {
    pub(super) fn of(room: Room) -> Self {
        if room.height < LOW {
            Self::Within
        } else if room.width < BESIDE {
            Self::Over
        } else {
            Self::Beside
        }
    }
}

/// The sections in every form the window may need. Only one is drawn.
pub(super) struct Navigation {
    list: Vec<AnyElement>,
    named: Vec<AnyElement>,
    icons: Vec<AnyElement>,
    names: Vec<&'static str>,
    outlined: bool,
}

impl Navigation {
    /// Without `available` the sections keep their place and take no press,
    /// while a dialog of Windows is open over the window.
    pub(super) fn new(
        selected: Section,
        available: bool,
        frame: Option<&Frame>,
        style: Style,
        cx: &Context<SetupWindow>,
    ) -> Self {
        let sections = || {
            Section::NAVIGATION
                .into_iter()
                .map(|section| (section, page(section, style), section == selected))
        };
        let pressed = |item: Stateful<Div>, section, page: &Page, selected| {
            let target = Target::from(section);
            let item = if available {
                parts::on_activate(item, cx, move |view, window, cx| {
                    invoke_setup(target, view, window, cx)
                })
            } else {
                item
            };
            // Read as a radio list, so Narrator says which page is open.
            parts::marked_radio(item, frame, target, page.title, selected).into_any_element()
        };
        Self {
            list: sections()
                .map(|(section, page, selected)| {
                    let item = row(style, &page, selected, available);
                    pressed(item, section, &page, selected)
                })
                .collect(),
            named: sections()
                .map(|(section, page, selected)| {
                    let item = tab(style, &page, selected, available, true);
                    pressed(item, section, &page, selected)
                })
                .collect(),
            icons: sections()
                .map(|(section, page, selected)| {
                    let item = tab(style, &page, selected, available, false);
                    pressed(item, section, &page, selected)
                })
                .collect(),
            names: sections().map(|(_, page, _)| page.short).collect(),
            outlined: style.theme.contrast,
        }
    }

    pub(super) fn beside(self) -> Stateful<Div> {
        div()
            .id("settings-sections")
            .flex()
            .flex_col()
            .flex_none()
            .w(rems(LIST))
            // The icons stand at the text edge of the page; a row's fill
            // reaches past them.
            .px(px(PAGE_MARGIN - ROW_REACH))
            .pt(px(space::XL))
            .pb(px(space::XL))
            // Rows with an outline of their own need more air.
            .gap(px(if self.outlined { space::S } else { space::XXS }))
            .overflow_y_scroll()
            .children(self.list)
    }

    /// The row, with the names while they all fit.
    pub(super) fn over(self, window: &mut Window) -> Div {
        let rem = f32::from(window.rem_size());
        let names: f32 = self
            .names
            .iter()
            .map(|name| {
                let words = words_width((*name).into(), text::caption(), window);
                (words + 2. * TAB_PADDING).max(NAMED_TAB * rem)
            })
            .sum();
        let gaps = space::XXS * (self.names.len() - 1) as f32 + 2. * TAB_ROW_PADDING;
        let room = f32::from(window.viewport_size().width) - 2. * (PAGE_MARGIN - TAB_ROW_PADDING);
        let tabs = if names + gaps <= room {
            self.named
        } else {
            self.icons
        };
        div()
            .flex()
            .flex_none()
            .gap(px(space::XXS))
            .p(px(TAB_ROW_PADDING))
            // The first icon stands at the text edge of the page.
            .mx(px(PAGE_MARGIN - TAB_ROW_PADDING - TAB_PADDING))
            .my(px(space::XS))
            .children(tabs)
    }
}

/// One section in the list.
fn row(style: Style, page: &Page, selected: bool, available: bool) -> Stateful<Div> {
    let theme = style.theme;
    let p = theme.palette;
    let tint = if selected { p.accent } else { p.muted };
    kit::choice_row(theme, page.id, kit::Mark::Disclosure, selected, !available)
        .px(px(ROW_REACH))
        .child(
            icon_sized(page.icon, rems(1.))
                .flex_none()
                .text_color(tinted(tint, theme, available)),
        )
        .child(
            div()
                .min_w_0()
                // A row that cannot fade as a whole gives its name a colour.
                .when(theme.fades(), |name| name.text_color(rgb(p.ink)))
                .when(selected, |name| {
                    name.font_weight(gpui::FontWeight::SEMIBOLD)
                })
                .child(page.short),
        )
}

/// A colour of a section, or its look while that cannot be opened.
fn tinted(color: u32, theme: Theme, available: bool) -> gpui::Rgba {
    rgb(if available {
        color
    } else {
        unavailable(color, theme)
    })
}

/// One section in the row over the page: its icon, and its name under it
/// where the names have room. An icon alone keeps its place, the title of
/// the page names it and a tooltip names the others.
fn tab(style: Style, page: &Page, selected: bool, available: bool, named: bool) -> Stateful<Div> {
    let theme = style.theme;
    let p = theme.palette;
    let system = theme.system_colors;
    let resting = if selected {
        Some(rgb(p.accent_soft))
    } else {
        system.then(|| rgb(p.canvas))
    };
    let focus = kit::focus_look(theme, resting, p.control_hover, p.ink);
    let hover = p.control_hover;
    let highlight = p.focus;
    let color = |color| tinted(color, theme, available);
    div()
        .id(page.id)
        .flex()
        .flex_none()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(space::XXS))
        .h(rems(if named { 3.125 } else { 2.25 }))
        .px(px(TAB_PADDING))
        .min_w(rems(if named { NAMED_TAB } else { 1.75 }))
        .rounded(px(radius::CONTROL))
        .text_size(text::caption())
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(color(if selected { p.ink } else { p.muted }))
        .child(
            icon_sized(page.icon, rems(TAB_ICON)).text_color(color(if selected {
                p.accent
            } else {
                p.muted
            })),
        )
        .when(named, |tab| {
            tab.child(div().whitespace_nowrap().child(page.short))
        })
        .when(!named, |tab| tab.tooltip(kit::tooltip(theme, page.title)))
        .when(theme.contrast, |tab| {
            tab.border_1().border_color(if selected {
                color(p.accent_fill)
            } else {
                gpui::transparent_black().into()
            })
        })
        .when(system && !selected, |tab| tab.bg(rgb(p.canvas)))
        .when(selected, |tab| {
            if available || theme.fades() {
                tab.bg(theme.soft_fill(Tone::Accent))
            } else {
                tab.bg(rgb(theme.faint(p.accent_soft)))
            }
        })
        .when(!available, |tab| {
            faded(tab.tab_stop(false).cursor_default(), theme)
        })
        .when(available, |tab| {
            tab.tab_index(0)
                .when(!selected, |tab| {
                    tab.cursor_pointer().hover(move |style| {
                        if system {
                            style.border_color(rgb(highlight))
                        } else {
                            style.bg(rgb(hover))
                        }
                    })
                })
                .focused(&focus)
        })
}

/// The page beside or under the navigation, as wide as its rows read well.
pub(super) fn column(content: Div) -> Div {
    stack()
        .w_full()
        .max_w(rems(COLUMN))
        .gap(px(PAGE_MARGIN))
        .child(content)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(width: f32, height: f32, scale: f32) -> Shape {
        Shape::of(Room {
            width: width / scale,
            height: height / scale,
            scale,
        })
    }

    #[test]
    fn the_list_stands_beside_the_page_only_where_both_have_room() {
        // The window as it opens, larger text in it, and the least window.
        assert_eq!(shape(720., 600., 1.), Shape::Beside);
        assert_eq!(shape(720., 600., 1.25), Shape::Over);
        assert_eq!(shape(1200., 800., 1.5), Shape::Beside);
        assert_eq!(shape(460., 340., 1.), Shape::Over);
        assert_eq!(shape(460., 340., 1.25), Shape::Within);
        assert_eq!(shape(720., 600., 2.25), Shape::Within);
    }
}
