use super::{sharing_control as control, sharing_text, AccessibilityFrame, PanelView, Target};
use crate::appearance::colors;
use crate::preparation::text;
use freely_mac_host::protocol::{
    AnswerGenerationId, MeetingLanguage, ScreenContextAction, ScreenContextData,
    ScreenContextFailure, ScreenContextPreview, ScreenContextReply, ScreenContextRequest,
    ScreenContextRoute, ScreenContextSource, MAX_SCREEN_PREVIEW_PNG_BYTES,
};
use gpui::{
    canvas, div, img, outline, point, prelude::*, px, rgb, size, App, BorderStyle, Bounds, Context,
    DispatchPhase, Div, HitboxBehavior, Image, ImageFormat, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, Pixels, Point, RenderImage,
    ScrollHandle, WeakEntity, Window,
};
use objc2::AnyThread;
use objc2_foundation::{NSData, NSDataBase64DecodingOptions, NSString};
use std::sync::Arc;

#[derive(Clone, PartialEq)]
pub enum Action {
    Open,
    OpenForRetry(AnswerGenerationId),
    Refresh,
    RequestPermission,
    Preview(String),
    ChooseRegion(String),
    CancelRegion(String),
    PreviewRegion { preview: String, crop: [i32; 4] },
    SendOnce(String),
    RetryOnce(String),
    ReviewAutomatic(String),
    CancelAutomaticReview,
    EnableAutomatic(String),
    Close,
}

#[derive(Default)]
pub(crate) struct ScreenPicker {
    next_request: u64,
    picker: Option<Picker>,
    automatic: Option<Automatic>,
    pub(super) scroll: ScrollHandle,
}

struct Picker {
    route: ScreenContextRoute,
    retry: Option<AnswerGenerationId>,
    sources: Vec<ScreenContextSource>,
    pending: Option<Pending>,
    preview: Option<Preview>,
    region: Option<Region>,
    review_automatic: bool,
    error: Option<ScreenContextFailure>,
}

struct Automatic {
    route: ScreenContextRoute,
    disabling: Option<u64>,
}

struct Pending {
    request_id: u64,
    expected: Expected,
}

enum Expected {
    Sources,
    Permission,
    Preview {
        source: String,
        crop: Option<[i32; 4]>,
    },
    Sent,
    Automatic,
}

struct Preview {
    id: String,
    source: String,
    crop: Option<[i32; 4]>,
    width: u32,
    height: u32,
    image: Arc<RenderImage>,
}

struct Region {
    extent: [i32; 2],
    anchor: [i32; 2],
    edge: [i32; 2],
    dragging: bool,
}

impl Region {
    fn new([width, height]: [u32; 2]) -> Option<Self> {
        let extent = [i32::try_from(width).ok()?, i32::try_from(height).ok()?];
        if extent.iter().any(|&edge| edge < 8) {
            return None;
        }
        let anchor = extent.map(|edge| edge / 4);
        let edge = std::array::from_fn(|axis| {
            (anchor[axis] + (extent[axis] / 2).max(8)).min(extent[axis])
        });
        let anchor = std::array::from_fn(|axis| anchor[axis].min(edge[axis] - 8));
        Some(Self {
            extent,
            anchor,
            edge,
            dragging: false,
        })
    }

    fn rect(&self) -> [i32; 4] {
        [
            self.anchor[0].min(self.edge[0]),
            self.anchor[1].min(self.edge[1]),
            (self.anchor[0] - self.edge[0]).abs(),
            (self.anchor[1] - self.edge[1]).abs(),
        ]
    }

    fn accepted_crop(&self) -> Option<[i32; 4]> {
        let rect = self.rect();
        (!self.dragging && rect[2] >= 8 && rect[3] >= 8).then_some(rect)
    }

    fn move_or_resize(&mut self, delta: [i32; 2], resize: bool) -> bool {
        let Some([x, y, width, height]) = self.accepted_crop() else {
            return false;
        };
        let mut origin = [x, y];
        let mut span = [width, height];
        for axis in 0..2 {
            if resize {
                span[axis] = span[axis]
                    .saturating_add(delta[axis])
                    .clamp(8, self.extent[axis] - origin[axis]);
            } else {
                origin[axis] = origin[axis]
                    .saturating_add(delta[axis])
                    .clamp(0, self.extent[axis] - span[axis]);
            }
        }
        self.anchor = origin;
        self.edge = std::array::from_fn(|axis| origin[axis] + span[axis]);
        true
    }
}

