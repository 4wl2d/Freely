//! The picture that would be sent, and the choice of a part of it.
use crate::windows_app::view::page::{self, Adaptive};
use crate::windows_app::view::sheet::{in_sight, Paint};
use crate::windows_app::view::Style;
use crate::windows_app::SetupWindow;
use freely_desktop::kit::{self, States};
use freely_desktop::theme::space;
use freely_platform_win::screen_capture::ScreenSize;
use gpui::{
    canvas, div, fill, img, point, prelude::*, px, quad, rgb, size, AnyElement, BorderStyle,
    Bounds, Context, Corners, Div, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    ObjectFit, Pixels, Point, RenderImage, ScrollHandle, Size, Stateful,
};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

/// Keyboard steps for the part, in pixels of the picture, and with Shift.
const STEP: u32 = 1;
const STEP_LARGE: u32 = 10;
/// Nothing smaller than this is worth sending, in pixels.
pub(super) const LEAST: u32 = 8;
/// The corners of a picture, in points.
const CORNER: f32 = 10.;

/// The least width, in points at 100% text, that has room for words beside a
/// picture.
const BESIDE: f32 = 330.;
/// The words get half of the page then, within these bounds.
const WORDS: (f32, f32) = (190., 224.);
/// A lower picture says too little.
const LOWEST: f32 = 72.;
/// The least height of a picture, in points at 100% text, that one row or
/// all of them fit beside. With less, they would end the page in the middle
/// of the picture.
const ROWS: (f32, f32) = (90., 170.);

/// Where a picture and the words about it stand.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Layout {
    /// The picture's size in points on screen.
    picture: [f32; 2],
    /// The width of the words when they stand beside the picture.
    words: Option<f32>,
}

/// Fits a picture of `aspect` and `natural` width into a page `width` wide
/// that shows `high` points at once.
fn layout(aspect: f32, natural: f32, width: f32, high: f32, scale: f32) -> Layout {
    let high = high.max(LOWEST * scale);
    let beside = width >= BESIDE * scale;
    let gap = space::XXL;
    let most = if beside {
        width - gap - (width / 2.).clamp(WORDS.0 * scale, WORDS.1 * scale)
    } else {
        width
    };
    let wide = most.min(high * aspect).min(natural).max(1.);
    Layout {
        picture: [wide, wide / aspect],
        words: beside.then_some(width - gap - wide),
    }
}

/// How many of the rows that lead further follow the words.
fn rows_beside(high: f32, scale: f32) -> usize {
    match high / scale {
        high if high < ROWS.0 => 0,
        high if high < ROWS.1 => 1,
        _ => usize::MAX,
    }
}

/// The picture and the words about it: beside each other, or the words under
/// the picture where the panel is narrow. `rows` lead further. In a low page
/// they stand under both, so that the whole picture and who gets it are the
/// first thing to see.
pub(super) fn with_words(
    [width, height]: [u32; 2],
    scroll: &ScrollHandle,
    picture: impl FnOnce(Size<Pixels>) -> AnyElement + 'static,
    words: Div,
    mut rows: Vec<Stateful<Div>>,
) -> Adaptive {
    let aspect = width as f32 / height.max(1) as f32;
    let scroll = scroll.clone();
    page::adaptive(move |room, window| {
        let (high, watch) = in_sight(&scroll, window);
        let inner = room.width * room.scale - 2. * (page::PANEL_INSET + page::INSET);
        let natural = width as f32 / window.scale_factor();
        let fit = layout(aspect, natural, inner, high, room.scale);
        let [wide, tall] = fit.picture;
        let picture = picture(size(px(wide), px(tall)));
        let under = rows.split_off(rows_beside(high, room.scale).min(rows.len()));
        // The rows get their width in points: a row that starts from no width
        // would keep the height of words that wrap at every letter.
        let group = |rows: Vec<Stateful<Div>>, width: f32| {
            let wide = px(width + 2. * page::ROW_REACH);
            (!rows.is_empty()).then(|| {
                page::rows()
                    .flex_none()
                    .gap(px(space::XXS))
                    .children(rows.into_iter().map(|row| row.w(wide)))
            })
        };
        let beside = group(rows, fit.words.unwrap_or(inner));
        let words = words.children(beside.map(|rows| rows.mt(px(space::XS))));
        let both = match fit.words {
            Some(words_width) => div()
                .flex()
                .items_start()
                .gap(px(space::XXL))
                .child(picture)
                .child(words.flex_none().w(px(words_width))),
            None => page::stack().gap(px(space::L)).child(picture).child(words),
        };
        page::stack()
            .relative()
            .gap(px(space::L))
            .child(watch)
            .child(both)
            .children(group(under, inner))
    })
}

