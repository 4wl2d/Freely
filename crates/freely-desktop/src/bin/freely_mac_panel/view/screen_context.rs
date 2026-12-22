//! Consent state and bounded preview decoding for screen questions. Its
//! pages are in steps.rs, the picture and the choice of a part of it in
//! picture.rs, and what the meeting says about it in controls.rs.
mod controls;
mod picture;
mod steps;
#[cfg(test)]
mod tests;

use super::{AnswerRequest, PanelView};
pub(super) use controls::{automatic_note, hidden_note};
use freely_mac_host::protocol::Route;
use freely_mac_host::protocol::{
    AnswerGenerationId, MeetingLanguage, ScreenContextAction, ScreenContextData,
    ScreenContextFailure, ScreenContextPreview, ScreenContextReply, ScreenContextRequest,
    ScreenContextRoute, ScreenContextSource, MAX_SCREEN_PREVIEW_PNG_BYTES,
};
use gpui::{point, px, App, Image, ImageFormat, RenderImage, ScrollHandle, Window};
use objc2::AnyThread;
use objc2_foundation::{NSData, NSDataBase64DecodingOptions, NSString};
use std::sync::Arc;
pub(super) use steps::render;

#[derive(Clone, PartialEq)]
pub enum Action {
    Open,
    OpenForRetry(AnswerGenerationId),
    Refresh,
    RequestPermission,
    Preview(String),
    ChooseRegion(String),
    CancelRegion(String),
    /// Leaves the picture for the list, which is read again.
    ChooseAnother,
    PreviewRegion {
        preview: String,
        crop: [i32; 4],
    },
    SendOnce(String),
    RetryOnce(String),
    ReviewAutomatic(String),
    CancelAutomaticReview,
    EnableAutomatic(String),
    /// Opens Privacy & Security at Screen Recording. Handled by the runtime.
    OpenPrivacySettings,
    /// Dismisses the notice that Hide turned automatic screen context off.
    DismissNotice,
    Close,
}

/// Automatic screen context as the meeting shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AutomaticState {
    On,
    /// A revoke is on its way. Show progress, not Retry.
    TurningOff,
    /// The last revoke failed. Offer Retry.
    Failed,
}

#[derive(Default)]
pub(crate) struct ScreenPicker {
    next_request: u64,
    picker: Option<Picker>,
    automatic: Option<Automatic>,
    scroll: ScrollHandle,
    /// Hide turned automatic screen context off for this meeting. Shown
    /// once, until dismissed or the picker opens again.
    hidden_notice: Option<ScreenContextRoute>,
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
    /// The words that went out with the picture.
    asked: Option<String>,
}

struct Automatic {
    route: ScreenContextRoute,
    disabling: Option<u64>,
    failed: bool,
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

