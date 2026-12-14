//! Project native ScreenCaptureKit metadata for the two pickers. Screen
//! context accepts displays and windows. Presentation accepts windows only.

use freely_mac_host::protocol::{PresentationSource, ScreenContextSource};
use freely_platform_mac::screen_capture::{ScreenSourceId, ShareableScreenSource};

const MAX_SOURCES: usize = 96;
const MAX_LABEL_CHARS: usize = 160;
// Matches the minimum edge that ScreenCaptureKit's native geometry accepts.
const MIN_REGION_EDGE_POINTS: u32 = 8;

// The picker uses this text as its accessibility label. Choose the fallback
// after removing control characters so a title cannot leave an unnamed button.
fn label(source: &ShareableScreenSource) -> Option<String> {
    [
        source.window_title.as_deref(),
        source.application_name.as_deref(),
    ]
    .into_iter()
    .flatten()
    .find_map(|name| {
        let text: String = name
            .chars()
            .filter(|character| !character.is_control())
            .skip_while(|character| character.is_whitespace())
            .take(MAX_LABEL_CHARS)
            .collect();
        (!text.is_empty()).then_some(text)
    })
}

pub(super) fn context_sources(sources: Vec<ShareableScreenSource>) -> Vec<ScreenContextSource> {
    sources
        .into_iter()
        .filter_map(|source| {
            let is_display = matches!(source.id, ScreenSourceId::Display { .. });
            let display_size_points = if is_display {
                Some(whole_point_extents([
                    source.width_points,
                    source.height_points,
                ])?)
            } else {
                None
            };
            Some(ScreenContextSource {
                id: source.id.to_string(),
                label: label(&source).unwrap_or_else(|| {
                    format!("{} × {}", source.width_points, source.height_points)
                }),
                is_display,
                display_size_points,
            })
        })
        .take(MAX_SOURCES)
        .collect()
}

pub(super) fn presentation_windows(sources: Vec<ShareableScreenSource>) -> Vec<PresentationSource> {
    sources
        .into_iter()
        .filter(|source| matches!(source.id, ScreenSourceId::Window { .. }))
        .take(MAX_SOURCES)
        .map(|source| {
            let id = source.id.to_string();
            PresentationSource {
                label: label(&source).unwrap_or_else(|| id.clone()),
                id,
                is_display: false,
            }
        })
        .collect()
}

fn whole_point_extents(native_points: [f64; 2]) -> Option<[u32; 2]> {
    let bounds = f64::from(MIN_REGION_EDGE_POINTS)..=f64::from(u32::MAX);
    native_points
        .iter()
        .all(|points| bounds.contains(points))
        .then(|| native_points.map(|points| points.floor() as u32))
}

pub(super) fn allows_crop(display_size_points: Option<[u32; 2]>, crop: Option<[i32; 4]>) -> bool {
    crop.is_none_or(|crop| {
        let Some([display_width, display_height]) = display_size_points else {
            return false;
        };
        // Widen first so rejected IPC coordinates cannot overflow their sums.
        let [x, y, width, height] = crop.map(i64::from);
        x >= 0
            && y >= 0
            && width >= i64::from(MIN_REGION_EDGE_POINTS)
            && height >= i64::from(MIN_REGION_EDGE_POINTS)
            && x + width <= i64::from(display_width)
            && y + height <= i64::from(display_height)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_extents_stay_in_logical_points_and_round_inward() {
        assert_eq!(whole_point_extents([1512.75, 982.5]), Some([1512, 982]));
        assert_eq!(whole_point_extents([f64::NAN, 982.0]), None);
        assert_eq!(whole_point_extents([1512.0, f64::INFINITY]), None);
        assert_eq!(whole_point_extents([7.99, 982.0]), None);
    }

    #[test]
    fn a_crop_requires_a_display_and_fits_entirely_inside_its_listed_extents() {
        let display = Some([1512, 982]);
        assert!(allows_crop(None, None));
        assert!(allows_crop(display, None));
        assert!(allows_crop(display, Some([1504, 974, 8, 8])));
        assert!(allows_crop(display, Some([0, 0, 1512, 982])));
        assert!(!allows_crop(None, Some([0, 0, 8, 8])));
        assert!(!allows_crop(display, Some([-1, 0, 8, 8])));
        assert!(!allows_crop(display, Some([0, 0, 7, 8])));
        assert!(!allows_crop(display, Some([1505, 974, 8, 8])));
        assert!(!allows_crop(display, Some([0, 975, 8, 8])));
        assert!(!allows_crop(display, Some([i32::MAX, 0, i32::MAX, 8])));
    }

    #[test]
    fn both_pickers_replace_control_only_titles_with_the_application_name() {
        let source = ShareableScreenSource {
            id: ScreenSourceId::Window {
                owner_pid: 42,
                window_id: 7,
            },
            application_name: Some("Editor".into()),
            window_title: Some("\u{01}\u{1b}".into()),
            width_points: 800.0,
            height_points: 600.0,
        };
        assert_eq!(context_sources(vec![source.clone()])[0].label, "Editor");
        assert_eq!(presentation_windows(vec![source])[0].label, "Editor");
    }

    #[test]
    fn presentation_excludes_displays_before_limiting_the_window_list() {
        let display = ShareableScreenSource {
            id: ScreenSourceId::Display { display_id: 1 },
            application_name: None,
            window_title: None,
            width_points: 1920.0,
            height_points: 1080.0,
        };
        let window = ShareableScreenSource {
            id: ScreenSourceId::Window {
                owner_pid: 42,
                window_id: 7,
            },
            window_title: Some(format!("\n  {}", "Ж".repeat(250))),
            ..display.clone()
        };
        let mut sources = vec![display; MAX_SOURCES];
        sources.push(window);
        let context = context_sources(sources.clone());
        assert_eq!(context.len(), MAX_SOURCES);
        assert_eq!(context[0].display_size_points, Some([1920, 1080]));
        assert_eq!(context[0].label, "1920 × 1080");
        let windows = presentation_windows(sources);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].id, "window:42:7");
        assert_eq!(windows[0].label, "Ж".repeat(MAX_LABEL_CHARS));
    }
}