fn frame(at: Size<Pixels>) -> Div {
    div()
        .relative()
        .flex_none()
        .w(at.width)
        .h(at.height)
        .rounded(px(CORNER))
}

/// The picture's edge. The page behind it may have the same colour.
fn edge(style: Style) -> Div {
    div()
        .absolute()
        .inset_0()
        .rounded(px(CORNER))
        .border_1()
        .border_color(rgb(style.theme.palette.outline))
}

fn image(picture: &Arc<RenderImage>) -> gpui::Img {
    img(Arc::clone(picture))
        .object_fit(ObjectFit::Fill)
        .size_full()
        .rounded(px(CORNER))
}

/// The picture as it would be sent.
pub(super) fn shown(
    picture: &Arc<RenderImage>,
    style: Style,
) -> impl FnOnce(Size<Pixels>) -> AnyElement + 'static {
    let picture = image(picture);
    move |at| {
        frame(at)
            .child(picture)
            .child(edge(style))
            .into_any_element()
    }
}

/// The place of a picture that is being taken or sent.
pub(super) fn awaited(style: Style) -> impl FnOnce(Size<Pixels>) -> AnyElement + 'static {
    move |at| {
        frame(at)
            .flex()
            .items_center()
            .justify_center()
            .bg(style.theme.control_fill())
            .child(kit::spinner(style.theme, "screen-pending"))
            .child(edge(style))
            .into_any_element()
    }
}

/// The part that is chosen when the page opens: the middle, half as wide and
/// high as the picture, so there is something to drag, move and resize.
pub(super) fn first_part(extent: ScreenSize) -> [u32; 4] {
    let edge = |all: u32| {
        let span = (all / 2).max(LEAST).min(all);
        ((all - span) / 2, span)
    };
    let (x, width) = edge(extent.width);
    let (y, height) = edge(extent.height);
    [x, y, width, height]
}

/// Moves a part inside its picture, or resizes it from its upper left corner.
fn moved(part: [u32; 4], extent: ScreenSize, delta: [i64; 2], resize: bool) -> [u32; 4] {
    let [x, y, width, height] = part;
    let mut origin = [x, y];
    let mut span = [width, height];
    for (axis, all) in [extent.width, extent.height].into_iter().enumerate() {
        let (value, least, most) = if resize {
            let most = all.saturating_sub(origin[axis]);
            (&mut span[axis], LEAST.min(most), most)
        } else {
            let most = all.saturating_sub(span[axis]);
            (&mut origin[axis], 0, most)
        };
        *value = (i64::from(*value) + delta[axis]).clamp(least.into(), most.into()) as u32;
    }
    [origin[0], origin[1], span[0], span[1]]
}

/// The source pixels between two points on the drawn picture, clamped to it.
fn dragged(
    picture: Bounds<Pixels>,
    extent: ScreenSize,
    start: Point<Pixels>,
    end: Point<Pixels>,
) -> Option<[u32; 4]> {
    if picture.size.width <= px(0.) || picture.size.height <= px(0.) {
        return None;
    }
    let source = |at: Point<Pixels>| {
        let share = |along: Pixels, all: Pixels, extent: u32| {
            ((along / all).clamp(0., 1.) * extent as f32).round() as u32
        };
        [
            share(at.x - picture.left(), picture.size.width, extent.width),
            share(at.y - picture.top(), picture.size.height, extent.height),
        ]
    };
    let ([ax, ay], [bx, by]) = (source(start), source(end));
    Some([ax.min(bx), ay.min(by), ax.abs_diff(bx), ay.abs_diff(by)])
}

/// The corners that a shade shares with its picture are as round.
fn corners(shade: Bounds<Pixels>, image: Bounds<Pixels>) -> Corners<Pixels> {
    let round = |shared: bool| px(if shared { CORNER } else { 0. });
    let (left, right) = (shade.left() == image.left(), shade.right() == image.right());
    let (top, bottom) = (shade.top() == image.top(), shade.bottom() == image.bottom());
    Corners {
        top_left: round(top && left),
        top_right: round(top && right),
        bottom_left: round(bottom && left),
        bottom_right: round(bottom && right),
    }
}

/// Moves an edge inside `[from, to]` onto the pixels of the screen, so that
/// two shades that meet at it leave no line between them.
fn on_a_pixel(edge: Pixels, [from, to]: [Pixels; 2], scale: f32) -> Pixels {
    let edge = px((f32::from(edge) * scale).round() / scale);
    match () {
        _ if edge - from < px(0.5 / scale) => from,
        _ if to - edge < px(0.5 / scale) => to,
        _ => edge,
    }
}

