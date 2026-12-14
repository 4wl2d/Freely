use super::SetupWindow;
use freely_storage::WindowsPanelPosition;
use gpui::{Context, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::Cell;
use std::mem::size_of;
use tokio::sync::mpsc::{Receiver, Sender};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindowRect, IsIconic, IsWindowVisible, IsZoomed, SetWindowPos,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, WM_DISPLAYCHANGE,
    WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_MOVING,
};

pub(super) enum Event {
    Moved(WindowsPanelPosition),
    DisplayChanged,
}

pub(super) struct NativeEvents {
    events: Sender<Event>,
    drag_origin: Cell<Option<WindowsPanelPosition>>,
    moving: Cell<bool>,
}

impl NativeEvents {
    pub(super) fn new(events: Sender<Event>) -> Self {
        Self {
            events,
            drag_origin: Cell::new(None),
            moving: Cell::new(false),
        }
    }

    pub(super) fn cancel_drag(&self) {
        self.drag_origin.set(None);
        self.moving.set(false);
    }

    pub(super) fn on_message(&self, hwnd: HWND, message: u32) {
        let event = match message {
            WM_ENTERSIZEMOVE => {
                self.moving.set(false);
                self.drag_origin.set(if visible_normal(hwnd) {
                    window_rect(hwnd).map(origin)
                } else {
                    None
                });
                return;
            }
            WM_MOVING => {
                self.moving.set(true);
                return;
            }
            WM_EXITSIZEMOVE => {
                let start = self.drag_origin.take();
                if !self.moving.replace(false) || !visible_normal(hwnd) {
                    return;
                }
                let Some((start, end)) = start.zip(window_rect(hwnd).map(origin)) else {
                    return;
                };
                if start == end {
                    return;
                }
                Event::Moved(end)
            }
            WM_DISPLAYCHANGE => {
                self.cancel_drag();
                Event::DisplayChanged
            }
            _ => return,
        };
        let _ = self.events.try_send(event);
    }
}

pub(super) fn observe(window: &Window, cx: &Context<SetupWindow>, mut events: Receiver<Event>) {
    cx.spawn_in(window, async move |view, cx| {
        while let Some(event) = events.recv().await {
            let recovery = view.update_in(cx, |view, window, _| {
                let hwnd = visible_panel(view, window)?;
                let desktop = view.desktop.as_mut()?;
                match event {
                    Event::Moved(position) => {
                        if desktop.meeting.as_ref()?.is_compact()
                            && !desktop.settings.preferences.panel.position_locked
                            && desktop.compact_position != Some(position)
                        {
                            desktop.compact_position = Some(position);
                            if desktop
                                .settings_store
                                .save_windows_panel_position(position)
                                .is_err()
                            {
                                tracing::warn!("Could not save the Windows panel position");
                            }
                        }
                        None
                    }
                    Event::DisplayChanged => Some(hwnd),
                }
            });
            match recovery {
                Ok(Some(hwnd)) => {
                    // SetWindowPos can synchronously dispatch messages back into GPUI.
                    let _ = place_in_work_area(hwnd, None, false);
                }
                Ok(None) => {}
                Err(_) => break,
            }
        }
    })
    .detach();
}

pub(super) fn restore(window: &Window, cx: &Context<SetupWindow>) {
    // Windows GPUI queues resize on the foreground. Apply the origin after
    // that task so the clamp uses the actual dimensions. Expanded panels
    // stay on the current monitor without inheriting a saved compact origin.
    cx.spawn_in(window, async move |view, cx| {
        if let Ok(Some((hwnd, position))) = view.update_in(cx, |view, window, _| {
            let desktop = view.desktop.as_ref()?;
            let position = desktop
                .meeting
                .as_ref()
                .filter(|meeting| meeting.is_compact())
                .and(desktop.compact_position);
            Some((visible_panel(view, window)?, position))
        }) {
            let _ = place_in_work_area(hwnd, position, false);
        }
    })
    .detach();
}

pub(super) fn compact_window(view: &SetupWindow, window: &Window) -> Option<HWND> {
    view.desktop
        .as_ref()?
        .meeting
        .as_ref()
        .filter(|live| live.is_compact())?;
    visible_panel(view, window)
}