impl Picker {
    fn take_expected(&mut self, reply: &ScreenContextReply) -> Option<Expected> {
        if self.route != reply.route || self.pending.as_ref()?.request_id != reply.request_id {
            return None;
        }
        self.pending.take().map(|pending| pending.expected)
    }

    fn clear_preview(&mut self, window: &mut Window) {
        self.region = None;
        self.review_automatic = false;
        if let Some(preview) = self.preview.take() {
            let _ = window.drop_image(preview.image);
        }
    }

    fn sources_available(&self) -> bool {
        !matches!(
            self.pending.as_ref().map(|pending| &pending.expected),
            Some(Expected::Sources | Expected::Permission | Expected::Sent | Expected::Automatic)
        )
    }

    fn can_send(&self, preview_id: &str) -> bool {
        self.pending.is_none()
            && self.region.is_none()
            && !self.review_automatic
            && self
                .preview
                .as_ref()
                .is_some_and(|preview| preview.id == preview_id)
    }
}

impl ScreenPicker {
    pub(crate) fn is_open(&self) -> bool {
        self.picker.is_some()
    }

    pub(crate) fn has_automatic(&self) -> bool {
        self.automatic.is_some()
    }

    pub(crate) fn is_disabling_automatic(&self) -> bool {
        self.automatic
            .as_ref()
            .is_some_and(|automatic| automatic.disabling.is_some())
    }

    pub(crate) fn blocks_questions(&self) -> bool {
        self.is_open() || self.is_disabling_automatic()
    }

    pub(crate) fn can_send_question(&self, preview_id: &str) -> bool {
        self.picker
            .as_ref()
            .is_some_and(|picker| picker.retry.is_none() && picker.can_send(preview_id))
    }

    pub(crate) fn update_route(
        &mut self,
        route: Option<&ScreenContextRoute>,
        window: &mut Window,
    ) -> Option<ScreenContextRequest> {
        if self
            .picker
            .as_ref()
            .is_some_and(|picker| Some(&picker.route) != route)
            || self
                .automatic
                .as_ref()
                .is_some_and(|automatic| Some(&automatic.route) != route)
        {
            let revoke = self.close(window);
            self.automatic = None;
            return revoke;
        }
        None
    }

    fn increment_request(&mut self) -> u64 {
        self.next_request = self.next_request.wrapping_add(1).max(1);
        self.next_request
    }

    pub(crate) fn close(&mut self, window: &mut Window) -> Option<ScreenContextRequest> {
        let (route, was_automatic) = if let Some(mut picker) = self.picker.take() {
            let was_automatic = self.automatic.is_some()
                || matches!(
                    picker.pending.as_ref().map(|pending| &pending.expected),
                    Some(Expected::Automatic)
                );
            picker.clear_preview(window);
            (picker.route, was_automatic)
        } else {
            (self.automatic.take()?.route, true)
        };
        self.scroll.set_offset(point(px(0.0), px(0.0)));
        let request_id = self.increment_request();
        if was_automatic {
            self.automatic = Some(Automatic {
                route: route.clone(),
                disabling: Some(request_id),
            });
        }
        Some(ScreenContextRequest {
            request_id,
            route,
            action: ScreenContextAction::Revoke,
        })
    }

    pub(crate) fn close_picker(&mut self, window: &mut Window) -> Option<ScreenContextRequest> {
        if self.picker.is_some() {
            self.close(window)
        } else {
            None
        }
    }

    fn request(
        &mut self,
        action: ScreenContextAction,
        expected: Expected,
    ) -> Option<ScreenContextRequest> {
        let request_id = self.increment_request();
        let picker = self.picker.as_mut()?;
        picker.pending = Some(Pending {
            request_id,
            expected,
        });
        picker.error = None;
        Some(ScreenContextRequest {
            request_id,
            route: picker.route.clone(),
            action,
        })
    }

