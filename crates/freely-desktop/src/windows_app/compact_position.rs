mod guides;

use super::{Desktop, SetupWindow};
use freely_desktop::panel_snap::PanelSnap;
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
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_LBUTTON, VK_MENU};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetCursorPos, GetWindowRect, IsIconic, IsWindowVisible, IsZoomed, SetWindowPos,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, WM_CANCELMODE,
    WM_CAPTURECHANGED, WM_DISPLAYCHANGE, WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_WINDOWPOSCHANGED,
};

pub(super) enum Event {
    Moved(RECT),
    DisplayChanged,
}

pub(super) struct NativeEvents {
    events: Sender<Event>,
    drag_origin: Cell<Option<WindowsPanelPosition>>,
    moving: Cell<bool>,
    snap: Cell<PanelSnap>,
    grab: Cell<Option<(u32, POINT)>>,
    guides: Cell<guides::Guides>,
}

impl NativeEvents {
    pub(super) fn new(events: Sender<Event>) -> Self {
        Self {
            events,
            drag_origin: Cell::new(None),
            moving: Cell::new(false),
            snap: Cell::default(),
            grab: Cell::default(),
            guides: Cell::default(),
        }
    }

    pub(super) fn cancel_drag(&self) {
        self.drag_origin.set(None);
        self.moving.set(false);
        self.end_pointer_tracking();
    }

    fn end_pointer_tracking(&self) {
        self.snap.take();
        self.grab.take();
        self.guides.take();
    }

    pub(super) fn on_moving(&self, hwnd: HWND, bounds: &mut RECT) -> bool {
        if self.drag_origin.get().is_none() {
            return false;
        }
        self.moving.set(true);
        let mut snap = self.snap.take();
        // Early returns (keyboard, Alt, unavailable monitor) drop both strips.
        let mut guides = self.guides.take();
        // Leave keyboard moves alone. For a pointer drag, retain its initial
        // offset so slow movement can escape a guide even if the next native
        // proposal starts from the previously snapped rectangle.
        let mut cursor = POINT::default();
        if unsafe { GetKeyState(i32::from(VK_LBUTTON.0)) } >= 0
            || unsafe { GetCursorPos(&mut cursor) }.is_err()
        {
            return false;
        }
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        let mut grab = self.grab.take();
        *bounds = follow_pointer(&mut grab, *bounds, cursor, dpi);
        self.grab.set(grab);
        // Like Option on macOS, hold Alt to place the panel between guides.
        if unsafe { GetKeyState(i32::from(VK_MENU.0)) } < 0 {
            return true;
        }
        let Some(work) = work_area(*bounds, None) else {
            return true;
        };
        *bounds = snap_rect(&mut snap, *bounds, work, dpi);
        self.snap.set(snap);
        let lines = snap.guides([
            f64::from(bounds.right.saturating_sub(bounds.left)),
            f64::from(bounds.bottom.saturating_sub(bounds.top)),
        ]);
        guides.update(hwnd, lines, work, dpi);
        // Native window calls can synchronously cancel a drag.
        if self.grab.get().is_some() {
            self.guides.set(guides);
        }
        true
    }