/// Dims what is not in the part and draws a line around it.
fn marks(
    part: Option<[u32; 4]>,
    extent: ScreenSize,
    painted: Rc<Cell<Option<Bounds<Pixels>>>>,
    style: Style,
) -> impl IntoElement {
    let theme = style.theme;
    canvas(
        move |bounds, _, _| painted.set(Some(bounds)),
        move |image, (), window, _| {
            let scrim = theme.scrim();
            let Some([x, y, width, height]) = part else {
                window.paint_quad(fill(image, scrim).corner_radii(px(CORNER)));
                return;
            };
            let across = |value: u32| image.size.width * (value as f32 / extent.width as f32);
            let down = |value: u32| image.size.height * (value as f32 / extent.height as f32);
            let part = Bounds::new(
                point(image.left() + across(x), image.top() + down(y)),
                size(across(width), down(height)),
            )
            .intersect(&image);
            let [across, down] = [[image.left(), image.right()], [image.top(), image.bottom()]];
            let scale = window.scale_factor();
            let corner = |at: Point<Pixels>| {
                point(
                    on_a_pixel(at.x, across, scale),
                    on_a_pixel(at.y, down, scale),
                )
            };
            let part = Bounds::from_corners(corner(part.origin), corner(part.bottom_right()));
            for shade in [
                Bounds::from_corners(image.origin, point(image.right(), part.top())),
                Bounds::from_corners(point(image.left(), part.bottom()), image.bottom_right()),
                Bounds::from_corners(
                    point(image.left(), part.top()),
                    point(part.left(), part.bottom()),
                ),
                Bounds::from_corners(
                    point(part.right(), part.top()),
                    point(image.right(), part.bottom()),
                ),
            ] {
                if shade.size.width > px(0.) && shade.size.height > px(0.) {
                    window.paint_quad(fill(shade, scrim).corner_radii(corners(shade, image)));
                }
            }
            let around = |bounds, corner, color| {
                quad(
                    bounds,
                    px(corner),
                    gpui::transparent_black(),
                    px(if corner > 0. { 4. } else { 2. }),
                    rgb(color),
                    BorderStyle::Solid,
                )
            };
            // Without a shade, the line needs a second colour to stand out
            // from any picture.
            if scrim.a == 0. {
                window.paint_quad(around(part.dilate(px(2.)), 0.01, theme.palette.canvas));
            }
            window.paint_quad(around(part, 0., theme.palette.accent_fill));
        },
    )
    .absolute()
    .inset_0()
    .size_full()
}

/// The picture with the part to send. It is dragged with the mouse, or moved
/// and resized with the arrow keys. The fields beside it say the same in
/// numbers, and so does its name, which begins with what it is.
pub(super) fn editor(
    picture: &Arc<RenderImage>,
    part: Option<[u32; 4]>,
    extent: ScreenSize,
    painted: &Rc<Cell<Option<Bounds<Pixels>>>>,
    name: String,
    Paint { style, frame, cx }: Paint,
) -> impl FnOnce(Size<Pixels>) -> AnyElement + 'static {
    let picture = image(picture);
    let marker = frame.map(|frame| frame.choice_marker(name, None));
    let marks = marks(part, extent, Rc::clone(painted), style);
    let theme = style.theme;
    let focus = kit::focus_look(theme, None, theme.palette.canvas, theme.palette.ink);
    let editor = div()
        .id("screen-region-canvas")
        .tab_index(0)
        .cursor_crosshair()
        .rounded(px(CORNER))
        .focused(&focus)
        .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
            let key = &event.keystroke;
            if key.modifiers.platform || key.modifiers.alt {
                return;
            }
            let step = i64::from(if key.modifiers.shift {
                STEP_LARGE
            } else {
                STEP
            });
            let delta = match key.key.as_str() {
                "left" => [-step, 0],
                "right" => [step, 0],
                "up" => [0, -step],
                "down" => [0, step],
                _ => return,
            };
            if view.actions.is_none() && view.settings_accepts_control(window) {
                view.nudge_screen_region(delta, key.modifiers.control, cx);
                window.prevent_default();
                cx.stop_propagation();
            }
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|view, event: &MouseDownEvent, window, cx| {
                if view.actions.is_none() && view.settings_accepts_control(window) {
                    view.drag_screen_region(event.position, true, cx);
                }
            }),
        )
        .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, _, cx| {
            if event.pressed_button == Some(MouseButton::Left) {
                view.drag_screen_region(event.position, false, cx);
            }
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|view, _, _, _| view.finish_screen_region_drag()),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(|view, _, _, _| view.finish_screen_region_drag()),
        );
    move |at| {
        editor
            .relative()
            .flex_none()
            .w(at.width)
            .h(at.height)
            .child(picture)
            .child(marks)
            .child(edge(style))
            .children(marker)
            .into_any_element()
    }
}

