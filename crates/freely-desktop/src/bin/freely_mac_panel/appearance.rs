use crate::Message;
use block2::RcBlock;
use freely_desktop::backdrop::Shade;
use freely_desktop::horizon::{self, Phase};
use freely_desktop::theme::{motion, Theme};
use freely_mac_host::protocol::MeetingLanguage;
use freely_platform_mac::panel::{
    query_accessibility_display_prefs, set_panel_glass, set_panel_light, Band, Glass, Reach, Tint,
};
use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_app_kit::{
    NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSWindow,
    NSWorkspace, NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification,
};
use objc2_foundation::{MainThreadMarker, NSArray, NSNotification, NSNotificationCenter};
use std::cell::Cell;
use std::ptr::NonNull;
use tokio::sync::mpsc::UnboundedSender;

const PREVIEW_OPACITY: f64 = freely_storage::DEFAULT_PANEL_OPACITY;
pub(super) use freely_desktop::page::PANEL_INSET;
pub(super) const PANEL_GAP: f32 = 12.0;
pub(super) const HEADER_HEIGHT: f32 = 26.0;
pub(super) const EDITOR_HEIGHT: f64 = 62.0;
/// The column beside the native question editor, in points at 100%. Its one
/// button stays clear of the editor's scroller. The Russian words are longer,
/// and with very large text the question needs their room more.
pub(super) fn question_actions(language: MeetingLanguage, scale: f32) -> f32 {
    if language == MeetingLanguage::Russian && scale <= 1.5 {
        144.0
    } else {
        112.0
    }
}
pub(super) const NARROW_WIDTH: f32 = 440.0;
// Native inputs and their GPUI placeholder rows must share these dimensions.
pub(super) const ENDPOINT_FIELD_HEIGHT: f32 = 30.0;
pub(super) const ENDPOINT_LABEL_WIDTH: f32 = 142.0;
pub(super) const DEFAULT_REM: f32 = 16.0;

pub(super) fn scaled_length(points: f32) -> gpui::Rems {
    gpui::rems(points / DEFAULT_REM)
}

#[derive(Clone, Copy, PartialEq)]
struct Appearance {
    dark: bool,
    contrast: bool,
    force_solid: bool,
    reduce_motion: bool,
    opacity: f64,
}

thread_local! {
    // One desktop panel is mounted in this helper, with all renders on the main thread.
    static APPEARANCE: Cell<Option<Appearance>> = const { Cell::new(None) };
}

impl Appearance {
    fn theme(self) -> Theme {
        Theme::new(
            self.dark,
            self.contrast,
            self.opacity,
            self.force_solid,
            self.reduce_motion,
        )
        .on_native_glass()
    }
}

fn current() -> Appearance {
    APPEARANCE.with(|current| {
        current.get().unwrap_or(Appearance {
            dark: true,
            contrast: false,
            force_solid: false,
            reduce_motion: false,
            opacity: PREVIEW_OPACITY,
        })
    })
}

/// The shared theme for the current appearance and accessibility settings.
pub(super) fn theme() -> Theme {
    current().theme()
}

pub(super) fn refresh(window: &NSWindow, saved: Option<f64>) -> bool {
    let preferences = query_accessibility_display_prefs();
    // Rank the base tones through AppKit, including the high-contrast Aqua variants.
    let names = unsafe { [NSAppearanceNameAqua, NSAppearanceNameDarkAqua] };
    let matched = window
        .effectiveAppearance()
        .bestMatchFromAppearancesWithNames(&NSArray::from_slice(&names));
    let force_solid = preferences.increase_contrast || preferences.reduce_transparency;
    let appearance = Appearance {
        dark: matched.as_deref() == Some(names[1]),
        contrast: preferences.increase_contrast,
        force_solid,
        reduce_motion: preferences.reduce_motion,
        opacity: effective_opacity(saved, force_solid),
    };
    let changed = APPEARANCE.with(|current| current.replace(Some(appearance)) != Some(appearance));
    if changed {
        LANDSCAPE.with(|drawn| drawn.set(None));
    }
    changed
}

/// Whether macOS asks for a solid panel, whatever Freely's own setting says.
pub(super) fn force_solid() -> bool {
    current().force_solid
}

/// The glass behind the panel: where its waterline lies and what the light
/// is doing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Landscape {
    pub phase: Phase,
    /// Points from the foot of the panel to the waterline.
    pub water: f32,
}

