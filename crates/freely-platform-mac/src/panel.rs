use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject};
use objc2::MainThreadOnly;
use objc2_app_kit::{
    NSAnimatablePropertyContainer, NSAnimationContext, NSApplication,
    NSApplicationActivationPolicy, NSApplicationDidBecomeActiveNotification,
    NSAutoresizingMaskOptions, NSColor, NSPanel, NSRunningApplication, NSScreen,
    NSUserInterfaceItemIdentification, NSView, NSVisualEffectBlendingMode, NSVisualEffectMaterial,
    NSVisualEffectState, NSVisualEffectView, NSWindow, NSWindowCollectionBehavior,
    NSWindowDidBecomeKeyNotification, NSWindowOrderingMode, NSWindowStyleMask, NSWorkspace,
};
use objc2_core_foundation::{CFRetained, CFUUID};
use objc2_foundation::{
    ns_string, MainThreadMarker, NSArray, NSNotification, NSNotificationCenter, NSNumber, NSPoint,
    NSRect, NSSize, NSString,
};
use objc2_quartz_core::CAGradientLayer;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub const FLOATING_WINDOW_LEVEL: isize = 3; // kCGFloatingWindowLevel

pub(crate) fn native_display_id(screen: &NSScreen) -> Option<u32> {
    Some(
        screen
            .deviceDescription()
            .objectForKey(ns_string!("NSScreenNumber"))?
            .downcast::<NSNumber>()
            .ok()?
            .unsignedIntValue(),
    )
}

/// Match a placement across display reconnects and system restarts.
pub fn panel_display_identity(screen: &NSScreen) -> Option<(u32, Option<String>)> {
    #[link(name = "ColorSync", kind = "framework")]
    unsafe extern "C" {
        fn CGDisplayCreateUUIDFromDisplayID(display_id: u32) -> Option<NonNull<CFUUID>>;
    }

    let display_id = native_display_id(screen)?;
    // ColorSync creates a retained CFUUID for an active display, or returns null.
    let uuid = unsafe { CGDisplayCreateUUIDFromDisplayID(display_id) }
        .map(|uuid| unsafe { CFRetained::from_raw(uuid) })
        .and_then(|uuid| CFUUID::new_string(None, Some(&uuid)))
        .map(|uuid| uuid.to_string());
    Some((display_id, uuid))
}

/// Physical macOS virtual key codes (ANSI layout positions, invariant across Russian/other layouts).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhysicalKey {
    K,
    Comma,
    LeftBracket,
    W,
    A,
    C,
    V,
    X,
    Z,
    Space,
    Return,
    Escape,
}

