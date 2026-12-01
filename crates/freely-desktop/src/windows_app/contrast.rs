use super::{close_trace, SetupWindow};
use gpui::{App, Context, Global, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::Cell;
use std::mem::size_of;
use std::rc::Rc;
use tokio::sync::mpsc;
use windows::Win32::Foundation::{LocalFree, HLOCAL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetSysColor, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT,
};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SIZE_MINIMIZED, SPI_GETHIGHCONTRAST, WM_NCDESTROY, WM_SETTINGCHANGE,
    WM_SHOWWINDOW, WM_SIZE, WM_SYSCOLORCHANGE, WM_THEMECHANGED,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Palette {
    pub(super) background: u32,
    pub(super) text: u32,
    pub(super) highlight: u32,
    pub(super) highlight_text: u32,
}

struct SystemContrast(Option<Palette>);

impl Global for SystemContrast {}

impl Palette {
    pub(super) fn current(cx: &App) -> Option<Self> {
        cx.try_global::<SystemContrast>()
            .and_then(|contrast| contrast.0)
    }

    fn read() -> Option<Self> {
        let mut mode = HIGHCONTRASTW {
            cbSize: size_of::<HIGHCONTRASTW>() as u32,
            ..Default::default()
        };
        let result = unsafe {
            SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                mode.cbSize,
                Some((&raw mut mode).cast()),
                Default::default(),
            )
        };
        if !mode.lpszDefaultScheme.is_null() {
            // The system allocates the returned scheme even though we only need the flags.
            let _ = unsafe { LocalFree(Some(HLOCAL(mode.lpszDefaultScheme.0.cast()))) };
        }
        result.ok()?;
        if !mode.dwFlags.contains(HCF_HIGHCONTRASTON) {
            return None;
        }
        Some(unsafe {
            Self {
                background: rgb_from_colorref(GetSysColor(COLOR_WINDOW)),
                text: rgb_from_colorref(GetSysColor(COLOR_WINDOWTEXT)),
                highlight: rgb_from_colorref(GetSysColor(COLOR_HIGHLIGHT)),
                highlight_text: rgb_from_colorref(GetSysColor(COLOR_HIGHLIGHTTEXT)),
            }
        })
    }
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
fn win32_colorref_uses_red_in_the_low_byte() {
    assert_eq!(rgb_from_colorref(0x563412), 0x123456);
    assert_eq!(rgb_from_colorref(0x00ff00), 0x00ff00);
}
