//! The picture that would be sent, and the choice of a part of it.
use super::{Preview, Region};
use crate::appearance::{theme, PANEL_INSET};
use crate::preparation::page::{self, Adaptive};
use crate::view::PanelView;
use freely_desktop::kit::{self, States};
use freely_desktop::theme::space;
use gpui::{
    canvas, div, fill, img, point, prelude::*, px, quad, rgb, size, AnyElement, App, BorderStyle,
    Bounds, Corners, CursorStyle, DispatchPhase, Div, HitboxBehavior, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, Pixels, Point, Size, Stateful,
    WeakEntity,
};
use std::sync::Arc;

/// Keyboard steps for the region: one point, or ten with Shift.
const REGION_STEP: i32 = 1;
pub(super) const REGION_STEP_LARGE: i32 = 10;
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
pub(super) struct Layout {
    /// The picture's size in points on screen.
    pub(super) picture: [f32; 2],
    /// The width of the words when they stand beside the picture.
    pub(super) words: Option<f32>,
}

/// Fits a picture of `aspect` and `natural` width into a page `width` wide
/// that shows `high` points at once.
pub(super) fn layout(aspect: f32, natural: f32, width: f32, high: f32, scale: f32) -> Layout {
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
pub(super) fn rows_beside(high: f32, scale: f32) -> usize {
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
    high: f32,
    picture: impl FnOnce(Size<Pixels>) -> AnyElement + 'static,
    words: Div,
    mut rows: Vec<Stateful<Div>>,
) -> Adaptive {
    let aspect = width as f32 / height.max(1) as f32;
    page::adaptive(move |room, _| {
        let inner = room.width * room.scale - 2. * (PANEL_INSET + page::INSET);
        let fit = layout(aspect, width as f32, inner, high, room.scale);
        let [wide, tall] = fit.picture;
        let picture = picture(size(px(wide), px(tall)));
        let under = rows.split_off(rows_beside(high, room.scale).min(rows.len()));
        let group =
            |rows: Vec<_>| (!rows.is_empty()).then(|| page::rows().flex_none().children(rows));
        let words = words.children(group(rows).map(|rows| rows.mt(px(space::XS))));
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
            .gap(px(space::L))
            .child(both)
            .children(group(under))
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
fn edge() -> Div {
    div()
        .absolute()
        .inset_0()
        .rounded(px(CORNER))
        .border_1()
        .border_color(rgb(theme().palette.outline))
}

fn picture(preview: &Preview) -> gpui::Img {
    img(Arc::clone(&preview.image))
        .object_fit(ObjectFit::Contain)
        .size_full()
        .rounded(px(CORNER))
}

/// The picture as it would be sent.
pub(super) fn shown(preview: &Preview) -> impl FnOnce(Size<Pixels>) -> AnyElement + 'static {
    let picture = picture(preview);
    move |at| frame(at).child(picture).child(edge()).into_any_element()
}

/// The place of a picture that is being taken.
pub(super) fn awaited(at: Size<Pixels>) -> AnyElement {
    frame(at)
        .flex()
        .items_center()
        .justify_center()
        .bg(theme().control_fill())
        .child(kit::spinner(theme(), "screen-context-pending"))
        .child(edge())
        .into_any_element()
}

pub(super) fn fitted_image(viewport: Bounds<Pixels>, width: u32, height: u32) -> Bounds<Pixels> {
    let aspect = width as f32 / height as f32;
    let width = viewport.size.width.min(viewport.size.height * aspect);
    let height = width / aspect;
    Bounds::new(
        point(
            viewport.origin.x + (viewport.size.width - width) / 2.0,
            viewport.origin.y + (viewport.size.height - height) / 2.0,
        ),
        size(width, height),
    )
}

pub(super) fn display_point(
    image: Bounds<Pixels>,
    cursor: Point<Pixels>,
    extent: [i32; 2],
) -> [i32; 2] {
    [
        (((cursor.x - image.origin.x) / image.size.width).clamp(0.0, 1.0) * extent[0] as f32)
            .round() as i32,
        (((cursor.y - image.origin.y) / image.size.height).clamp(0.0, 1.0) * extent[1] as f32)
            .round() as i32,
    ]
}

fn update_region(
    view: &WeakEntity<PanelView>,
    preview: &str,
    cx: &mut App,
    edit: impl FnOnce(&mut Region) -> bool,
) {
    let _ = view.update(cx, |view, cx| {
        if view.screen_picker.edit_region(preview, edit) {
            cx.notify();
            cx.stop_propagation();
        }
    });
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

/// The picture with the part to send. It is dragged with the mouse, or moved
/// and resized with the arrow keys.
pub(super) fn region_editor(
    preview: &Preview,
    region: &Region,
    view: WeakEntity<PanelView>,
) -> impl FnOnce(Size<Pixels>) -> AnyElement + 'static {
    let picture = picture(preview);
    let preview_id = preview.id.clone();
    let keyboard_id = preview.id.clone();
    let keyboard_view = view.clone();
    let [x, y, width, height] = region.rect();
    let extent = region.extent;
    let (image_width, image_height) = (preview.width, preview.height);
    let theme = theme();
    let scrim = theme.scrim();
    let accent = rgb(theme.palette.accent_fill);
    let canvas_color = rgb(theme.palette.canvas);
    // The picture may not fill its frame. Focus backs it with the solid
    // panel colour so the ring stays a ring beside the picture.
    let focus = kit::focus_look(theme, None, theme.palette.canvas, theme.palette.ink);
    let marks = canvas(
        move |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |bounds, hitbox, window, _| {
            let image = fitted_image(bounds, image_width, image_height);
            if image.size.width <= px(0.0) || image.size.height <= px(0.0) {
                return;
            }
            window.set_cursor_style(CursorStyle::Crosshair, &hitbox);
            let crop = Bounds::new(
                point(
                    image.origin.x + image.size.width * (x as f32 / extent[0] as f32),
                    image.origin.y + image.size.height * (y as f32 / extent[1] as f32),
                ),
                size(
                    image.size.width * (width as f32 / extent[0] as f32),
                    image.size.height * (height as f32 / extent[1] as f32),
                ),
            );
            // Dim everything outside the region: above, below, left, right.
            let (left, top) = (image.origin.x, image.origin.y);
            let (right, bottom) = (left + image.size.width, top + image.size.height);
            let crop_right = crop.origin.x + crop.size.width;
            let crop_bottom = crop.origin.y + crop.size.height;
            for shade in [
                Bounds::from_corners(point(left, top), point(right, crop.origin.y)),
                Bounds::from_corners(point(left, crop_bottom), point(right, bottom)),
                Bounds::from_corners(
                    point(left, crop.origin.y),
                    point(crop.origin.x, crop_bottom),
                ),
                Bounds::from_corners(point(crop_right, crop.origin.y), point(right, crop_bottom)),
            ] {
                if shade.size.width > px(0.) && shade.size.height > px(0.) {
                    window.paint_quad(fill(shade, scrim).corner_radii(corners(shade, image)));
                }
            }
            // Without a shade, the line needs a second colour to stand out
            // from any picture.
            if scrim.a == 0. {
                window.paint_quad(quad(
                    crop.dilate(px(2.)),
                    px(0.),
                    gpui::transparent_black(),
                    px(4.),
                    canvas_color,
                    BorderStyle::Solid,
                ));
            }
            window.paint_quad(quad(
                crop,
                px(0.),
                gpui::transparent_black(),
                px(2.),
                accent,
                BorderStyle::Solid,
            ));

            let down_view = view.clone();
            let down_id = preview_id.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble
                    && event.button == MouseButton::Left
                    && hitbox.is_hovered(window)
                    && image.contains(&event.position)
                {
                    let position = display_point(image, event.position, extent);
                    update_region(&down_view, &down_id, cx, |region| {
                        region.anchor = position;
                        region.edge = position;
                        region.dragging = true;
                        true
                    });
                }
            });
            let move_view = view.clone();
            let move_id = preview_id.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                if phase == DispatchPhase::Bubble && event.dragging() {
                    let position = display_point(image, event.position, extent);
                    update_region(&move_view, &move_id, cx, |region| {
                        if !region.dragging {
                            return false;
                        }
                        region.edge = position;
                        true
                    });
                }
            });
            window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                    let position = display_point(image, event.position, extent);
                    update_region(&view, &preview_id, cx, |region| {
                        if !region.dragging {
                            return false;
                        }
                        region.edge = position;
                        region.dragging = false;
                        true
                    });
                }
            });
        },
    )
    .absolute()
    .inset_0()
    .size_full();

    move |at| {
        frame(at)
            .id("screen-region-editor")
            .tab_index(0)
            .focused(&focus)
            .on_key_down(move |event: &KeyDownEvent, _, cx| {
                let key = &event.keystroke;
                if key.modifiers.platform || key.modifiers.control {
                    return;
                }
                // Arrows move the region; Option and the arrows resize it.
                let step = if key.modifiers.shift {
                    REGION_STEP_LARGE
                } else {
                    REGION_STEP
                };
                let delta = match key.key.as_str() {
                    "left" => [-step, 0],
                    "right" => [step, 0],
                    "up" => [0, -step],
                    "down" => [0, step],
                    _ => return,
                };
                update_region(&keyboard_view, &keyboard_id, cx, |region| {
                    region.move_or_resize(delta, key.modifiers.alt)
                });
            })
            .child(picture)
            .child(marks)
            .child(edge())
            .into_any_element()
    }
}