thread_local! {
    /// What the panel's native glass shows now.
    static LANDSCAPE: Cell<Option<Landscape>> = const { Cell::new(None) };
}

/// Brings the glass behind the panel up to date. A new waterline or theme
/// redraws it at once; a new phase only moves the light.
pub(super) fn show_landscape(window: &NSWindow, next: Landscape, mtm: MainThreadMarker) {
    let drawn = LANDSCAPE.with(|drawn| drawn.replace(Some(next)));
    if drawn == Some(next) {
        return;
    }
    let theme = theme();
    let daylight = next.phase.daylight();
    let strengths = [daylight.sky, daylight.warm, daylight.water].map(f64::from);
    if drawn.is_some_and(|drawn| drawn.water == next.water) {
        let seconds = if theme.reduce_motion {
            0.
        } else {
            motion::DAWN as f64 / 1000.
        };
        set_panel_light(window, &strengths, seconds);
        return;
    }
    let scene = theme.scene();
    let above = |shade: Shade, height: f32| Band {
        reach: Reach::Above(f64::from(height)),
        top: tint(shade.at(0.)),
        foot: tint(shade),
    };
    let sky = [above(scene.sky, horizon::SKY)];
    let warm = [
        above(scene.dusk, horizon::SKY),
        above(scene.dawn, horizon::DAWN),
        above(scene.first_light, horizon::FIRST_LIGHT),
    ];
    let water = [Band {
        reach: Reach::Below,
        top: tint(scene.water[0]),
        foot: tint(scene.water[1]),
    }];
    let lights: [&[Band]; 3] = [&sky, &warm, &water];
    set_panel_glass(
        window,
        &Glass {
            canvas: theme.palette.canvas,
            opacity: f64::from(theme.backdrop.fill.a),
            waterline: f64::from(next.water),
            // High contrast draws its own flat page and a plain line.
            lights: if theme.contrast { &[] } else { &lights },
        },
        mtm,
    );
    set_panel_light(window, &strengths, 0.);
}

fn tint(shade: Shade) -> Tint {
    Tint {
        color: shade.color,
        alpha: f64::from(shade.alpha),
    }
}

/// A plain page, for Settings: long reading needs no desktop behind it.
pub(super) fn apply_page(window: &NSWindow, mtm: MainThreadMarker) {
    set_panel_glass(
        window,
        &Glass {
            canvas: theme().palette.canvas,
            opacity: 1.,
            waterline: 0.,
            lights: &[],
        },
        mtm,
    );
}

fn effective_opacity(saved: Option<f64>, force_solid: bool) -> f64 {
    if force_solid {
        return 1.0;
    }
    saved
        .filter(|opacity| (0.35..=1.0).contains(opacity))
        .unwrap_or(PREVIEW_OPACITY)
}

#[test]
fn system_opacity_override_preserves_the_saved_backdrop() {
    let saved = Some(0.35);
    let selected = |force_solid| Appearance {
        dark: false,
        contrast: false,
        force_solid,
        reduce_motion: false,
        opacity: effective_opacity(saved, force_solid),
    };
    // The saved 35% stays saved, but words keep the lightest choice's tint.
    let lightest = freely_storage::DEFAULT_PANEL_OPACITY as f32;
    assert_eq!(selected(false).opacity, 0.35);
    assert_eq!(selected(false).theme().backdrop.fill.a, lightest);
    assert_eq!(selected(true).theme().backdrop.fill.a, 1.);
    assert_eq!(selected(false).theme().backdrop.fill.a, lightest);
}

pub(super) struct DisplayOptionsWatch {
    center: Retained<NSNotificationCenter>,
    observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

impl DisplayOptionsWatch {
    pub fn start(send: UnboundedSender<Message>) -> Self {
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        let callback = RcBlock::new(move |_: NonNull<NSNotification>| {
            let _ = send.send(Message::RefreshAppearance);
        });
        // The observer only sends a message. AppKit reads and mutations stay in the panel loop.
        let observer = unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification),
                None,
                None,
                &callback,
            )
        };
        Self { center, observer }
    }
}

impl Drop for DisplayOptionsWatch {
    fn drop(&mut self) {
        unsafe { self.center.removeObserver(self.observer.as_ref()) };
    }
}
