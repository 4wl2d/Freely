use crate::screen_capture::{
    belongs_to_freely, prepare_capture, ScreenCaptureError, ScreenCaptureSelection, ScreenSourceId,
};
use objc2::{rc::Retained, AnyThread, MainThreadMarker};
use objc2_app_kit::NSScreen;
use objc2_core_media::CMTime;
use objc2_core_video::kCVPixelFormatType_32BGRA;
use objc2_foundation::{ns_string, NSArray, NSNumber};
use objc2_screen_capture_kit::{SCContentFilter, SCShareableContent, SCStreamConfiguration};

pub(super) const MAX_WIDTH: usize = 1920;
pub(super) const MAX_HEIGHT: usize = 1080;

pub(super) fn configure(
    content: &SCShareableContent,
    mut selection: ScreenCaptureSelection,
    mtm: MainThreadMarker,
) -> Result<(Retained<SCContentFilter>, Retained<SCStreamConfiguration>), ScreenCaptureError> {
    // Validate the requested crop before intersecting it with the visible work area.
    let prepared = prepare_capture(content, selection)?;
    let (mut filter, mut configuration) = (prepared.filter, prepared.configuration);
    if let ScreenSourceId::Display { display_id } = selection.id {
        selection.display_crop = Some(visible_crop(mtm, display_id, selection.display_crop)?);
        configuration = prepare_capture(content, selection)?.configuration;
        unsafe {
            let display = content
                .displays()
                .into_iter()
                .find(|display| display.displayID() == display_id)
                .ok_or(ScreenCaptureError::SourceUnavailable)?;
            let apps = content.applications();
            if !apps
                .iter()
                .any(|app| app.processID() == std::process::id() as i32)
            {
                return Err(ScreenCaptureError::SourceUnavailable);
            }
            let excluded = apps
                .into_iter()
                .filter(|owner| {
                    belongs_to_freely(owner)
                        || matches!(
                            owner
                                .bundleIdentifier()
                                .to_string()
                                .to_ascii_lowercase()
                                .as_str(),
                            "com.apple.dock" | "com.apple.systemuiserver"
                        )
                })
                .collect::<Vec<_>>();
            filter = SCContentFilter::initWithDisplay_excludingApplications_exceptingWindows(
                SCContentFilter::alloc(),
                &display,
                &NSArray::from_retained_slice(&excluded),
                &NSArray::new(),
            );
            filter.setIncludeMenuBar(false);
        }
    }
    unsafe {
        let (width, height) = (configuration.width() as f64, configuration.height() as f64);
        let scale = (MAX_WIDTH as f64 / width)
            .min(MAX_HEIGHT as f64 / height)
            .min(1.0);
        configuration.setWidth((width * scale).floor() as usize);
        configuration.setHeight((height * scale).floor() as usize);
        configuration.setPixelFormat(kCVPixelFormatType_32BGRA);
        configuration.setMinimumFrameInterval(CMTime::new(1, 30));
        configuration.setQueueDepth(3);
        configuration.setShowsCursor(true);
    }
    Ok((filter, configuration))
}

fn visible_crop(
    mtm: MainThreadMarker,
    display_id: u32,
    requested: Option<[i32; 4]>,
) -> Result<[i32; 4], ScreenCaptureError> {
    let screen = NSScreen::screens(mtm)
        .into_iter()
        .find(|screen| {
            screen
                .deviceDescription()
                .objectForKey(ns_string!("NSScreenNumber"))
                .and_then(|number| number.downcast::<NSNumber>().ok())
                .is_some_and(|number| number.unsignedIntValue() == display_id)
        })
        .ok_or(ScreenCaptureError::SourceUnavailable)?;
    let frame = screen.frame();
    let visible = screen.visibleFrame();
    let mut left = visible.origin.x - frame.origin.x;
    let mut top = frame.origin.y + frame.size.height - visible.origin.y - visible.size.height;
    let mut right = left + visible.size.width;
    let mut bottom = top + visible.size.height;
    if let Some([x, y, width, height]) = requested {
        let (x, y) = (f64::from(x), f64::from(y));
        left = left.max(x);
        top = top.max(y);
        right = right.min(x + f64::from(width));
        bottom = bottom.min(y + f64::from(height));
    }
    if ![left, top, right, bottom].into_iter().all(f64::is_finite) {
        return Err(ScreenCaptureError::InvalidRegion);
    }
    // Round inward, so the stream never expands the agreed preview region.
    let (left, top) = (left.ceil() as i32, top.ceil() as i32);
    let width = (right.floor() as i32)
        .checked_sub(left)
        .filter(|width| *width > 0)
        .ok_or(ScreenCaptureError::InvalidRegion)?;
    let height = (bottom.floor() as i32)
        .checked_sub(top)
        .filter(|height| *height > 0)
        .ok_or(ScreenCaptureError::InvalidRegion)?;
    Ok([left, top, width, height])
}