impl PhysicalKey {
    pub fn from_macos_keycode(keycode: u16) -> Option<Self> {
        match keycode {
            40 => Some(Self::K),
            43 => Some(Self::Comma),
            33 => Some(Self::LeftBracket),
            13 => Some(Self::W),
            0 => Some(Self::A),
            8 => Some(Self::C),
            9 => Some(Self::V),
            7 => Some(Self::X),
            6 => Some(Self::Z),
            49 => Some(Self::Space),
            36 => Some(Self::Return),
            53 => Some(Self::Escape),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct AccessibilityDisplayPrefs {
    pub increase_contrast: bool,
    pub reduce_transparency: bool,
    pub reduce_motion: bool,
}

pub fn query_accessibility_display_prefs() -> AccessibilityDisplayPrefs {
    let ws = NSWorkspace::sharedWorkspace();
    AccessibilityDisplayPrefs {
        increase_contrast: ws.accessibilityDisplayShouldIncreaseContrast(),
        reduce_transparency: ws.accessibilityDisplayShouldReduceTransparency(),
        reduce_motion: ws.accessibilityDisplayShouldReduceMotion(),
    }
}

pub fn set_accessory_activation_policy(mtm: MainThreadMarker) {
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
}

pub fn frontmost_app_pid() -> Option<i32> {
    let ws = NSWorkspace::sharedWorkspace();
    let app = ws.frontmostApplication()?;
    Some(app.processIdentifier())
}

pub fn is_current_app_active(mtm: MainThreadMarker) -> bool {
    let app = NSApplication::sharedApplication(mtm);
    app.isActive()
}

/// Records transient focus changes that polling between passive updates can miss.
pub struct PassiveFocusWatch {
    center: Retained<NSNotificationCenter>,
    observers: [Retained<ProtocolObject<dyn NSObjectProtocol>>; 2],
    app_became_active: Arc<AtomicBool>,
    window_became_key: Arc<AtomicBool>,
}

impl PassiveFocusWatch {
    pub fn start() -> Self {
        let center = NSNotificationCenter::defaultCenter();
        let app_became_active = Arc::new(AtomicBool::new(false));
        let window_became_key = Arc::new(AtomicBool::new(false));
        let record = |flag: Arc<AtomicBool>| {
            RcBlock::new(move |_: NonNull<NSNotification>| flag.store(true, Ordering::Relaxed))
        };
        // The notifications are local to this process and the blocks only update atomics.
        let observers = unsafe {
            [
                center.addObserverForName_object_queue_usingBlock(
                    Some(NSApplicationDidBecomeActiveNotification),
                    None,
                    None,
                    &record(app_became_active.clone()),
                ),
                center.addObserverForName_object_queue_usingBlock(
                    Some(NSWindowDidBecomeKeyNotification),
                    None,
                    None,
                    &record(window_became_key.clone()),
                ),
            ]
        };
        Self {
            center,
            observers,
            app_became_active,
            window_became_key,
        }
    }

    pub fn app_became_active(&self) -> bool {
        self.app_became_active.load(Ordering::Relaxed)
    }

    pub fn window_became_key(&self) -> bool {
        self.window_became_key.load(Ordering::Relaxed)
    }
}

impl Drop for PassiveFocusWatch {
    fn drop(&mut self) {
        for observer in &self.observers {
            unsafe { self.center.removeObserver(observer.as_ref()) };
        }
    }
}

pub fn restore_frontmost_app(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) {
        return app.activateWithOptions(objc2_app_kit::NSApplicationActivationOptions::empty());
    }
    false
}

/// Configures an `NSWindow` (or GPUI `WindowKind::PopUp` `NSPanel`) for Freely's strict
/// passive non-activating floating panel contract:
/// - Floating window level
/// - Visible across all Spaces + fullscreen auxiliary
/// - Does not activate the application on passive orderFrontRegardless
/// - Becomes key only when clicked/needed (`becomesKeyOnlyIfNeeded = true` on NSPanel)
/// - Plain glass behind the content (see [`set_panel_glass`]), respecting system
///   Increase Contrast and Reduce Transparency
pub fn configure_floating_panel(
    window: &NSWindow,
    translucent_background: bool,
    mtm: MainThreadMarker,
) {
    let prefs = query_accessibility_display_prefs();

    let mut mask = window.styleMask();
    mask |= NSWindowStyleMask::NonactivatingPanel;
    window.setStyleMask(mask);
    window.setLevel(FLOATING_WINDOW_LEVEL);
    window.setHidesOnDeactivate(false);
    window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary,
    );

    // If this NSWindow is actually an NSPanel (as GPUI WindowKind::PopUp creates),
    // enable becomesKeyOnlyIfNeeded and floatingPanel.
    let obj: &AnyObject = window;
    if let Some(panel) = obj.downcast_ref::<NSPanel>() {
        panel.setFloatingPanel(true);
        panel.setBecomesKeyOnlyIfNeeded(true);
    }

    if prefs.reduce_motion {
        window.setAnimationBehavior(objc2_app_kit::NSWindowAnimationBehavior::None);
    }

    let clear = translucent_background && !prefs.reduce_transparency && !prefs.increase_contrast;
    set_panel_glass(
        window,
        &Glass {
            canvas: 0x1c1d20,
            opacity: if clear { 0.76 } else { 1. },
            waterline: 0.,
            lights: &[],
        },
        mtm,
    );
}

/// A colour with its strength.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tint {
    pub color: u32,
    pub alpha: f64,
}

/// Where a band of light lies.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reach {
    /// From the waterline up, for this many points.
    Above(f64),
    /// From the waterline to the foot of the panel.
    Below,
}

/// Light that fades from the top of a band to its foot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Band {
    pub reach: Reach,
    pub top: Tint,
    pub foot: Tint,
}

/// The material behind a window's content: a full blur of the desktop, the
/// canvas colour over it, and lights around a waterline that keeps its
/// distance from the foot of the window. Each light is a group of bands that
/// brighten and fade together with [`set_panel_light`].
///
/// AppKit composites it, so the content above can use see-through layers.
/// GPUI itself adds the alpha of stacked layers and cannot draw this.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glass<'a> {
    pub canvas: u32,
    pub opacity: f64,
    pub waterline: f64,
    pub lights: &'a [&'a [Band]],
}

fn srgb(tint: Tint) -> Retained<NSColor> {
    let part = |shift: u32| f64::from((tint.color >> shift) & 0xff) / 255.;
    NSColor::colorWithSRGBRed_green_blue_alpha(part(16), part(8), part(0), tint.alpha)
}

/// A view that draws one vertical fade and stretches with the window.
fn fade_view(frame: NSRect, top: Tint, foot: Tint, mtm: MainThreadMarker) -> Retained<NSView> {
    let colors = [srgb(top).CGColor(), srgb(foot).CGColor()];
    let colors: [&AnyObject; 2] = [colors[0].as_ref(), colors[1].as_ref()];
    let layer = CAGradientLayer::new();
    // Both entries are CGColors, as the layer requires.
    unsafe { layer.setColors(Some(&NSArray::from_slice(&colors))) };
    layer.setStartPoint(NSPoint::new(0.5, 1.));
    layer.setEndPoint(NSPoint::new(0.5, 0.));
    let view = NSView::initWithFrame(NSView::alloc(mtm), frame);
    view.setLayer(Some(&layer));
    view.setWantsLayer(true);
    view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
    view
}

