use crate::screen_capture::{
    prepare_capture, CapturePurpose, ScreenCaptureError, ScreenCaptureSelection,
};
use objc2::{rc::Retained, MainThreadMarker};
use objc2_core_media::CMTime;
use objc2_core_video::kCVPixelFormatType_32BGRA;
use objc2_screen_capture_kit::{SCContentFilter, SCShareableContent, SCStreamConfiguration};

pub(super) const MAX_WIDTH: usize = 1920;
pub(super) const MAX_HEIGHT: usize = 1080;

pub(super) fn configure(
    content: &SCShareableContent,
    selection: ScreenCaptureSelection,
    mtm: MainThreadMarker,
) -> Result<(Retained<SCContentFilter>, Retained<SCStreamConfiguration>), ScreenCaptureError> {
    let prepared = prepare_capture(content, selection, CapturePurpose::Presentation(mtm))?;
    let configuration = prepared.configuration;
    unsafe {
        let (width, height) = presentation_size(configuration.width(), configuration.height());
        configuration.setWidth(width);
        configuration.setHeight(height);
        configuration.setPixelFormat(kCVPixelFormatType_32BGRA);
        configuration.setMinimumFrameInterval(CMTime::new(1, 30));
        configuration.setQueueDepth(3);
        configuration.setShowsCursor(true);
    }
    Ok((prepared.filter, configuration))
}

fn presentation_size(width: usize, height: usize) -> (usize, usize) {
    let (width, height) = (width as f64, height as f64);
    let scale = (MAX_WIDTH as f64 / width)
        .min(MAX_HEIGHT as f64 / height)
        .min(1.0);
    (
        (width * scale).floor().max(1.0) as usize,
        (height * scale).floor().max(1.0) as usize,
    )
}

#[test]
fn scaled_screen_region_retains_nonzero_dimensions() {
    // A narrow approved region can already be scaled to a single pixel by
    // the common image size limit before applying the presentation bounds.
    assert_eq!(presentation_size(1, 2048), (1, 1080));
    assert_eq!(presentation_size(2048, 1), (1920, 1));
    assert_eq!(presentation_size(1792, 1080), (1792, 1080));
}