impl SetupWindow {
    fn finish_screen_region_drag(&mut self) {
        if let Some(live) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
        {
            live.view.region_drag.start = None;
        }
    }

    fn drag_screen_region(&mut self, position: Point<Pixels>, begin: bool, cx: &mut Context<Self>) {
        let Some(live) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
        else {
            return;
        };
        let drag = &mut live.view.region_drag;
        if begin {
            drag.start = Some(position);
        }
        let (Some(start), Some(bounds), Some(region)) = (
            drag.start,
            drag.preview.get(),
            live.screen_control.region.as_ref(),
        ) else {
            return;
        };
        if let Some(part) = dragged(bounds, region.extent, start, position) {
            region.set(part, cx);
            cx.notify();
        }
    }

    fn nudge_screen_region(&mut self, delta: [i64; 2], resize: bool, cx: &mut Context<Self>) {
        let Some(region) = self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.meeting.as_ref())
            .and_then(|live| live.screen_control.region.as_ref())
        else {
            return;
        };
        let Some(part) = region.part(cx) else {
            return;
        };
        region.set(moved(part, region.extent, delta, resize), cx);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXTENT: ScreenSize = ScreenSize {
        width: 1920,
        height: 1080,
    };

    #[test]
    fn shades_meet_on_a_pixel_and_keep_the_edges_of_the_picture() {
        let edge = |at: f32, scale| on_a_pixel(px(at), [px(10.3), px(90.7)], scale);
        assert_eq!(edge(40.4, 1.), px(40.));
        assert_eq!(edge(40.4, 2.), px(40.5));
        assert_eq!(edge(40.2, 1.25), px(40.));
        // A sliver beside the picture's own edge would lose its corners.
        assert_eq!(edge(10.3, 1.), px(10.3));
        assert_eq!(edge(90.7, 1.), px(90.7));
        assert_eq!(edge(90.7, 1.5), px(90.7));
    }

    #[test]
    fn dragging_on_the_picture_selects_its_pixels() {
        let picture = Bounds::new(point(px(10.), px(20.)), size(px(400.), px(225.)));
        let part = |from: [f32; 2], to: [f32; 2]| {
            let at = |[x, y]: [f32; 2]| point(px(x), px(y));
            dragged(picture, EXTENT, at(from), at(to)).unwrap()
        };
        assert_eq!(part([210., 132.5], [110., 20.]), [480, 0, 480, 540]);
        // Outside the picture it stops at the edges.
        assert_eq!(part([0., 0.], [500., 400.]), [0, 0, 1920, 1080]);
        let nothing = Bounds::new(point(px(0.), px(0.)), size(px(0.), px(9.)));
        let at = point(px(1.), px(1.));
        assert!(dragged(nothing, EXTENT, at, at).is_none());
    }

    #[test]
    fn the_part_stays_inside_the_picture() {
        let first = first_part(EXTENT);
        assert_eq!(first, [480, 270, 960, 540]);
        assert_eq!(moved(first, EXTENT, [-10, 0], false), [470, 270, 960, 540]);
        assert_eq!(moved(first, EXTENT, [5000, -5000], false)[..2], [960, 0]);
        assert_eq!(moved(first, EXTENT, [5000, 0], true), [480, 270, 1440, 540]);
        assert_eq!(moved(first, EXTENT, [-5000, 1], true)[2..], [LEAST, 541]);
        let tiny = ScreenSize {
            width: 5,
            height: 9,
        };
        assert_eq!(first_part(tiny), [0, 0, 5, 8]);
        assert_eq!(moved([0, 0, 5, 8], tiny, [-1, 1], true), [0, 0, 5, 9]);
    }

    #[test]
    fn a_picture_stands_beside_its_words_where_both_have_room() {
        let wide = layout(16. / 9., 1600., 600., 170., 1.);
        assert_eq!(wide.words, Some(600. - space::XXL - wide.picture[0]));
        assert!(wide.picture[1] <= 170.);
        let narrow = layout(16. / 9., 1600., 320., 170., 1.);
        assert_eq!(narrow.words, None);
        assert!(narrow.picture[0] <= 320.);
        // Large text needs more room beside the picture.
        assert_eq!(layout(16. / 9., 1600., 600., 170., 2.).words, None);
    }
}