    pub(crate) fn action(
        &mut self,
        action: Action,
        route: Option<&ScreenContextRoute>,
        question: Option<String>,
        window: &mut Window,
    ) -> Option<ScreenContextRequest> {
        if matches!(action, Action::Close) {
            return self.close(window);
        }
        let route = route?;
        let retry = match &action {
            Action::Open if self.automatic.is_none() => Some(None),
            Action::OpenForRetry(generation)
                if self.automatic.as_ref().is_none_or(|automatic| {
                    &automatic.route == route && automatic.disabling.is_none()
                }) =>
            {
                Some(Some(*generation))
            }
            _ => None,
        };
        if let Some(retry) = retry.filter(|_| self.picker.is_none()) {
            self.picker = Some(Picker {
                route: route.clone(),
                retry,
                sources: Vec::new(),
                pending: None,
                preview: None,
                region: None,
                review_automatic: false,
                error: None,
            });
            return self.request(ScreenContextAction::List, Expected::Sources);
        }

        let picker = self
            .picker
            .as_mut()
            .filter(|picker| &picker.route == route)?;
        match action {
            Action::Refresh if picker.pending.is_none() && picker.preview.is_none() => {
                picker.sources.clear();
                self.request(ScreenContextAction::List, Expected::Sources)
            }
            Action::RequestPermission
                if picker.pending.is_none()
                    && picker.error == Some(ScreenContextFailure::PermissionRequired) =>
            {
                self.request(ScreenContextAction::RequestPermission, Expected::Permission)
            }
            Action::Preview(source_id)
                if picker.sources.iter().any(|source| source.id == source_id)
                    && picker.sources_available() =>
            {
                picker.clear_preview(window);
                self.scroll.set_offset(point(px(0.0), px(0.0)));
                self.request(
                    ScreenContextAction::Preview {
                        source_id: source_id.clone(),
                        display_crop: None,
                    },
                    Expected::Preview {
                        source: source_id,
                        crop: None,
                    },
                )
            }
            Action::ChooseRegion(id) if picker.pending.is_none() => {
                let preview = picker
                    .preview
                    .as_ref()
                    .filter(|preview| preview.id == id && preview.crop.is_none())?;
                let source = picker
                    .sources
                    .iter()
                    .find(|source| source.id == preview.source && source.is_display)?;
                let region = Region::new(source.display_size_points?)?;
                picker.region = Some(region);
                picker.review_automatic = false;
                picker.error = None;
                None
            }
            Action::CancelRegion(id)
                if picker
                    .preview
                    .as_ref()
                    .is_some_and(|preview| preview.id == id) =>
            {
                picker.region = None;
                None
            }
            Action::PreviewRegion { preview, crop }
                if picker.pending.is_none()
                    && picker.region.as_ref().and_then(Region::accepted_crop) == Some(crop) =>
            {
                let source = picker
                    .preview
                    .as_ref()
                    .filter(|current| current.id == preview && current.crop.is_none())?
                    .source
                    .clone();
                picker.clear_preview(window);
                self.scroll.set_offset(point(px(0.0), px(0.0)));
                self.request(
                    ScreenContextAction::Preview {
                        source_id: source.clone(),
                        display_crop: Some(crop),
                    },
                    Expected::Preview {
                        source,
                        crop: Some(crop),
                    },
                )
            }
            Action::SendOnce(preview_id)
                if picker.retry.is_none() && picker.can_send(&preview_id) =>
            {
                let Some(question) = question.filter(|question| !question.trim().is_empty()) else {
                    picker.error = Some(ScreenContextFailure::EmptyQuestion);
                    return None;
                };
                picker.clear_preview(window);
                self.request(
                    ScreenContextAction::SendOnce {
                        preview_id,
                        question,
                    },
                    Expected::Sent,
                )
            }
            Action::RetryOnce(preview_id) if picker.can_send(&preview_id) => {
                let generation = picker.retry?;
                picker.clear_preview(window);
                self.request(
                    ScreenContextAction::RetryOnce {
                        preview_id,
                        generation,
                    },
                    Expected::Sent,
                )
            }
            Action::ReviewAutomatic(id)
                if picker.retry.is_none()
                    && picker.region.is_none()
                    && picker.pending.is_none()
                    && picker
                        .preview
                        .as_ref()
                        .is_some_and(|preview| preview.id == id) =>
            {
                picker.review_automatic = true;
                picker.error = None;
                None
            }
            Action::CancelAutomaticReview => {
                picker.review_automatic = false;
                None
            }
            Action::EnableAutomatic(preview_id)
                if picker.retry.is_none()
                    && picker.review_automatic
                    && picker.region.is_none()
                    && picker.pending.is_none()
                    && picker
                        .preview
                        .as_ref()
                        .is_some_and(|preview| preview.id == preview_id) =>
            {
                picker.clear_preview(window);
                self.request(
                    ScreenContextAction::EnableAutomatic { preview_id },
                    Expected::Automatic,
                )
            }
            _ => None,
        }
    }

