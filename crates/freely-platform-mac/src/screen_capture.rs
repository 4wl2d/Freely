//! ScreenCaptureKit source selection and still frames. The caller owns session
//! consent and decides whether a returned frame may leave the app.

use block2::RcBlock;
use objc2::{rc::autoreleasepool, rc::Retained, AnyThread};
use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep};
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    kCGColorSpaceSRGB, CGBitmapContextCreate, CGBitmapContextCreateImage, CGColorSpace, CGContext,
    CGImage, CGImageAlphaInfo, CGInterpolationQuality, CGPreflightScreenCaptureAccess,
    CGRequestScreenCaptureAccess,
};
use objc2_foundation::{MainThreadMarker, NSArray, NSDictionary, NSError};
use objc2_screen_capture_kit::{
    SCCaptureDynamicRange, SCContentFilter, SCRunningApplication, SCScreenshotManager,
    SCShareableContent, SCStreamConfiguration, SCStreamErrorCode, SCStreamErrorDomain, SCWindow,
};
use parking_lot::Mutex;
use std::{fmt, str::FromStr, sync::Arc, time::Duration};
use thiserror::Error;
use tokio::sync::oneshot;

const NATIVE_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_FRAME_EDGE: usize = 2_048;
const MAX_FRAME_BYTES: usize = 4 * 1_024 * 1_024;
// Even a square, uncompressible RGBA preview fits the 256 KiB panel budget
// at this size, including PNG and color profile overhead.
const MIN_RESIZED_FRAME_EDGE: usize = 240;
const MIN_CAPTURE_EDGE: f64 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ScreenSourceId {
    Display { display_id: u32 },
    Window { window_id: u32, owner_pid: i32 },
}

impl fmt::Display for ScreenSourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Display { display_id } => write!(f, "display:{display_id}"),
            Self::Window {
                window_id,
                owner_pid,
            } => write!(f, "window:{owner_pid}:{window_id}"),
        }
    }
}

impl FromStr for ScreenSourceId {
    type Err = ScreenCaptureError;

    fn from_str(id: &str) -> Result<Self, Self::Err> {
        let invalid = ScreenCaptureError::InvalidSource;
        let (kind, identity) = id.split_once(':').ok_or(invalid)?;
        match kind {
            "display" => Ok(Self::Display {
                display_id: positive_id(identity).ok_or(invalid)?,
            }),
            "window" => {
                let (pid, window) = identity.split_once(':').ok_or(invalid)?;
                Ok(Self::Window {
                    window_id: positive_id(window).ok_or(invalid)?,
                    owner_pid: i32::try_from(positive_id(pid).ok_or(invalid)?)
                        .map_err(|_| invalid)?,
                })
            }
            _ => Err(invalid),
        }
    }
}

fn positive_id(raw: &str) -> Option<u32> {
    if !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    raw.parse().ok().filter(|id| *id > 0)
}

#[derive(Clone)]
pub struct ShareableScreenSource {
    pub id: ScreenSourceId,
    pub application_name: Option<String>,
    pub window_title: Option<String>,
    pub width_points: f64,
    pub height_points: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScreenCaptureSelection {
    pub id: ScreenSourceId,
    /// [x, y, width, height] in points from the top-left of the selected display.
    pub display_crop: Option<[i32; 4]>,
    /// Required for stills after review, including when the crop still fits.
    pub reviewed_geometry: Option<ScreenGeometry>,
}

/// Full native source before cropping, scaling or encoding the preview.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScreenGeometry {
    pub width_points: f64,
    pub height_points: f64,
    pub point_pixel_scale: f64,
}

impl ScreenCaptureSelection {
    fn check_geometry(&self, current: ScreenGeometry) -> Result<(), ScreenCaptureError> {
        if self
            .reviewed_geometry
            .is_some_and(|reviewed| reviewed != current)
        {
            return Err(ScreenCaptureError::SourceUnavailable);
        }
        Ok(())
    }
}

