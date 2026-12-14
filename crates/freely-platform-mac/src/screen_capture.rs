//! ScreenCaptureKit source selection and still frames. The caller owns session
//! consent and decides whether a returned frame may leave the app.

mod encoding;
mod selection;

use block2::RcBlock;
use encoding::encode_frame;
use objc2::rc::autoreleasepool;
use objc2_core_graphics::{CGImage, CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess};
use objc2_foundation::{MainThreadMarker, NSError};
use objc2_screen_capture_kit::{
    SCScreenshotManager, SCShareableContent, SCStreamErrorCode, SCStreamErrorDomain,
};
use parking_lot::Mutex;
use selection::{collect_sources, PreparedCapture};
pub(crate) use selection::{prepare_capture, CapturePurpose};
use std::{fmt, str::FromStr, sync::Arc, time::Duration};
use thiserror::Error;
use tokio::sync::oneshot;

const NATIVE_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_FRAME_EDGE: usize = 2_048;
const MAX_FRAME_BYTES: usize = 4 * 1_024 * 1_024;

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
                prepare_capture(content, selection, CapturePurpose::Still)?;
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
        let configured =
            content.and_then(|content| prepare_capture(content, selection, CapturePurpose::Still));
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

#[cfg(test)]
mod tests {
    use super::*;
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