    /// Describe the region in words for the editor and VoiceOver.
    fn describe(&self, language: MeetingLanguage) -> String {
        let [x, y, width, height] = self.rect();
        let [display_width, display_height] = self.extent;
        match language {
            MeetingLanguage::Russian => format!(
                "Область {width} × {height} точек: {x} от левого края и {y} от верхнего на дисплее {display_width} × {display_height}"
            ),
            _ => format!(
                "Region {width} × {height} points, {x} from the left and {y} from the top of a {display_width} × {display_height} display"
            ),
        }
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

    fn expected(&self) -> Option<&Expected> {
        self.pending.as_ref().map(|pending| &pending.expected)
    }

    fn sources_available(&self) -> bool {
        !matches!(
            self.expected(),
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
    /// Hide retires this visibility revision at the host, which revokes
    /// screen access in the meeting helper. The old view cannot receive a
    /// revoke receipt. Retain only the request counter to fence late work.
    pub(crate) fn retire_visibility(&mut self) -> Option<Arc<RenderImage>> {
        if let Some(automatic) = self.automatic.take() {
            if automatic.disabling.is_none() {
                self.hidden_notice = Some(automatic.route);
            }
        }
        self.reset_scroll();
        self.picker.take()?.preview.map(|preview| preview.image)
    }

    fn reset_scroll(&self) {
        self.scroll.set_offset(point(px(0.), px(0.)));
    }

    pub(crate) fn is_open(&self) -> bool {
        self.picker.is_some()
    }

    pub(crate) fn automatic_state(&self) -> Option<AutomaticState> {
        let automatic = self.automatic.as_ref()?;
        Some(match automatic.disabling {
            None => AutomaticState::On,
            Some(_) if automatic.failed => AutomaticState::Failed,
            Some(_) => AutomaticState::TurningOff,
        })
    }

    /// Escape and Back step back inside the picker before they close it: from
    /// a region or the automatic review to the picture, from there to the
    /// list, then Close and revoke.
    pub(crate) fn back_action(&self) -> Action {
        let Some(picker) = &self.picker else {
            return Action::Close;
        };
        match (&picker.preview, &picker.region) {
            (Some(preview), Some(_)) => Action::CancelRegion(preview.id.clone()),
            // An approval on its way can only be revoked.
            _ if matches!(
                picker.expected(),
                Some(Expected::Sent | Expected::Automatic)
            ) =>
            {
                Action::Close
            }
            _ if picker.review_automatic => Action::CancelAutomaticReview,
            (Some(_), None) => Action::ChooseAnother,
            _ if matches!(
                picker.expected(),
                Some(Expected::Preview { crop: Some(_), .. })
            ) =>
            {
                Action::ChooseAnother
            }
            _ => Action::Close,
        }
    }

    /// Whether an approved picture is on its way with a question.
    pub(crate) fn is_sending(&self) -> bool {
        let expected = self.picker.as_ref().and_then(Picker::expected);
        matches!(expected, Some(Expected::Sent))
    }

    /// The words that went out with the picture. None for a repeated answer.
    pub(crate) fn asked(&self) -> Option<&str> {
        self.picker.as_ref()?.asked.as_deref()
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
        if self.hidden_notice.as_ref() != route {
            self.hidden_notice = None;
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
        self.reset_scroll();
        let request_id = self.increment_request();
        if was_automatic {
            self.automatic = Some(Automatic {
                route: route.clone(),
                disabling: Some(request_id),
                failed: false,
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
        match action {
            Action::Close => return self.close(window),
            Action::DismissNotice => {
                self.hidden_notice = None;
                return None;
            }
            Action::OpenPrivacySettings => return None,
            _ => {}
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
            self.hidden_notice = None;
            self.reset_scroll();
            self.picker = Some(Picker {
                route: route.clone(),
                retry,
                sources: Vec::new(),
                pending: None,
                preview: None,
                region: None,
                review_automatic: false,
                error: None,
                asked: None,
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
            // The list revokes the picture at the host too.
            Action::ChooseAnother
                if matches!(picker.expected(), None | Some(Expected::Preview { .. })) =>
            {
                picker.clear_preview(window);
                self.reset_scroll();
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
                self.reset_scroll();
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
                self.reset_scroll();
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
                picker.asked = Some(question.clone());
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
            if matches!(picker.expected(), Some(Expected::Automatic)) {
                // Host may deliver an invalidation before a buffered enable acknowledgement.
                // Revoke the route and drop the pending request before that acknowledgement arrives.
                return self.close(window);
            }
            picker.clear_preview(window);
            if picker.pending.is_some() {
                return None;
            }
            picker.sources.clear();
            // The list comes back by itself, together with the reason.
            let list = (error != ScreenContextFailure::PermissionRequired)
                .then(|| self.request(ScreenContextAction::List, Expected::Sources))
                .flatten();
            if let Some(picker) = &mut self.picker {
                picker.error = Some(error);
            }
            return list;
        }
        if self.revoke_answered(
            &reply.route,
            reply.request_id,
            matches!(reply.result, Ok(ScreenContextData::Revoked)),
        ) {
            return None;
        }
        let picker = self.picker.as_mut()?;
        let expected = picker.take_expected(&reply)?;
        if !matches!(expected, Expected::Sources) {
            picker.error = None;
        }
        // An approval uses its picture up, whatever becomes of it. Only an
        // empty question is refused before that.
        if matches!(expected, Expected::Sent | Expected::Automatic)
            && !matches!(reply.result, Err(ScreenContextFailure::EmptyQuestion))
        {
            picker.clear_preview(window);
        }
        match (expected, reply.result) {
            (expected, Err(error)) => {
                if matches!(expected, Expected::Sources) {
                    picker.sources.clear();
                }
                picker.error = Some(error);
            }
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
                self.reset_scroll();
            }
            (Expected::Automatic, Ok(ScreenContextData::AutomaticEnabled)) => {
                self.picker = None;
                self.automatic = Some(Automatic {
                    route: reply.route,
                    disabling: None,
                    failed: false,
                });
                self.reset_scroll();
            }
            _ => picker.error = Some(ScreenContextFailure::Stale),
        }
        None
    }

    /// The answer to turning automatic screen context off. A failure keeps
    /// it on and offers Retry; success removes it.
    fn revoke_answered(
        &mut self,
        route: &ScreenContextRoute,
        request_id: u64,
        revoked: bool,
    ) -> bool {
        let Some(automatic) = self.automatic.as_mut().filter(|automatic| {
            &automatic.route == route && automatic.disabling == Some(request_id)
        }) else {
            return false;
        };
        if revoked {
            self.automatic = None;
        } else {
            automatic.failed = true;
        }
        true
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

impl PanelView {
    /// A question went out with an approved picture, so its answer has a name
    /// and a refusal brings the words back.
    pub(crate) fn note_screen_request(&mut self, action: &ScreenContextAction) {
        let request = match action {
            ScreenContextAction::SendOnce { question, .. } => {
                self.page.sent(question.clone(), &self.session);
                Some(AnswerRequest::Screen(question.trim().to_owned()))
            }
            ScreenContextAction::RetryOnce { generation, .. } => {
                self.answer_request(*generation).cloned()
            }
            _ => return,
        };
        self.note_answer_request(request);
    }

    /// The approval was refused or called off before an answer began. The
    /// words never left the editor.
    pub(crate) fn note_screen_refusal(&mut self) {
        self.note_answer_request(None);
        if self.screen_picker.asked().is_some() {
            self.page.unsent();
        }
    }

    /// Whether the Answer tab shows as selected. The screen context picker
    /// and the Presentation sheet replace the answer while they are open.
    pub(crate) fn answer_tab_selected(&self) -> bool {
        matches!(self.route, Route::Answer)
            && !self.screen_picker.is_open()
            && !self.presentation_picker.is_open()
    }
}
