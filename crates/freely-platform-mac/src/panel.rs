use block2::RcBlock;
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject};
use objc2::{ClassType, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDidBecomeActiveNotification,
    NSColor, NSPanel, NSRunningApplication, NSScreen, NSUserInterfaceItemIdentification, NSView,
    NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView,
    NSWindow, NSWindowCollectionBehavior, NSWindowDidBecomeKeyNotification, NSWindowStyleMask,
    NSWorkspace,
};
use objc2_core_foundation::{CFRetained, CFUUID};
use objc2_foundation::{
    ns_string, MainThreadMarker, NSNotification, NSNotificationCenter, NSNumber, NSRect,
};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub const FLOATING_WINDOW_LEVEL: isize = 3; // kCGFloatingWindowLevel

/// Match a placement across display reconnects and system restarts.
pub fn panel_display_identity(screen: &NSScreen) -> Option<(u32, Option<String>)> {
    #[link(name = "ColorSync", kind = "framework")]
    unsafe extern "C" {
        fn CGDisplayCreateUUIDFromDisplayID(display_id: u32) -> Option<NonNull<CFUUID>>;
    }

    let display_id = screen
        .deviceDescription()
        .objectForKey(ns_string!("NSScreenNumber"))?
        .downcast::<NSNumber>()
        .ok()?
        .unsignedIntValue();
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
    K,           // keyCode 40 (⌘K Actions)
    Comma,       // keyCode 43 (⌘, Settings)
    LeftBracket, // keyCode 33 (⌘[ Back)
    W,           // keyCode 13 (⌘W Hide)
    A,           // keyCode 0  (⌘A Select All)
    C,           // keyCode 8  (⌘C / ⌘⇧C Copy)
    V,           // keyCode 9  (⌘V Paste)
    X,           // keyCode 7  (⌘X Cut)
    Space,       // keyCode 49
    Return,      // keyCode 36
    Escape,      // keyCode 53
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
            49 => Some(Self::Space),
            36 => Some(Self::Return),
            53 => Some(Self::Escape),
            _ => None,
        }
    }

    pub fn macos_keycode(self) -> u16 {
        match self {
            Self::K => 40,
            Self::Comma => 43,
            Self::LeftBracket => 33,
            Self::W => 13,
            Self::A => 0,
            Self::C => 8,
            Self::V => 9,
            Self::X => 7,
            Self::Space => 49,
            Self::Return => 36,
            Self::Escape => 53,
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
        #[allow(deprecated)]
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
/// - Optional sibling `NSVisualEffectView` (`.hudWindow`, behind-window active blur)
///   respecting system Increase Contrast and Reduce Transparency.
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
    let is_panel: bool = unsafe { msg_send![obj, isKindOfClass: NSPanel::class()] };
    if is_panel {
        unsafe {
            let _: () = msg_send![obj, setFloatingPanel: true];
            let _: () = msg_send![obj, setBecomesKeyOnlyIfNeeded: true];
        }
    }

    if prefs.reduce_motion {
        window.setAnimationBehavior(objc2_app_kit::NSWindowAnimationBehavior::None);
    }

    let graphite = NSColor::colorWithSRGBRed_green_blue_alpha(
        0x1C as f64 / 255.0,
        0x1D as f64 / 255.0,
        0x20 as f64 / 255.0,
        1.0,
    );
    set_floating_panel_background(
        window,
        translucent_background && !prefs.reduce_transparency && !prefs.increase_contrast,
        &graphite,
        mtm,
    );
}

/// Updates the backdrop without changing the window's level, focus, or ordering.
pub fn set_floating_panel_background(
    window: &NSWindow,
    translucent: bool,
    solid_color: &NSColor,
    mtm: MainThreadMarker,
) {
    window.setOpaque(!translucent);
    if translucent {
        window.setBackgroundColor(Some(&NSColor::clearColor()));
    } else {
        window.setBackgroundColor(Some(solid_color));
    }

    let Some(content_view) = window.contentView() else {
        return;
    };
    let identifier = ns_string!("freely.panel.backdrop");
    let subviews = content_view.subviews();
    let current = subviews
        .iter()
        .find(|view| view.identifier().as_deref() == Some(identifier));
    if !translucent {
        if let Some(effect) = current {
            effect.removeFromSuperview();
        }
        return;
    }
    if current.is_some() {
        return;
    }

    let bounds: NSRect = content_view.bounds();
    let effect: Retained<NSVisualEffectView> =
        NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), bounds);
    effect.setIdentifier(Some(identifier));
    effect.setMaterial(NSVisualEffectMaterial::HUDWindow);
    effect.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
    effect.setState(NSVisualEffectState::Active);
    effect.setAutoresizingMask(
        objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable
            | objc2_app_kit::NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    // Insert at index 0 behind GPUI's Metal view as a sibling so Presentation capture
    // can snapshot content excluding the sibling blur.
    if let Some(first) = subviews.firstObject() {
        content_view.addSubview_positioned_relativeTo(
            &effect,
            objc2_app_kit::NSWindowOrderingMode::Below,
            Some(&first),
        );
    } else {
        content_view.addSubview(&effect);
    }
}

pub fn show_passive(window: &NSWindow) {
    window.orderFrontRegardless();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_keycodes_match_ansi_positions_independent_of_russian_layout() {
        // In Russian layout, physical key 40 produces 'л', key 13 produces 'ц', key 8 produces 'с'.
        // Binding by hardware keycode ensures ⌘K / ⌘W / ⌘C / ⌘, / ⌘[ work regardless of active input source.
        assert_eq!(PhysicalKey::from_macos_keycode(40), Some(PhysicalKey::K));
        assert_eq!(PhysicalKey::from_macos_keycode(13), Some(PhysicalKey::W));
        assert_eq!(PhysicalKey::from_macos_keycode(8), Some(PhysicalKey::C));
        assert_eq!(
            PhysicalKey::from_macos_keycode(43),
            Some(PhysicalKey::Comma)
        );
        assert_eq!(
            PhysicalKey::from_macos_keycode(33),
            Some(PhysicalKey::LeftBracket)
        );
    }
}