pub struct ScreenFrame {
    pub source_geometry: ScreenGeometry,
    pub width: usize,
    pub height: usize,
    pub png: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
pub enum ScreenCaptureError {
    #[error("Allow Screen Recording for Freely in System Settings.")]
    PermissionRequired,
    #[error("This screen source identifier is invalid. Choose a source again.")]
    InvalidSource,
    #[error("The selected display or window is no longer available. Choose a source again.")]
    SourceUnavailable,
    #[error("Choose a region within the selected display.")]
    InvalidRegion,
    #[error("The selected screen image is too large. Choose a smaller region.")]
    FrameTooLarge,
    #[error("Freely could not encode the selected screen image.")]
    Encoding,
    #[error("ScreenCaptureKit did not respond.")]
    TimedOut,
    #[error("ScreenCaptureKit failed (code {0}).")]
    Platform(isize),
}

/// Checks macOS authorization without opening a system prompt.
pub fn screen_capture_authorized() -> bool {
    CGPreflightScreenCaptureAccess()
}

/// Request authorization in the capture process after an explicit user action.
pub fn request_screen_capture_access(_main_thread: MainThreadMarker) -> bool {
    screen_capture_authorized() || CGRequestScreenCaptureAccess()
}

pub async fn shareable_screen_sources() -> Result<Vec<ShareableScreenSource>, ScreenCaptureError> {
    let (send, receive) = oneshot::channel();
    request_shareable_content(move |content| {
        if !send.is_closed() {
            let _ = send.send(content.map(collect_sources));
        }
    })?;
    receive_native(receive).await
}

/// Checks the exact source and region without taking a screenshot, returning
/// success only while the selected source remains available to this process.
pub async fn verify_screen_selection(
    selection: ScreenCaptureSelection,
) -> Result<(), ScreenCaptureError> {
    let (send, receive) = oneshot::channel();
    request_shareable_content(move |content| {
        if !send.is_closed() {
            let result = content.and_then(|content| {
                prepare_capture(content, selection)?;
                screen_capture_authorized()
                    .then_some(())
                    .ok_or(ScreenCaptureError::PermissionRequired)
            });
            let _ = send.send(result);
        }
    })?;
    receive_native(receive).await
}

/// Captures the selected source once. Dropping the future retires native
/// admission and discards late results from requests already sent to macOS.
pub async fn capture_still(
    selection: ScreenCaptureSelection,
) -> Result<ScreenFrame, ScreenCaptureError> {
    capture_still_bounded(selection, MAX_FRAME_BYTES).await
}

/// Keeps the selected pixels and crop, resizing that same image only if its PNG
/// exceeds the caller's transport limit. It never captures a second frame.
pub async fn capture_still_bounded(
    selection: ScreenCaptureSelection,
    max_png_bytes: usize,
) -> Result<ScreenFrame, ScreenCaptureError> {
    let resize_limit = max_png_bytes.min(MAX_FRAME_BYTES);
    let (send, receive) = oneshot::channel();
    let guard = CaptureAdmission::default();
    let retired = guard.retired.clone();
    request_shareable_content(move |content| {
        if send.is_closed() {
            return;
        }
        let configured = content.and_then(|content| prepare_capture(content, selection));
        match configured {
            Ok(prepared) => {
                // Serialize the final native call with retirement of this request.
                // No native object crosses back into the caller's async future.
                let retired = retired.lock();
                if !*retired && !send.is_closed() {
                    if screen_capture_authorized() {
                        start_screenshot(&prepared, resize_limit, send);
                    } else {
                        let _ = send.send(Err(ScreenCaptureError::PermissionRequired));
                    }
                }
            }
            Err(error) => {
                let _ = send.send(Err(error));
            }
        }
    })?;
    let frame = receive_native(receive).await;
    drop(guard);
    frame
}

#[derive(Default)]
struct CaptureAdmission {
    retired: Arc<Mutex<bool>>,
}

impl Drop for CaptureAdmission {
    fn drop(&mut self) {
        *self.retired.lock() = true;
    }
}

async fn receive_native<T>(
    receiver: oneshot::Receiver<Result<T, ScreenCaptureError>>,
) -> Result<T, ScreenCaptureError> {
    tokio::time::timeout(NATIVE_TIMEOUT, receiver)
        .await
        .map_err(|_| ScreenCaptureError::TimedOut)?
        .map_err(|_| ScreenCaptureError::SourceUnavailable)?
}

pub(crate) fn request_shareable_content(
    complete: impl FnOnce(Result<&SCShareableContent, ScreenCaptureError>) + Send + 'static,
) -> Result<(), ScreenCaptureError> {
    if !screen_capture_authorized() {
        return Err(ScreenCaptureError::PermissionRequired);
    }
    let complete = Mutex::new(Some(complete));
    let callback = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            let Some(complete) = complete.lock().take() else {
                return;
            };
            autoreleasepool(|_| {
                // ScreenCaptureKit owns both callback parameters for this invocation.
                complete(unsafe { borrow_native_result(content, error) });
            });
        },
    );
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            true,
            true,
            &callback,
        );
    }
    Ok(())
}