/// Replaces the material behind the window's content without changing the
/// window's level, focus or ordering. Every light starts at full strength.
pub fn set_panel_glass(window: &NSWindow, glass: &Glass, mtm: MainThreadMarker) {
    let clear = glass.opacity < 1.;
    window.setOpaque(!clear);
    if clear {
        window.setBackgroundColor(Some(&NSColor::clearColor()));
    } else {
        window.setBackgroundColor(Some(&srgb(Tint {
            color: glass.canvas,
            alpha: 1.,
        })));
    }
    let Some(content) = window.contentView() else {
        return;
    };
    for view in glass_views(&content) {
        view.removeFromSuperview();
    }
    let bounds: NSRect = content.bounds();
    let fills =
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable;
    let mut views: Vec<Retained<NSView>> = Vec::new();
    if clear {
        let blur: Retained<NSVisualEffectView> =
            NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), bounds);
        blur.setMaterial(NSVisualEffectMaterial::HUDWindow);
        blur.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
        blur.setState(NSVisualEffectState::Active);
        blur.setAutoresizingMask(fills);
        blur.setIdentifier(Some(ns_string!("freely.glass.blur")));
        views.push(Retained::into_super(blur));
        let tint = Tint {
            color: glass.canvas,
            alpha: glass.opacity,
        };
        let canvas = fade_view(bounds, tint, tint, mtm);
        canvas.setAutoresizingMask(fills);
        canvas.setIdentifier(Some(ns_string!("freely.glass.canvas")));
        views.push(canvas);
    }
    for (index, light) in glass.lights.iter().enumerate() {
        let group = NSView::initWithFrame(NSView::alloc(mtm), bounds);
        group.setWantsLayer(true);
        // The bands keep their distance from the foot of the window, so the
        // group itself grows only at its top.
        group.setAutoresizingMask(fills);
        group.setIdentifier(Some(&light_name(index)));
        for band in *light {
            let (foot, height) = match band.reach {
                Reach::Above(height) => (glass.waterline, height),
                Reach::Below => (0., glass.waterline),
            };
            let frame = NSRect::new(
                NSPoint::new(0., foot),
                NSSize::new(bounds.size.width, height),
            );
            let view = fade_view(frame, band.top, band.foot, mtm);
            view.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable
                    | NSAutoresizingMaskOptions::ViewMaxYMargin,
            );
            group.addSubview(&view);
        }
        views.push(group);
    }
    // Behind GPUI's Metal view, so a snapshot of the content excludes them.
    let first = content.subviews().firstObject();
    for view in &views {
        match &first {
            Some(first) => content.addSubview_positioned_relativeTo(
                view,
                NSWindowOrderingMode::Below,
                Some(first),
            ),
            None => content.addSubview(view),
        }
    }
}

/// Brightens or fades each light of the glass, in the order it was given,
/// over `seconds`. AppKit animates it, so the content draws no frames.
pub fn set_panel_light(window: &NSWindow, strengths: &[f64], seconds: f64) {
    let Some(content) = window.contentView() else {
        return;
    };
    let views = glass_views(&content);
    NSAnimationContext::beginGrouping();
    NSAnimationContext::currentContext().setDuration(seconds.max(0.));
    for (index, strength) in strengths.iter().enumerate() {
        let name = light_name(index);
        let light = views
            .iter()
            .find(|view| view.identifier().as_deref() == Some(&*name));
        if let Some(view) = light {
            let strength = strength.clamp(0., 1.);
            if seconds > 0. {
                view.animator().setAlphaValue(strength);
            } else {
                view.setAlphaValue(strength);
            }
        }
    }
    NSAnimationContext::endGrouping();
}

fn light_name(index: usize) -> Retained<NSString> {
    NSString::from_str(&format!("freely.glass.light.{index}"))
}

fn glass_views(content: &NSView) -> Vec<Retained<NSView>> {
    content
        .subviews()
        .iter()
        .filter(|view| {
            view.identifier()
                .is_some_and(|name| name.to_string().starts_with("freely.glass."))
        })
        .collect()
}

pub fn show_passive(window: &NSWindow) {
    window.orderFrontRegardless();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_keycodes_match_ansi_positions_independent_of_russian_layout() {
        use PhysicalKey::*;
        for (code, expected) in [
            (40, K),
            (43, Comma),
            (33, LeftBracket),
            (13, W),
            (0, A),
            (8, C),
            (9, V),
            (7, X),
            (6, Z),
            (49, Space),
            (36, Return),
            (53, Escape),
        ] {
            assert_eq!(PhysicalKey::from_macos_keycode(code), Some(expected));
        }
        assert_eq!(PhysicalKey::from_macos_keycode(u16::MAX), None);
    }
}
