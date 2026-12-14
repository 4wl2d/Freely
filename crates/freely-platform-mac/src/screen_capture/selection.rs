//! Resolve one immutable ScreenCaptureKit snapshot to an exact source, content
//! filter and geometry. Stills and Presentation share all source checks.
//! Presentation additionally excludes system UI and clips to the visible desktop.

use super::{
    ScreenCaptureError, ScreenCaptureSelection, ScreenGeometry, ScreenSourceId,
    ShareableScreenSource, MAX_FRAME_EDGE,
};
use crate::panel::native_display_id;
use objc2::{rc::Retained, AnyThread, MainThreadMarker};
use objc2_app_kit::NSScreen;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::kCGColorSpaceSRGB;
use objc2_foundation::NSArray;
use objc2_screen_capture_kit::{
    SCCaptureDynamicRange, SCContentFilter, SCRunningApplication, SCShareableContent,
    SCStreamConfiguration, SCWindow,
};

const MIN_CAPTURE_EDGE: f64 = 8.0;

#[derive(Clone, Copy)]
pub(crate) enum CapturePurpose {
    Still,
    Presentation(MainThreadMarker),
}

pub(super) fn collect_sources(content: &SCShareableContent) -> Vec<ShareableScreenSource> {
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

fn belongs_to_freely(owner: &SCRunningApplication) -> bool {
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
    pub(super) geometry: ScreenGeometry,
}

fn source_filter(
    content: &SCShareableContent,
    selection: ScreenCaptureSelection,
    purpose: CapturePurpose,
) -> Result<(Retained<SCContentFilter>, CGSize), ScreenCaptureError> {
    // A window must match both its number and owner. A lost source is
    // never replaced with a different window or a broader display capture.
    unsafe {
        Ok(match selection.id {
            ScreenSourceId::Display { display_id } => {
                let display = content
                    .displays()
                    .into_iter()
                    .find(|display| display.displayID() == display_id)
                    .ok_or(ScreenCaptureError::SourceUnavailable)?;
                let applications = content.applications();
                let presenting = matches!(purpose, CapturePurpose::Presentation(_));
                if presenting
                    && !applications
                        .iter()
                        .any(|app| app.processID() == std::process::id() as i32)
                {
                    return Err(ScreenCaptureError::SourceUnavailable);
                }
                let excluded = applications
                    .into_iter()
                    .filter(|owner| {
                        belongs_to_freely(owner)
                            || (presenting
                                && matches!(
                                    owner
                                        .bundleIdentifier()
                                        .to_string()
                                        .to_ascii_lowercase()
                                        .as_str(),
                                    "com.apple.dock" | "com.apple.systemuiserver"
                                ))
                    })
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
        })
    }
}

pub(crate) fn prepare_capture(
    content: &SCShareableContent,
    selection: ScreenCaptureSelection,
    purpose: CapturePurpose,
) -> Result<PreparedCapture, ScreenCaptureError> {
    let (filter, source_size) = source_filter(content, selection, purpose)?;
    let geometry = ScreenGeometry {
        width_points: source_size.width,
        height_points: source_size.height,
        point_pixel_scale: f64::from(unsafe { filter.pointPixelScale() }),
    };
    selection.check_geometry(geometry)?;
    // Validate the original crop before intersection. An invalid selection
    // must never become valid by clipping away the part outside the display.
    let requested = render_geometry(
        source_size,
        selection.display_crop,
        geometry.point_pixel_scale,
    )?;
    let (region, width, height) = match (purpose, selection.id) {
        (CapturePurpose::Presentation(mtm), ScreenSourceId::Display { display_id }) => {
            let crop = visible_crop(mtm, display_id, selection.display_crop)?;
            render_geometry(source_size, Some(crop), geometry.point_pixel_scale)?
        }
        _ => requested,
    };
    unsafe {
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

fn visible_crop(
    mtm: MainThreadMarker,
    display_id: u32,
    requested: Option<[i32; 4]>,
) -> Result<[i32; 4], ScreenCaptureError> {
    let screen = NSScreen::screens(mtm)
        .into_iter()
        .find(|screen| native_display_id(screen) == Some(display_id))
        .ok_or(ScreenCaptureError::SourceUnavailable)?;
    intersect_visible_frame(screen.frame(), screen.visibleFrame(), requested)
}

fn intersect_visible_frame(
    frame: CGRect,
    visible: CGRect,
    requested: Option<[i32; 4]>,
) -> Result<[i32; 4], ScreenCaptureError> {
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

#[cfg(test)]
mod tests {
    use super::*;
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
    fn presentation_intersection_rounds_inward_without_widening_the_cropped_area() {
        let screen = CGRect::new(CGPoint::new(-1280., 20.), CGSize::new(1280., 720.));
        let visible = CGRect::new(CGPoint::new(-1279.5, 40.), CGSize::new(1279.5, 670.5));
        assert_eq!(
            intersect_visible_frame(screen, visible, None).unwrap(),
            [1, 30, 1279, 670]
        );
        assert_eq!(
            intersect_visible_frame(screen, visible, Some([20, 10, 100, 100])).unwrap(),
            [20, 30, 100, 80]
        );
        assert_eq!(
            intersect_visible_frame(screen, visible, Some([40, 0, 200, 20])),
            Err(ScreenCaptureError::InvalidRegion)
        );
    }
}