fn start_screenshot(
    prepared: &PreparedCapture,
    resize_limit: usize,
    send: oneshot::Sender<Result<ScreenFrame, ScreenCaptureError>>,
) {
    let send = Mutex::new(Some(send));
    let geometry = prepared.geometry;
    let callback = RcBlock::new(move |image: *mut CGImage, error: *mut NSError| {
        let Some(send) = send.lock().take().filter(|send| !send.is_closed()) else {
            return;
        };
        let frame = autoreleasepool(|_| {
            // ScreenCaptureKit owns the image until the callback returns.
            let image = unsafe { borrow_native_result(image, error)? };
            if !screen_capture_authorized() {
                return Err(ScreenCaptureError::PermissionRequired);
            }
            encode_frame(image, resize_limit, geometry)
        });
        let _ = send.send(frame);
    });
    unsafe {
        SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(
            &prepared.filter,
            &prepared.configuration,
            Some(&callback),
        );
    }
}

/// The callback must own both native pointers for the returned borrow's lifetime.
unsafe fn borrow_native_result<'callback, T>(
    value: *mut T,
    error: *mut NSError,
) -> Result<&'callback T, ScreenCaptureError> {
    if let Some(error) = unsafe { error.as_ref() } {
        let code = error.code();
        if error
            .domain()
            .isEqualToString(unsafe { SCStreamErrorDomain })
        {
            return Err(match SCStreamErrorCode(code) {
                SCStreamErrorCode::UserDeclined | SCStreamErrorCode::MissingEntitlements => {
                    ScreenCaptureError::PermissionRequired
                }
                SCStreamErrorCode::NoWindowList
                | SCStreamErrorCode::NoDisplayList
                | SCStreamErrorCode::NoCaptureSource
                | SCStreamErrorCode::UserStopped => ScreenCaptureError::SourceUnavailable,
                _ => ScreenCaptureError::Platform(code),
            });
        }
        return Err(ScreenCaptureError::Platform(code));
    }
    unsafe { value.as_ref() }.ok_or(ScreenCaptureError::SourceUnavailable)
}

fn collect_sources(content: &SCShareableContent) -> Vec<ShareableScreenSource> {
    let mut sources = Vec::new();
    // ShareableContent is an immutable snapshot retained by this callback.
    unsafe {
        for display in content.displays() {
            let size = display.frame().size;
            if valid_size(size) {
                sources.push(ShareableScreenSource {
                    id: ScreenSourceId::Display {
                        display_id: display.displayID(),
                    },
                    application_name: None,
                    window_title: None,
                    width_points: size.width,
                    height_points: size.height,
                });
            }
        }
        for window in content.windows() {
            let Some(owner) = shareable_window_owner(&window) else {
                continue;
            };
            let size = window.frame().size;
            sources.push(ShareableScreenSource {
                id: ScreenSourceId::Window {
                    window_id: window.windowID(),
                    owner_pid: owner.processID(),
                },
                application_name: Some(owner.applicationName().to_string()),
                window_title: window.title().map(|title| title.to_string()),
                width_points: size.width,
                height_points: size.height,
            });
        }
    }
    sources
}

fn shareable_window_owner(window: &SCWindow) -> Option<Retained<SCRunningApplication>> {
    unsafe {
        let owner = window.owningApplication()?;
        let size = window.frame().size;
        (window.isOnScreen()
            && window.windowLayer() == 0
            && valid_size(size)
            && size.width > 32.0
            && size.height > 32.0
            && !belongs_to_freely(&owner))
        .then_some(owner)
    }
}

pub(crate) fn belongs_to_freely(owner: &SCRunningApplication) -> bool {
    unsafe {
        if owner.processID() == std::process::id() as i32 {
            return true;
        }
        crate::is_freely_bundle(&owner.bundleIdentifier().to_string())
    }
}

pub(crate) struct PreparedCapture {
    pub filter: Retained<SCContentFilter>,
    pub configuration: Retained<SCStreamConfiguration>,
    geometry: ScreenGeometry,
}