    pub(crate) fn received(
        &mut self,
        reply: ScreenContextReply,
        route: Option<&ScreenContextRoute>,
        window: &mut Window,
        cx: &App,
    ) -> Option<ScreenContextRequest> {
        if Some(&reply.route) != route {
            return None;
        }
        if reply.request_id == 0 {
            let error = match reply.result {
                Err(error) => error,
                Ok(ScreenContextData::Revoked) => ScreenContextFailure::Stale,
                _ => return None,
            };
            if self
                .automatic
                .as_ref()
                .is_some_and(|automatic| automatic.route == reply.route)
            {
                self.automatic = None;
            }
            let picker = self
                .picker
                .as_mut()
                .filter(|picker| picker.route == reply.route)?;
            if matches!(
                picker.pending.as_ref().map(|pending| &pending.expected),
                Some(Expected::Automatic)
            ) {
                // Host may deliver an invalidation before a buffered enable acknowledgement.
                // Revoke the route and drop the pending request before that acknowledgement arrives.
                return self.close(window);
            }
            picker.clear_preview(window);
            if picker.pending.is_none() {
                picker.sources.clear();
                picker.error = Some(error);
            }
            return None;
        }
        if self.automatic.as_ref().is_some_and(|automatic| {
            automatic.route == reply.route && automatic.disabling == Some(reply.request_id)
        }) {
            if matches!(reply.result, Ok(ScreenContextData::Revoked)) {
                self.automatic = None;
            }
            return None;
        }
        let picker = self.picker.as_mut()?;
        let expected = picker.take_expected(&reply)?;
        picker.error = None;
        match (expected, reply.result) {
            (_, Err(error)) => picker.error = Some(error),
            (Expected::Sources, Ok(ScreenContextData::Sources(sources))) => {
                if picker.retry.is_some() {
                    // A new list revokes the previous native screen approval.
                    self.automatic = None;
                }
                picker.sources = sources;
            }
            (Expected::Permission, Ok(ScreenContextData::PermissionGranted)) => {
                picker.sources.clear();
                return self.request(ScreenContextAction::List, Expected::Sources);
            }
            (Expected::Preview { source, crop }, Ok(ScreenContextData::Preview(preview))) => {
                let decoded = if preview.source_id == source {
                    decode_preview(preview, crop, cx)
                } else {
                    Err(ScreenContextFailure::Stale)
                };
                match decoded {
                    Ok(preview) => picker.preview = Some(preview),
                    Err(error) => {
                        picker.error = Some(error);
                        let route = picker.route.clone();
                        return Some(ScreenContextRequest {
                            request_id: self.increment_request(),
                            route,
                            action: ScreenContextAction::Revoke,
                        });
                    }
                }
            }
            (Expected::Sent, Ok(ScreenContextData::Sent)) => {
                self.picker = None;
                self.scroll.set_offset(point(px(0.0), px(0.0)));
            }
            (Expected::Automatic, Ok(ScreenContextData::AutomaticEnabled)) => {
                self.picker = None;
                self.automatic = Some(Automatic {
                    route: reply.route,
                    disabling: None,
                });
                self.scroll.set_offset(point(px(0.0), px(0.0)));
            }
            _ => picker.error = Some(ScreenContextFailure::Stale),
        }
        None
    }