fn visible_panel(view: &SetupWindow, window: &Window) -> Option<HWND> {
    if view.display_ui_hidden() || !view.primary_window(window) {
        return None;
    }
    let RawWindowHandle::Win32(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw()
    else {
        return None;
    };
    let hwnd = HWND(handle.hwnd.get() as *mut _);
    visible_normal(hwnd).then_some(hwnd)
}

fn visible_normal(hwnd: HWND) -> bool {
    unsafe {
        IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() && !IsZoomed(hwnd).as_bool()
    }
}

fn window_rect(hwnd: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
    (rect.left < rect.right && rect.top < rect.bottom).then_some(rect)
}

pub(super) fn resize_client_height(hwnd: HWND, height: i32) -> Option<()> {
    if !visible_normal(hwnd) {
        return None;
    }
    let outer = window_rect(hwnd)?;
    let mut client = RECT::default();
    unsafe { GetClientRect(hwnd, &mut client) }.ok()?;
    let client_height = client.bottom - client.top;
    let frame_height = outer.bottom - outer.top - client_height;
    if height <= 0 || client_height <= 0 || frame_height < 0 {
        return None;
    }
    if height != client_height {
        unsafe {
            SetWindowPos(
                hwnd,
                None,
                0,
                0,
                outer.right - outer.left,
                height + frame_height,
                SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOZORDER,
            )
        }
        .ok()?;
    }
    Some(())
}

fn origin(rect: RECT) -> WindowsPanelPosition {
    WindowsPanelPosition {
        x: rect.left,
        y: rect.top,
    }
}

fn clamp(origin: WindowsPanelPosition, bounds: RECT, work: RECT) -> WindowsPanelPosition {
    let width = bounds.right.saturating_sub(bounds.left);
    let height = bounds.bottom.saturating_sub(bounds.top);
    WindowsPanelPosition {
        x: origin
            .x
            .clamp(work.left, work.right.saturating_sub(width).max(work.left)),
        y: origin
            .y
            .clamp(work.top, work.bottom.saturating_sub(height).max(work.top)),
    }
}

fn fit_size(bounds: RECT, work: RECT) -> (i32, i32) {
    (
        bounds
            .right
            .saturating_sub(bounds.left)
            .min(work.right.saturating_sub(work.left)),
        bounds
            .bottom
            .saturating_sub(bounds.top)
            .min(work.bottom.saturating_sub(work.top)),
    )
}

/// All geometry is read in the native, per-monitor-DPI-aware window thread.
/// Only an explicit display-share Show may request visibility here.
pub(super) fn place_in_work_area(
    hwnd: HWND,
    requested: Option<WindowsPanelPosition>,
    show: bool,
) -> Option<()> {
    let mut bounds = window_rect(hwnd)?;
    let monitor = unsafe {
        match requested {
            Some(position) => {
                // The current window size may reflect a different monitor's DPI.
                MonitorFromPoint(
                    POINT {
                        x: position.x,
                        y: position.y,
                    },
                    MONITOR_DEFAULTTONEAREST,
                )
            }
            None => MonitorFromRect(&bounds, MONITOR_DEFAULTTONEAREST),
        }
    };
    let requested = requested.unwrap_or_else(|| origin(bounds));
    let mut monitor_info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if monitor.0.is_null() || !unsafe { GetMonitorInfoW(monitor, &mut monitor_info) }.as_bool() {
        return None;
    }
    for pass in 0..2 {
        let position = clamp(requested, bounds, monitor_info.rcWork);
        let (width, height) = fit_size(bounds, monitor_info.rcWork);
        if width <= 0 || height <= 0 {
            return None;
        }
        let fits = width == bounds.right - bounds.left && height == bounds.bottom - bounds.top;
        let reveal = show && pass == 0;
        let unchanged = position == origin(bounds);
        if unchanged && fits && !reveal {
            break;
        }
        let mut flags = SWP_NOACTIVATE | SWP_NOZORDER;
        if fits {
            flags |= SWP_NOSIZE;
        }
        if reveal {
            flags |= SWP_SHOWWINDOW;
        }
        if unchanged {
            flags |= SWP_NOMOVE;
        }
        unsafe { SetWindowPos(hwnd, None, position.x, position.y, width, height, flags) }.ok()?;
        if pass == 0 {
            // A move across displays can synchronously change the window DPI.
            bounds = window_rect(hwnd)?;
        }
    }
    Some(())
}

#[test]
fn expanding_on_a_smaller_monitor_preserves_a_reachable_title_bar() {
    let bounds = RECT {
        left: -1200,
        top: 470,
        right: 100,
        bottom: 1370,
    };
    let work = RECT {
        left: 0,
        top: 32,
        right: 1024,
        bottom: 768,
    };
    assert_eq!(fit_size(bounds, work), (1024, 736));
    assert_eq!(
        clamp(origin(bounds), bounds, work),
        WindowsPanelPosition { x: 0, y: 32 }
    );
}

#[test]
fn clamps_to_a_negative_origin_monitor_work_area() {
    let bounds = RECT {
        left: 0,
        top: 0,
        right: 600,
        bottom: 180,
    };
    let work = RECT {
        left: -1920,
        top: -50,
        right: 0,
        bottom: 1030,
    };
    assert_eq!(
        clamp(WindowsPanelPosition { x: -25, y: 1020 }, bounds, work),
        WindowsPanelPosition { x: -600, y: 850 }
    );
    assert_eq!(
        clamp(WindowsPanelPosition { x: -900, y: 0 }, bounds, work),
        WindowsPanelPosition { x: -900, y: 0 }
    );
}
