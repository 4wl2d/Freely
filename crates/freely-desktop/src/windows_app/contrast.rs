use super::{close_trace, SetupWindow};
use freely_desktop::theme::Palette as ThemePalette;
use gpui::{App, Context, Global, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::Cell;
use std::mem::size_of;
use std::rc::Rc;
use tokio::sync::mpsc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetSysColor, COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW,
    COLOR_WINDOWTEXT,
};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SIZE_MINIMIZED, SPI_GETCLIENTAREAANIMATION, SPI_GETHIGHCONTRAST,
    WM_NCDESTROY, WM_SETTINGCHANGE, WM_SHOWWINDOW, WM_SIZE, WM_SYSCOLORCHANGE, WM_THEMECHANGED,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Palette {
    pub(super) background: u32,
    pub(super) text: u32,
    pub(super) highlight: u32,
    pub(super) highlight_text: u32,
    /// The theme's GrayText, for disabled controls.
    pub(super) gray_text: u32,
}

struct SystemContrast(Option<Palette>);

impl Global for SystemContrast {}

impl Palette {
    pub(super) fn current(cx: &App) -> Option<Self> {
        cx.try_global::<SystemContrast>()
            .and_then(|contrast| contrast.0)
    }

    /// The shared theme palette for these system colours, with the theme's
    /// own GrayText for disabled controls.
    pub(super) fn theme_palette(self) -> ThemePalette {
        ThemePalette::system_with_gray(
            self.background,
            self.text,
            self.highlight,
            self.highlight_text,
            self.gray_text,
        )
    }

    fn read() -> Option<Self> {
        let mut mode = HIGHCONTRASTW {
            cbSize: size_of::<HIGHCONTRASTW>() as u32,
            ..Default::default()
        };
        // Windows retains the scheme string between queries. See the WinForms
        // PInvokeCore.SystemParametersInfo wrapper for HIGHCONTRASTW ownership.
        unsafe {
            SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                mode.cbSize,
                Some((&raw mut mode).cast()),
                Default::default(),
            )
        }
        .ok()?;
        if !mode.dwFlags.contains(HCF_HIGHCONTRASTON) {
            return None;
        }
        Some(unsafe {
            Self {
                background: rgb_from_colorref(GetSysColor(COLOR_WINDOW)),
                text: rgb_from_colorref(GetSysColor(COLOR_WINDOWTEXT)),
                highlight: rgb_from_colorref(GetSysColor(COLOR_HIGHLIGHT)),
                highlight_text: rgb_from_colorref(GetSysColor(COLOR_HIGHLIGHTTEXT)),
                gray_text: rgb_from_colorref(GetSysColor(COLOR_GRAYTEXT)),
            }
        })
    }
}

/// Windows "Show animations in Windows" off: motion settles immediately.
pub(super) fn animations_reduced() -> bool {
    let mut enabled = windows::core::BOOL(1);
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut enabled).cast()),
            Default::default(),
        )
    };
    read.is_ok() && !enabled.as_bool()
}

fn rgb_from_colorref(color: u32) -> u32 {
    (color & 0x00ff00) | ((color & 0x0000ff) << 16) | ((color & 0xff0000) >> 16)
}

struct Observer {
    changed: mpsc::Sender<()>,
    installed: Cell<bool>,
    minimized: Cell<bool>,
}

pub(super) fn observe(window: &Window, cx: &mut Context<SetupWindow>) {
    cx.set_global(SystemContrast(Palette::read()));
    let Some(RawWindowHandle::Win32(raw)) = HasWindowHandle::window_handle(window)
        .ok()
        .map(|handle| handle.as_raw())
    else {
        return;
    };
    let hwnd = HWND(raw.hwnd.get() as *mut _);
    let (changed, mut changes) = mpsc::channel(1);
    let state = Rc::new(Observer {
        changed,
        installed: Cell::new(true),
        minimized: Cell::new(false),
    });
    // The subclass retains its reference until the app window is destroyed.
    let native_ref = Rc::into_raw(Rc::clone(&state));
    let id = native_ref as usize;
    if !unsafe { SetWindowSubclass(hwnd, Some(on_message), id, id) }.as_bool() {
        if state.installed.replace(false) {
            unsafe { drop(Rc::from_raw(native_ref)) };
        }
        tracing::warn!("Could not watch Windows contrast settings");
        return;
    }
    cx.spawn_in(window, async move |view, cx| {
        while changes.recv().await.is_some() {
            if view
                .update_in(cx, |view, window, cx| {
                    let current = Palette::read();
                    let palette_changed = current != Palette::current(cx);
                    let visibility_changed = view
                        .accessibility
                        .as_ref()
                        .is_some_and(|accessibility| accessibility.sync_visibility());
                    if palette_changed {
                        cx.set_global(SystemContrast(current));
                    }
                    if palette_changed || visibility_changed {
                        window.refresh();
                    }
                })
                .is_err()
            {
                break;
            }
        }
    })
    .detach();
}

unsafe extern "system" fn on_message(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    close_trace::subclass("contrast", message, "entered");
    let native_ref = data as *const Observer;
    match message {
        WM_NCDESTROY if unsafe { &*native_ref }.installed.replace(false) => {
            let retained = unsafe { Rc::from_raw(native_ref) };
            let _ = unsafe { RemoveWindowSubclass(hwnd, Some(on_message), id) };
            let result = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
            drop(retained);
            close_trace::subclass("contrast", message, "returned");
            return result;
        }
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED | WM_SHOWWINDOW => {
            // Do not reenter GPUI from the window procedure. Coalesce concurrent broadcasts.
            let _ = unsafe { &*native_ref }.changed.try_send(());
        }
        WM_SIZE => {
            let observer = unsafe { &*native_ref };
            let minimized = wparam.0 == SIZE_MINIMIZED as usize;
            if observer.minimized.replace(minimized) != minimized {
                let _ = observer.changed.try_send(());
            }
        }
        _ => {}
    }
    let result = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
    close_trace::subclass("contrast", message, "returned");
    result
}

#[test]
fn the_theme_gives_disabled_controls_the_system_gray_text() {
    let colors = Palette {
        background: 0x000000,
        text: 0xffffff,
        highlight: 0x1aebff,
        highlight_text: 0x000000,
        gray_text: 0x3ff23f,
    };
    let palette = colors.theme_palette();
    assert_eq!(palette.disabled, 0x3ff23f);
    assert_eq!(palette.ink, 0xffffff);
    assert_eq!(palette.canvas, 0x000000);
    assert_eq!(palette.accent_fill, 0x1aebff);
    assert_eq!(palette.on_accent, 0x000000);
}

#[test]
fn win32_colorref_uses_red_in_the_low_byte() {
    assert_eq!(rgb_from_colorref(0x563412), 0x123456);
    assert_eq!(rgb_from_colorref(0x00ff00), 0x00ff00);
}