    fn edit_region(&mut self, preview_id: &str, edit: impl FnOnce(&mut Region) -> bool) -> bool {
        let Some(picker) = self.picker.as_mut().filter(|picker| {
            picker
                .preview
                .as_ref()
                .is_some_and(|preview| preview.id == preview_id)
        }) else {
            return false;
        };
        picker.region.as_mut().is_some_and(edit)
    }
}

fn decode_preview(
    preview: ScreenContextPreview,
    crop: Option<[i32; 4]>,
    cx: &App,
) -> Result<Preview, ScreenContextFailure> {
    if preview.png_base64.len() > MAX_SCREEN_PREVIEW_PNG_BYTES.div_ceil(3) * 4 {
        return Err(ScreenContextFailure::PreviewTooLarge);
    }
    let data = NSData::initWithBase64EncodedString_options(
        NSData::alloc(),
        &NSString::from_str(&preview.png_base64),
        NSDataBase64DecodingOptions::empty(),
    )
    .ok_or(ScreenContextFailure::Unavailable)?;
    if data.len() > MAX_SCREEN_PREVIEW_PNG_BYTES {
        return Err(ScreenContextFailure::PreviewTooLarge);
    }
    let png = data.to_vec();
    check_png_header(&png, preview.width, preview.height)?;
    let image = Image::from_bytes(ImageFormat::Png, png)
        .to_image_data(cx.svg_renderer())
        .map_err(|_| ScreenContextFailure::Unavailable)?;
    Ok(Preview {
        id: preview.preview_id,
        source: preview.source_id,
        crop,
        width: preview.width,
        height: preview.height,
        image,
    })
}

fn check_png_header(png: &[u8], width: u32, height: u32) -> Result<(), ScreenContextFailure> {
    const PNG_IHDR: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR";
    const MAX_PREVIEW_EDGE: u32 = 2048;
    let header = png.get(..25).ok_or(ScreenContextFailure::Unavailable)?;
    if !header.starts_with(PNG_IHDR)
        || header[16..20] != width.to_be_bytes()
        || header[20..24] != height.to_be_bytes()
        || width == 0
        || height == 0
    {
        return Err(ScreenContextFailure::Unavailable);
    }
    if width > MAX_PREVIEW_EDGE || height > MAX_PREVIEW_EDGE || header[24] > 8 {
        return Err(ScreenContextFailure::PreviewTooLarge);
    }
    Ok(())
}