pub(crate) fn prepare_capture(
    content: &SCShareableContent,
    selection: ScreenCaptureSelection,
) -> Result<PreparedCapture, ScreenCaptureError> {
    // All native objects are local to the callback. A window is matched by its
    // window number and owner, never replaced with another window or display.
    unsafe {
        let (filter, source_size) = match selection.id {
            ScreenSourceId::Display { display_id } => {
                let display = content
                    .displays()
                    .into_iter()
                    .find(|display| display.displayID() == display_id)
                    .ok_or(ScreenCaptureError::SourceUnavailable)?;
                let excluded = content
                    .applications()
                    .into_iter()
                    .filter(|owner| belongs_to_freely(owner))
                    .collect::<Vec<_>>();
                let filter =
                    SCContentFilter::initWithDisplay_excludingApplications_exceptingWindows(
                        SCContentFilter::alloc(),
                        &display,
                        &NSArray::from_retained_slice(&excluded),
                        &NSArray::new(),
                    );
                filter.setIncludeMenuBar(false);
                (filter, display.frame().size)
            }
            ScreenSourceId::Window {
                window_id,
                owner_pid,
            } => {
                if selection.display_crop.is_some() {
                    return Err(ScreenCaptureError::InvalidRegion);
                }
                let window = content
                    .windows()
                    .into_iter()
                    .find(|window| {
                        window.windowID() == window_id
                            && shareable_window_owner(window)
                                .is_some_and(|owner| owner.processID() == owner_pid)
                    })
                    .ok_or(ScreenCaptureError::SourceUnavailable)?;
                let filter = SCContentFilter::initWithDesktopIndependentWindow(
                    SCContentFilter::alloc(),
                    &window,
                );
                (filter, window.frame().size)
            }
        };
        let geometry = ScreenGeometry {
            width_points: source_size.width,
            height_points: source_size.height,
            point_pixel_scale: f64::from(filter.pointPixelScale()),
        };
        selection.check_geometry(geometry)?;
        let (region, width, height) = render_geometry(
            source_size,
            selection.display_crop,
            geometry.point_pixel_scale,
        )?;
        let configuration = SCStreamConfiguration::new();
        if let Some(region) = region {
            configuration.setSourceRect(region);
        }
        configuration.setWidth(width);
        configuration.setHeight(height);
        configuration.setShowsCursor(false);
        configuration.setCapturesAudio(false);
        configuration.setCaptureMicrophone(false);
        configuration.setCaptureDynamicRange(SCCaptureDynamicRange::SDR);
        configuration.setColorSpaceName(kCGColorSpaceSRGB);
        configuration.setIgnoreShadowsSingleWindow(true);
        configuration.setIncludeChildWindows(false);
        Ok(PreparedCapture {
            filter,
            configuration,
            geometry,
        })
    }
}

fn valid_size(size: CGSize) -> bool {
    size.width.is_finite()
        && size.height.is_finite()
        && size.width >= MIN_CAPTURE_EDGE
        && size.height >= MIN_CAPTURE_EDGE
}

fn render_geometry(
    source: CGSize,
    crop: Option<[i32; 4]>,
    point_pixel_scale: f64,
) -> Result<(Option<CGRect>, usize, usize), ScreenCaptureError> {
    if !valid_size(source) || !(0.0 < point_pixel_scale && point_pixel_scale <= 8.0) {
        return Err(ScreenCaptureError::InvalidRegion);
    }
    let region = crop
        .map(|[x, y, width, height]| {
            let origin = CGPoint::new(f64::from(x), f64::from(y));
            let size = CGSize::new(f64::from(width), f64::from(height));
            if !valid_size(size)
                || origin.x < 0.0
                || origin.y < 0.0
                || origin.x + size.width > source.width
                || origin.y + size.height > source.height
            {
                return Err(ScreenCaptureError::InvalidRegion);
            }
            Ok(CGRect::new(origin, size))
        })
        .transpose()?;
    let size = region.map_or(source, |rect| rect.size);
    let scale = point_pixel_scale.min(MAX_FRAME_EDGE as f64 / size.width.max(size.height));
    let width = (size.width * scale).round().max(1.0) as usize;
    let height = (size.height * scale).round().max(1.0) as usize;
    Ok((region, width, height))
}