    pub(super) fn on_message(&self, hwnd: HWND, message: u32) {
        let event = match message {
            WM_ENTERSIZEMOVE => {
                self.cancel_drag();
                self.drag_origin.set(if visible_normal(hwnd) {
                    window_rect(hwnd).map(origin)
                } else {
                    None
                });
                return;
            }
            WM_EXITSIZEMOVE => {
                let start = self.drag_origin.get();
                let moved = self.moving.get();
                self.cancel_drag();
                if !moved || !visible_normal(hwnd) {
                    return;
                }
                let Some((start, end)) = start.zip(window_rect(hwnd)) else {
                    return;
                };
                if start == origin(end) {
                    return;
                }
                Event::Moved(end)
            }
            WM_CAPTURECHANGED | WM_CANCELMODE => {
                // Capture may end before WM_EXITSIZEMOVE reports the final frame.
                self.end_pointer_tracking();
                return;
            }
            WM_WINDOWPOSCHANGED if self.moving.get() && !visible_normal(hwnd) => {
                self.cancel_drag();
                return;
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

fn follow_pointer(grab: &mut Option<(u32, POINT)>, frame: RECT, cursor: POINT, dpi: u32) -> RECT {
    let Some((_, offset)) = grab.filter(|(scale, _)| *scale == dpi) else {
        // Windows recomputes the frame when crossing a DPI boundary.
        *grab = Some((
            dpi,
            POINT {
                x: cursor.x.saturating_sub(frame.left),
                y: cursor.y.saturating_sub(frame.top),
            },
        ));
        return frame;
    };
    let left = cursor.x.saturating_sub(offset.x);
    let top = cursor.y.saturating_sub(offset.y);
    RECT {
        left,
        top,
        right: left.saturating_add(frame.right.saturating_sub(frame.left)),
        bottom: top.saturating_add(frame.bottom.saturating_sub(frame.top)),
    }
}

fn snap_rect(snap: &mut PanelSnap, bounds: RECT, work: RECT, dpi: u32) -> RECT {
    let width = bounds.right.saturating_sub(bounds.left);
    let height = bounds.bottom.saturating_sub(bounds.top);
    let [x, y] = snap.align(
        [f64::from(bounds.left), f64::from(bounds.top)],
        [f64::from(work.left), f64::from(work.top)],
        [
            f64::from(work.right.saturating_sub(width)),
            f64::from(work.bottom.saturating_sub(height)),
        ],
        f64::from(dpi) / 96.,
    );
    let left = x.round() as i32;
    let top = y.round() as i32;
    RECT {
        left,
        top,
        right: left.saturating_add(width),
        bottom: top.saturating_add(height),
    }
}

fn is_compact(desktop: &Desktop) -> bool {
    desktop
        .meeting
        .as_ref()
        .is_some_and(|meeting| meeting.is_compact())
}

fn remember(desktop: &mut Desktop, position: WindowsPanelPosition) {
    let compact = is_compact(desktop);
    let saved = if compact {
        &mut desktop.compact_position
    } else {
        &mut desktop.expanded_position
    };
    if *saved == Some(position) {
        return;
    }
    *saved = Some(position);
    let store = &desktop.settings_store;
    let result = if compact {
        store.save_windows_panel_position(position)
    } else {
        store.save_windows_expanded_position(position)
    };
    if result.is_err() {
        tracing::warn!("Could not save the Windows panel position");
    }
}

pub(super) fn observe(window: &Window, cx: &Context<SetupWindow>, mut events: Receiver<Event>) {
    cx.spawn_in(window, async move |view, cx| {
        while let Some(event) = events.recv().await {
            let recovery = view.update_in(cx, |view, window, _| {
                let hwnd = visible_panel(view, window)?;
                let desktop = view.desktop.as_mut()?;
                match event {
                    Event::Moved(bounds) => {
                        // Ignore an old notification after a mode or monitor change.
                        if desktop.settings.preferences.panel.position_locked
                            || window_rect(hwnd)? != bounds
                        {
                            return None;
                        }
                        let work = work_area(bounds, None)?;
                        let position = clamp(origin(bounds), bounds, work);
                        remember(desktop, position);
                        (position != origin(bounds)).then_some(hwnd)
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
    // that task so the clamp uses the actual dimensions of the selected mode.
    cx.spawn_in(window, async move |view, cx| {
        if let Ok(Some((hwnd, position))) = view.update_in(cx, |view, window, _| {
            let desktop = view.desktop.as_ref()?;
            let position = if is_compact(desktop) {
                desktop.compact_position
            } else {
                desktop.expanded_position
            };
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
    let hwnd = panel_handle(window)?;
    visible_normal(hwnd).then_some(hwnd)
}

pub(super) fn panel_handle(window: &Window) -> Option<HWND> {
    let RawWindowHandle::Win32(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw()
    else {
        return None;
    };
    Some(HWND(handle.hwnd.get() as *mut _))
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

/// Gives the window's content this size, or as much of it as its monitor has
/// room for.
pub(super) fn resize_client(hwnd: HWND, [width, height]: [i32; 2]) -> Option<()> {
    if !visible_normal(hwnd) {
        return None;
    }
    let outer = window_rect(hwnd)?;
    let mut client = RECT::default();
    unsafe { GetClientRect(hwnd, &mut client) }.ok()?;
    let [client_width, client_height] = [client.right - client.left, client.bottom - client.top];
    let frame_width = outer.right - outer.left - client_width;
    let frame_height = outer.bottom - outer.top - client_height;
    if width.min(height) <= 0
        || client_width.min(client_height) <= 0
        || frame_width.min(frame_height) < 0
    {
        return None;
    }
    if [width, height] != [client_width, client_height] {
        unsafe {
            SetWindowPos(
                hwnd,
                None,
                0,
                0,
                width + frame_width,
                height + frame_height,
                SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOZORDER,
            )
        }
        .ok()?;
        place_in_work_area(hwnd, None, false)?;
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

fn work_area(bounds: RECT, requested: Option<WindowsPanelPosition>) -> Option<RECT> {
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
    let mut monitor_info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if monitor.0.is_null() || !unsafe { GetMonitorInfoW(monitor, &mut monitor_info) }.as_bool() {
        return None;
    }
    Some(monitor_info.rcWork)
}

/// All geometry is read in the native, per-monitor-DPI-aware window thread.
/// Only an explicit display-share Show may request visibility here.
pub(super) fn place_in_work_area(
    hwnd: HWND,
    requested: Option<WindowsPanelPosition>,
    show: bool,
) -> Option<()> {
    let mut bounds = window_rect(hwnd)?;
    let work = work_area(bounds, requested)?;
    let requested = requested.unwrap_or_else(|| origin(bounds));
    for pass in 0..2 {
        let position = clamp(requested, bounds, work);
        let (width, height) = fit_size(bounds, work);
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
fn a_slow_drag_releases_a_guide_and_reanchors_after_a_dpi_change() {
    let mut snap = PanelSnap::default();
    let mut grab = None;
    let work = RECT {
        left: 0,
        top: 0,
        right: 1200,
        bottom: 900,
    };
    let mut frame = RECT {
        left: 300,
        top: 200,
        right: 900,
        bottom: 700,
    };
    for x in 400..=413 {
        let raw = follow_pointer(&mut grab, frame, POINT { x, y: 210 }, 96);
        frame = snap_rect(&mut snap, raw, work, 96);
    }
    assert_eq!(frame.left, 313);
    assert_eq!(frame.right, 913);
    let resized = RECT {
        left: 1290,
        top: 200,
        right: 2190,
        bottom: 950,
    };
    assert_eq!(
        follow_pointer(&mut grab, resized, POINT { x: 1440, y: 215 }, 144),
        resized
    );
}

#[test]
fn moving_uses_the_monitor_scale_and_preserves_the_native_frame_size() {
    let bounds = RECT {
        left: -1270,
        top: 114,
        right: -630,
        bottom: 514,
    };
    let work = RECT {
        left: -1920,
        top: -46,
        right: 0,
        bottom: 954,
    };
    let mut snap = PanelSnap::default();
    assert_eq!(snap_rect(&mut snap, bounds, work, 96), bounds);
    assert_eq!(
        snap_rect(&mut snap, bounds, work, 144),
        RECT {
            left: -1280,
            top: 104,
            right: -640,
            bottom: 504,
        }
    );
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
fn a_strip_with_text_twice_as_large_keeps_its_width_on_a_small_desktop() {
    let strip = super::meeting_layout::compact_size(2.);
    // The edges of a window at 100%, on a desktop of 1024 by 768 points.
    let bounds = RECT {
        left: 280,
        top: 40,
        right: 280 + f32::from(strip.width) as i32 + 16,
        bottom: 40 + f32::from(strip.height) as i32 + 39,
    };
    let work = RECT {
        left: 0,
        top: 0,
        right: 1024,
        bottom: 720,
    };
    let size = (bounds.right - bounds.left, bounds.bottom - bounds.top);
    assert_eq!(fit_size(bounds, work), size);
    assert_eq!(
        clamp(origin(bounds), bounds, work),
        WindowsPanelPosition { x: 48, y: 40 }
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