fn fitted_image(viewport: Bounds<Pixels>, width: u32, height: u32) -> Bounds<Pixels> {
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

fn display_point(image: Bounds<Pixels>, cursor: Point<Pixels>, extent: [i32; 2]) -> [i32; 2] {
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

fn region_editor(preview: &Preview, region: &Region, cx: &Context<PanelView>) -> impl IntoElement {
    let view = cx.entity().downgrade();
    let preview_id = preview.id.clone();
    let keyboard_id = preview.id.clone();
    let [x, y, width, height] = region.rect();
    let extent = region.extent;
    let (image_width, image_height) = (preview.width, preview.height);

    div()
        .id("screen-region-editor")
        .relative()
        .flex_none()
        .w_full()
        .h(px(192.0))
        .tab_index(0)
        .focus(|style| style.shadow(colors().focus_ring()))
        .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
            let key = &event.keystroke;
            if key.modifiers.platform || key.modifiers.alt || key.modifiers.control {
                return;
            }
            let delta = match key.key.as_str() {
                "left" => [-1, 0],
                "right" => [1, 0],
                "up" => [0, -1],
                "down" => [0, 1],
                _ => return,
            };
            if view.screen_picker.edit_region(&keyboard_id, |region| {
                region.move_or_resize(delta, key.modifiers.shift)
            }) {
                cx.stop_propagation();
                cx.notify();
            }
        }))
        .child(
            img(Arc::clone(&preview.image))
                .object_fit(ObjectFit::Contain)
                .size_full(),
        )
        .child(
            canvas(
                move |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                move |bounds, hitbox, window, _| {
                    let image = fitted_image(bounds, image_width, image_height);
                    if image.size.width <= px(0.0) || image.size.height <= px(0.0) {
                        return;
                    }
                    window.paint_quad(outline(
                        Bounds::new(
                            point(
                                image.origin.x + image.size.width * (x as f32 / extent[0] as f32),
                                image.origin.y + image.size.height * (y as f32 / extent[1] as f32),
                            ),
                            size(
                                image.size.width * (width as f32 / extent[0] as f32),
                                image.size.height * (height as f32 / extent[1] as f32),
                            ),
                        ),
                        rgb(0x799fff),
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
            .top_0()
            .left_0()
            .size_full(),
        )
}

pub(super) fn render(
    state: &ScreenPicker,
    language: MeetingLanguage,
    accessibility: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Div {
    let content = div().flex().flex_col().gap_2();
    let Some(picker) = &state.picker else {
        return content;
    };
    let tr = |english, russian| text(language, english, russian);
    let pending = picker.pending.as_ref().map(|pending| &pending.expected);
    let source_actions =
        picker.sources_available() && picker.region.is_none() && !picker.review_automatic;
    content
        .child(
            div()
                .text_sm()
                .text_color(rgb(colors().muted))
                .child(tr("Recipient of the image", "Получатель кадра")),
        )
        .child(sharing_text(
            accessibility,
            Target::ScreenRecipient,
            tr("Recipient of the image", "Получатель кадра"),
            format!("{} · {}", picker.route.provider, picker.route.model),
        ))
        .child(if picker.retry.is_some() {
            tr(
                "Review a new frame to retry the original question.",
                "Проверьте новый кадр для повтора исходного вопроса.",
            )
        } else {
            tr(
                "Review the frame, write your question, then choose Send once.",
                "Проверьте кадр, введите вопрос и нажмите «Отправить один кадр».",
            )
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .when(pending.is_none() && picker.preview.is_none(), |actions| {
                    actions.child(control(
                        cx,
                        accessibility,
                        "screen-refresh",
                        tr("Refresh sources", "Обновить источники"),
                        false,
                        Action::Refresh,
                    ))
                })
                .when(
                    picker.error == Some(ScreenContextFailure::PermissionRequired)
                        && pending.is_none(),
                    |actions| {
                        actions.child(control(
                            cx,
                            accessibility,
                            "screen-permission",
                            tr("Request screen access", "Запросить доступ к экрану"),
                            false,
                            Action::RequestPermission,
                        ))
                    },
                )
                .child(control(
                    cx,
                    accessibility,
                    "screen-close",
                    tr("Close and revoke", "Закрыть и отозвать"),
                    false,
                    Action::Close,
                )),
        )
        .when_some(pending, |content, pending| {
            let message = match pending {
                Expected::Sources => tr("Looking for sources…", "Ищем источники…"),
                Expected::Permission => tr("Waiting for screen access…", "Ожидаем разрешение…"),
                Expected::Preview { .. } => tr("Preparing preview…", "Готовим предпросмотр…"),
                Expected::Sent => tr("Sending one frame…", "Отправляем один кадр…"),
                Expected::Automatic => tr("Enabling automatic screen context…", "Включаем автоматический контекст экрана…"),
            };
            content.child(sharing_text(accessibility, Target::ScreenNotice,
                tr("Screen context", "Контекст экрана"), message.to_owned()))
        })
        .when_some(picker.error, |content, error| {
            content.child(sharing_text(accessibility, Target::ScreenNotice,
                tr("Screen context", "Контекст экрана"), error_label(error, language).to_owned())
                .text_color(rgb(colors().danger)))
        })
        .when_some(picker.preview.as_ref(), |content, preview| {
            content
                .when_some(
                    picker
                        .sources
                        .iter()
                        .find(|source| source.id == preview.source),
                    |content, source| {
                        let mut selection = format!(
                            "{} · {}", tr("Selected source", "Выбранный источник"), source.label
                        );
                        if let Some([x, y, width, height]) = preview.crop.or_else(|| picker.region.as_ref().map(Region::rect)) {
                            selection.push_str(&format!(" · {} · {width} × {height} · {x}, {y}",
                                tr("Display region", "Область дисплея")));
                        }
                        content.child(sharing_text(accessibility, Target::ScreenSelection,
                            tr("Screen context", "Контекст экрана"), selection))
                    },
                )
                .when_some(picker.region.as_ref(), |content, region| {
                    content
                        .child(sharing_text(accessibility, Target::ScreenNotice,
                            tr("Display region", "Область дисплея"), tr(
                            "Drag on the preview. Arrow keys move the region. Shift and arrows resize it.",
                            "Выделите область на кадре. Стрелки перемещают область. Shift и стрелки меняют размер.",
                        ).to_owned()))
                        .child(region_editor(preview, region, cx))
                        .when_some(region.accepted_crop(), |content, crop| {
                            content.child(control(
                                cx,
                                accessibility,
                                "screen-preview-region",
                                tr("Preview region", "Предпросмотр области"),
                                true,
                                Action::PreviewRegion { preview: preview.id.clone(), crop },
                            ))
                        })
                        .child(control(
                            cx,
                            accessibility,
                            "screen-cancel-region",
                            tr("Cancel region", "Отменить выбор области"),
                            false,
                            Action::CancelRegion(preview.id.clone()),
                        ))
                })
                .when(picker.region.is_none(), |content| {
                    content.child(img(Arc::clone(&preview.image)).flex_none().w_full().h(px(192.0)))
                })
                .when(picker.region.is_none() && !picker.review_automatic, |content| {
                    let display = picker.sources.iter().any(|source| {
                        source.id == preview.source && source.display_size_points.is_some()
                    });
                    let (label, send) = if picker.retry.is_some() {
                        (
                            tr("Retry with this frame", "Повторить с этим кадром"),
                            Action::RetryOnce(preview.id.clone()),
                        )
                    } else {
                        (
                            tr("Send once with question", "Отправить один кадр с вопросом"),
                            Action::SendOnce(preview.id.clone()),
                        )
                    };
                    content
                        .when(display && preview.crop.is_none(), |content| {
                            content.child(control(cx, accessibility, "screen-choose-region",
                                tr("Choose region", "Выбрать область"),
                                false, Action::ChooseRegion(preview.id.clone())))
                        })
                        .child(control(cx, accessibility, "screen-send-once", label, true, send))
                        .when(picker.retry.is_none(), |content| {
                            content.child(control(cx, accessibility, "screen-review-automatic",
                                tr("Automatic screen context", "Автоматический контекст экрана"),
                                false, Action::ReviewAutomatic(preview.id.clone())))
                        })
                })
                .when(picker.review_automatic, |content| {
                    content
                        .child(sharing_text(accessibility, Target::ScreenNotice,
                            tr("Automatic screen context", "Автоматический контекст экрана"), tr(
                            "Questions referring to the screen can send a fresh frame of this source to the model above. This also applies when automatic answers are enabled.",
                            "Для вопросов об экране эта модель может получать новый кадр выбранного источника. Это относится и к автоматическим ответам, если они включены.",
                        ).to_owned()))
                        .child(control(cx, accessibility, "screen-enable-automatic",
                            tr("Enable automatic screen context", "Включить автоматический контекст экрана"),
                            true, Action::EnableAutomatic(preview.id.clone())))
                        .child(control(cx, accessibility, "screen-cancel-automatic",
                            tr("Back to preview", "Назад к предпросмотру"),
                            false, Action::CancelAutomaticReview))
                })
        })
        .when(source_actions, |content| {
            content
                .child(tr(
                    "Choose a window or display",
                    "Выберите окно или дисплей",
                ))
                .when(
                    picker.sources.is_empty() && picker.error.is_none(),
                    |content| {
                        content.child(sharing_text(accessibility, Target::ScreenNotice,
                            tr("Screen context", "Контекст экрана"), tr("No sources available.", "Нет доступных источников.").to_owned()))
                    },
                )
                .children(picker.sources.iter().enumerate().map(|(index, source)| {
                    let kind = if source.is_display {
                        tr("Display", "Дисплей")
                    } else {
                        tr("Window", "Окно")
                    };
                    let selected = picker
                        .preview
                        .as_ref()
                        .is_some_and(|p| p.source == source.id)
                        || matches!(pending, Some(Expected::Preview { source: id, .. }) if id == &source.id);
                    control(
                        cx,
                        accessibility,
                        format!("screen-source-{index}"),
                        format!("{kind} · {}", source.label),
                        selected,
                        Action::Preview(source.id.clone()),
                    )
                }))
        })
}

fn error_label(error: ScreenContextFailure, language: MeetingLanguage) -> &'static str {
    let tr = |english, russian| text(language, english, russian);
    match error {
        ScreenContextFailure::Unavailable => tr(
            "Screen context is unavailable.",
            "Контекст экрана недоступен.",
        ),
        ScreenContextFailure::PermissionRequired => tr(
            "Screen recording permission is required.",
            "Требуется разрешение на запись экрана.",
        ),
        ScreenContextFailure::SourceUnavailable => tr(
            "The source is unavailable. Refresh and choose again.",
            "Источник недоступен. Обновите список и выберите источник снова.",
        ),
        ScreenContextFailure::PreviewTooLarge => tr(
            "The frame is too large. Choose a different source.",
            "Кадр слишком большой. Выберите другой источник.",
        ),
        ScreenContextFailure::Stale => tr(
            "The frame expired. Refresh the list or choose a source again.",
            "Кадр устарел. Обновите список или выберите источник снова.",
        ),
        ScreenContextFailure::EmptyQuestion => tr(
            "Enter or finish composing a question first.",
            "Введите вопрос или завершите ввод текста.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stale_id_or_route_cannot_consume_the_pending_reply() {
        let route = ScreenContextRoute {
            session_id: "current".into(),
            provider: "local".into(),
            model: "vision".into(),
        };
        let mut picker = Picker {
            route: route.clone(),
            retry: None,
            sources: Vec::new(),
            pending: Some(Pending {
                request_id: 9,
                expected: Expected::Sources,
            }),
            preview: None,
            region: None,
            review_automatic: false,
            error: None,
        };
        let mut reply = ScreenContextReply {
            request_id: 8,
            route: route.clone(),
            result: Ok(ScreenContextData::Sources(Vec::new())),
        };

        assert!(picker.take_expected(&reply).is_none());
        reply.request_id = 9;
        reply.route.model = "retired".into();
        assert!(picker.take_expected(&reply).is_none());
        reply.route = route;
        assert!(matches!(
            picker.take_expected(&reply),
            Some(Expected::Sources)
        ));
        assert!(picker.take_expected(&reply).is_none());
    }

    #[test]
    fn png_header_must_match_the_bounded_declared_extent() {
        let mut header = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\x08\0\0\0\x04\0\x08".to_vec();
        assert_eq!(check_png_header(&header, 2048, 1024), Ok(()));
        assert_eq!(
            check_png_header(&header, 2047, 1024),
            Err(ScreenContextFailure::Unavailable)
        );
        header[19] = 1;
        assert_eq!(
            check_png_header(&header, 2049, 1024),
            Err(ScreenContextFailure::PreviewTooLarge)
        );
    }

    #[test]
    fn selection_uses_display_points_inside_the_letterboxed_preview() {
        let viewport = Bounds::new(point(px(40.0), px(20.0)), size(px(400.0), px(200.0)));
        let fitted = fitted_image(viewport, 200, 200);
        assert_eq!(fitted.origin, point(px(140.0), px(20.0)));
        assert_eq!(
            display_point(fitted, point(px(240.0), px(120.0)), [1000, 600]),
            [500, 300]
        );
        assert_eq!(
            display_point(fitted, point(px(135.0), px(240.0)), [1000, 600]),
            [0, 600]
        );
        let mut region = Region::new([1000, 600]).unwrap();
        region.anchor = [500, 300];
        region.edge = [200, 100];
        region.dragging = true;
        assert!(region.accepted_crop().is_none());
        region.dragging = false;
        assert_eq!(region.accepted_crop(), Some([200, 100, 300, 200]));
        region.move_or_resize([2_000, 0], false);
        assert_eq!(region.accepted_crop(), Some([700, 100, 300, 200]));
    }
}