fn encode_frame(
    image: &CGImage,
    byte_limit: usize,
    geometry: ScreenGeometry,
) -> Result<ScreenFrame, ScreenCaptureError> {
    let width = CGImage::width(Some(image));
    let height = CGImage::height(Some(image));
    let edge = width.max(height);
    if width == 0 || height == 0 || edge > MAX_FRAME_EDGE {
        return Err(ScreenCaptureError::FrameTooLarge);
    }
    let opaque = matches!(
        CGImage::alpha_info(Some(image)),
        CGImageAlphaInfo::None | CGImageAlphaInfo::NoneSkipFirst | CGImageAlphaInfo::NoneSkipLast
    );
    let mut target_edge = edge;
    loop {
        let target_width = (width * target_edge).div_ceil(edge);
        let target_height = (height * target_edge).div_ceil(edge);
        // Do not retain previous attempts' autoreleased bitmap or PNG data.
        let encoded = autoreleasepool(|_| {
            let rendered;
            let input = if target_edge == edge && opaque {
                image
            } else {
                rendered = opaque_image(image, target_width, target_height)?;
                &rendered
            };
            encode_png(input, target_width, target_height, byte_limit, geometry)
        })?;
        if let Some(frame) = encoded {
            return Ok(frame);
        }
        if target_edge <= MIN_RESIZED_FRAME_EDGE {
            return Err(ScreenCaptureError::FrameTooLarge);
        }
        target_edge = (target_edge * 3 / 4).max(MIN_RESIZED_FRAME_EDGE);
    }
}

fn encode_png(
    image: &CGImage,
    width: usize,
    height: usize,
    byte_limit: usize,
    source_geometry: ScreenGeometry,
) -> Result<Option<ScreenFrame>, ScreenCaptureError> {
    let bitmap = NSBitmapImageRep::initWithCGImage(NSBitmapImageRep::alloc(), image);
    let data = unsafe {
        bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    }
    .ok_or(ScreenCaptureError::Encoding)?;
    if data.len() > byte_limit {
        return Ok(None);
    }
    if data.is_empty() {
        return Err(ScreenCaptureError::Encoding);
    }
    Ok(Some(ScreenFrame {
        source_geometry,
        width,
        height,
        png: data.to_vec(),
    }))
}

