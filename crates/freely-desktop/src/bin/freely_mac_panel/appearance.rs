use crate::run::Message;
use block2::RcBlock;
use freely_platform_mac::panel::{
    query_accessibility_display_prefs, set_floating_panel_background,
};
use gpui::{point, prelude::*, px, rgb, rgba, BoxShadow, Div, Rgba, Stateful};
use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_app_kit::{
    NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSColor, NSWindow,
    NSWorkspace, NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification,
};
use objc2_foundation::{MainThreadMarker, NSArray, NSNotification, NSNotificationCenter};
use std::cell::Cell;
use std::ptr::NonNull;
use tokio::sync::mpsc::UnboundedSender;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Appearance {
    dark: bool,
    contrast: bool,
    translucent: bool,
}

thread_local! {
    // One desktop panel is mounted in this helper, with all renders on the main thread.
    static APPEARANCE: Cell<Option<Appearance>> = const { Cell::new(None) };
}

#[derive(Clone, Copy)]
pub(super) struct Colors {
    pub panel: u32,
    pub foreground: u32,
    pub muted: u32,
    pub danger: u32,
    pub editor: u32,
    pub focus: u32,
    control: u32,
    selected: u32,
    hover: u32,
    outline: u32,
    translucent: bool,
}

impl Appearance {
    fn colors(self) -> Colors {
        let (panel, foreground, muted, danger, editor, focus, control, selected, hover, outline) =
            match (self.dark, self.contrast) {
                (true, true) => (
                    0x111214, 0xffffff, 0xe0e7f3, 0xffc1b4, 0x24262a, 0x9ccaff, 0x24262a, 0x203458,
                    0x2a3c57, 0x9aa6b6,
                ),
                (true, false) => (
                    0x1c1d20, 0xf2f4f8, 0xb9c5dc, 0xffbead, 0x26282d, 0x91bdff, 0x2d2e34, 0x344867,
                    0x3a3e48, 0x000000,
                ),
                (false, true) => (
                    0xffffff, 0x070a10, 0x303847, 0x721b0e, 0xf0f2f8, 0x003c8f, 0xf0f2f8, 0xd8e7ff,
                    0xdbe7fa, 0x59647a,
                ),
                (false, false) => (
                    0xf3f5f9, 0x141923, 0x435169, 0x9e261b, 0xe9edf5, 0x1455aa, 0xe4e9f2, 0xd6e6ff,
                    0xd6e1f5, 0x000000,
                ),
            };
        Colors {
            panel,
            foreground,
            muted,
            danger,
            editor,
            focus,
            control,
            selected,
            hover,
            outline,
            translucent: self.translucent,
        }
    }
}

pub(super) fn colors() -> Colors {
    APPEARANCE.with(|current| {
        current
            .get()
            .unwrap_or(Appearance {
                dark: true,
                contrast: false,
                translucent: true,
            })
            .colors()
    })
}

impl Colors {
    pub fn panel_fill(self) -> Rgba {
        let alpha = if self.translucent { 0xd9 } else { 0xff };
        rgba((self.panel << 8) | alpha)
    }

    pub fn style_control(self, control: Stateful<Div>, selected: bool) -> Stateful<Div> {
        let outline = if selected {
            rgb(self.focus)
        } else if self.outline != 0 {
            rgb(self.outline)
        } else {
            rgba(0)
        };
        control
            .bg(rgb(if selected {
                self.selected
            } else {
                self.control
            }))
            .border_1()
            .border_color(outline)
            .hover(|style| style.bg(rgb(if selected { self.selected } else { self.hover })))
            .focus(|style| style.shadow(self.focus_ring()))
    }

    pub fn focus_ring(self) -> Vec<BoxShadow> {
        vec![BoxShadow {
            color: rgb(self.focus).into(),
            offset: point(px(0.0), px(0.0)),
            blur_radius: px(0.0),
            spread_radius: px(2.0),
        }]
    }
}

pub(super) fn refresh(window: &NSWindow, mtm: MainThreadMarker) -> bool {
    let preferences = query_accessibility_display_prefs();
    // Rank the base tones through AppKit, including the high-contrast Aqua variants.
    let names = unsafe { [NSAppearanceNameAqua, NSAppearanceNameDarkAqua] };
    let matched = window
        .effectiveAppearance()
        .bestMatchFromAppearancesWithNames(&NSArray::from_slice(&names));
    let appearance = Appearance {
        dark: matched.as_deref() == Some(names[1]),
        contrast: preferences.increase_contrast,
        translucent: !preferences.increase_contrast && !preferences.reduce_transparency,
    };
    let changed = APPEARANCE.with(|current| current.replace(Some(appearance)) != Some(appearance));
    if changed {
        let color = appearance.colors().panel;
        let component = |shift: u32| f64::from((color >> shift) & 0xff) / 255.0;
        let background = NSColor::colorWithSRGBRed_green_blue_alpha(
            component(16),
            component(8),
            component(0),
            1.0,
        );
        set_floating_panel_background(window, appearance.translucent, &background, mtm);
    }
    changed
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