fn opaque_image(
    image: &CGImage,
    width: usize,
    height: usize,
) -> Result<CFRetained<CGImage>, ScreenCaptureError> {
    // Core Graphics owns the bounded pixel buffer when data is null.
    let context = unsafe {
        let color_space =
            CGColorSpace::with_name(Some(kCGColorSpaceSRGB)).ok_or(ScreenCaptureError::Encoding)?;
        CGBitmapContextCreate(
            std::ptr::null_mut(),
            width,
            height,
            8,
            0,
            Some(&color_space),
            CGImageAlphaInfo::NoneSkipLast.0,
        )
    }
    .ok_or(ScreenCaptureError::Encoding)?;
    CGContext::set_interpolation_quality(Some(&context), CGInterpolationQuality::High);
    // Match Windows. Hidden RGB in transparent pixels must never reach the recipient.
    let bounds = CGRect::new(CGPoint::ZERO, CGSize::new(width as f64, height as f64));
    CGContext::set_rgb_fill_color(Some(&context), 0., 0., 0., 1.);
    CGContext::fill_rect(Some(&context), bounds);
    CGContext::draw_image(Some(&context), bounds, Some(image));
    CGBitmapContextCreateImage(Some(&context)).ok_or(ScreenCaptureError::Encoding)
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_core_foundation::CFData;
    use objc2_core_graphics::{CGBitmapInfo, CGColorRenderingIntent, CGDataProvider};

    fn rgba_image(width: usize, height: usize, rgba: &[u8]) -> CFRetained<CGImage> {
        assert_eq!(rgba.len(), width * height * 4);
        let data = CFData::from_bytes(rgba);
        let provider = CGDataProvider::with_cf_data(Some(&data)).unwrap();
        // The provider retains the complete, tightly packed RGBA rows.
        unsafe {
            let space = CGColorSpace::with_name(Some(kCGColorSpaceSRGB)).unwrap();
            CGImage::new(
                width,
                height,
                8,
                32,
                width * 4,
                Some(&space),
                CGBitmapInfo(CGImageAlphaInfo::Last.0),
                Some(&provider),
                std::ptr::null(),
                false,
                CGColorRenderingIntent::RenderingIntentDefault,
            )
            .unwrap()
        }
    }

    #[test]
    fn transparent_pixel_has_no_hidden_rgb_in_the_image_to_encode() {
        let source = rgba_image(2, 1, &[255, 0, 0, 0, 255, 0, 0, 255]);
        let opaque = opaque_image(&source, 2, 1).unwrap();
        let provider = CGImage::data_provider(Some(&opaque)).unwrap();
        let bytes = CGDataProvider::data(Some(&provider)).unwrap().to_vec();
        assert_eq!(&bytes[..3], &[0, 0, 0]);
        assert_eq!(&bytes[4..7], &[255, 0, 0]);
    }

    #[test]
    fn a_busy_square_source_fits_the_preview_budget_without_a_second_capture() {
        // Opaque noise is deliberately difficult to compress.
        let mut rgba = vec![255_u8; 512 * 512 * 4];
        let mut seed = 7_u32;
        for pixel in rgba.chunks_exact_mut(4) {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            pixel[..3].copy_from_slice(&seed.to_le_bytes()[..3]);
        }
        let source = rgba_image(512, 512, &rgba);
        let original = ScreenGeometry {
            width_points: 256.,
            height_points: 256.,
            point_pixel_scale: 2.,
        };
        let limit = 256 * 1024;
        let preview = encode_frame(&source, limit, original).unwrap();
        assert_eq!(preview.source_geometry, original);
        assert_eq!(preview.width, preview.height);
        assert!(preview.width > 0 && preview.width < 512);
        assert!(preview.png.len() <= limit);
        assert_eq!(&preview.png[16..20], &(preview.width as u32).to_be_bytes());
    }

    #[test]
    fn source_ids_round_trip_without_allowing_window_aliases() {
        for (raw, id) in [
            ("display:174", ScreenSourceId::Display { display_id: 174 }),
            (
                "window:29:71",
                ScreenSourceId::Window {
                    window_id: 71,
                    owner_pid: 29,
                },
            ),
        ] {
            assert_eq!(raw.parse(), Ok(id));
            assert_eq!(id.to_string(), raw);
        }
        for invalid in [
            "display:0",
            "window:42",
            "window:0:42",
            "window:29:42:extra",
            "window:2147483648:42",
        ] {
            assert_eq!(
                invalid.parse::<ScreenSourceId>(),
                Err(ScreenCaptureError::InvalidSource)
            );
        }
    }

    #[test]
    fn display_geometry_bounds_the_region_and_preserves_aspect_ratio() {
        let display = CGSize::new(3_024.0, 1_964.0);
        let (_, width, height) = render_geometry(display, None, 2.0).unwrap();
        assert_eq!((width, height), (2_048, 1_330));
        let (region, width, height) =
            render_geometry(display, Some([1_000, 700, 350, 200]), 2.0).unwrap();
        assert_eq!(region.unwrap().origin, CGPoint::new(1_000.0, 700.0));
        assert_eq!((width, height), (700, 400));
        for crop in [
            [-1, 0, 50, 50],
            [3_000, 0, 50, 50],
            [0, 0, 16, 7],
            [0, 0, 0, 0],
        ] {
            assert_eq!(
                render_geometry(display, Some(crop), 2.0),
                Err(ScreenCaptureError::InvalidRegion)
            );
        }
    }

    #[test]
    fn reviewed_crop_expires_on_source_resize_or_scale_change_even_if_it_still_fits() {
        let original = ScreenGeometry {
            width_points: 1280.,
            height_points: 720.,
            point_pixel_scale: 2.,
        };
        let selection = ScreenCaptureSelection {
            id: ScreenSourceId::Display { display_id: 1 },
            display_crop: Some([10, 20, 400, 300]),
            reviewed_geometry: Some(original),
        };
        assert_eq!(selection.check_geometry(original), Ok(()));
        for changed in [
            ScreenGeometry {
                width_points: 1920.,
                ..original
            },
            ScreenGeometry {
                height_points: 600.,
                ..original
            },
            ScreenGeometry {
                point_pixel_scale: 1.,
                ..original
            },
        ] {
            assert_eq!(
                selection.check_geometry(changed),
                Err(ScreenCaptureError::SourceUnavailable)
            );
        }
    }

    #[test]
    fn dropped_capture_retires_native_admission() {
        let capture = CaptureAdmission::default();
        let retired = capture.retired.clone();
        assert!(!*retired.lock());
        drop(capture);
        assert!(*retired.lock());
    }
}
