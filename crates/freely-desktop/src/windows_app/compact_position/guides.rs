//! Cache two narrow, input-transparent strips just behind the panel. A
//! stationary guide costs no redraws while the pointer travels along it.
use freely_desktop::panel_snap::{Guide, SnapGuides};
use std::mem::{size_of, MaybeUninit};
use windows::core::{w, Owned};
use windows::Win32::Foundation::{HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, SetWindowPos, UpdateLayeredWindow, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_SHOWWINDOW, ULW_ALPHA, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TRANSPARENT, WS_POPUP,
};

#[derive(Default)]
pub(super) struct Guides([Option<Strip>; 2]);

impl Guides {
    pub(super) fn update(&mut self, panel: HWND, lines: SnapGuides, work: RECT, dpi: u32) {
        for (slot, (line, vertical)) in self.0.iter_mut().zip([(lines.x, true), (lines.y, false)]) {
            let layout = line.and_then(|line| Layout::new(line, vertical, work, dpi));
            if slot.as_ref().map(|strip| strip.layout) == layout {
                continue;
            }
            let previous = slot.take();
            *slot = layout.and_then(|layout| {
                let mut strip = previous.or_else(|| Strip::new(layout))?;
                strip.layout = layout;
                strip.paint(panel)?;
                Some(strip)
            });
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Layout {
    origin: POINT,
    size: SIZE,
    vertical: bool,
    center: i32,
    scale: f32,
    snapped: bool,
}

impl Layout {
    fn new(line: Guide, vertical: bool, work: RECT, dpi: u32) -> Option<Self> {
        let scale = (dpi as f32 / 96.).max(1.);
        let radius = (1.7 * scale).ceil() as i32;
        let (start, end) = if vertical {
            (work.left, work.right)
        } else {
            (work.top, work.bottom)
        };
        if work.left >= work.right || work.top >= work.bottom {
            return None;
        }
        // Edge guides sit just inside the work area, even on negative displays.
        let position = (line.position.round() as i32).clamp(start, end - 1);
        let first = position.saturating_sub(radius).max(start);
        let last = position.saturating_add(radius + 1).min(end);
        let width = work.right.checked_sub(work.left)?;
        let height = work.bottom.checked_sub(work.top)?;
        let (x, y, cx, cy) = if vertical {
            (first, work.top, last - first, height)
        } else {
            (work.left, first, width, last - first)
        };
        Some(Self {
            origin: POINT { x, y },
            size: SIZE { cx, cy },
            vertical,
            center: position - first,
            scale,
            snapped: line.snapped,
        })
    }

    fn pixel(&self, x: i32, y: i32) -> [u8; 4] {
        let (across, along) = if self.vertical { (x, y) } else { (y, x) };
        let pitch = 6. * self.scale;
        let distance = ((across - self.center) as f32).hypot(along as f32 % pitch - pitch / 2.);
        // Premultiplied BGRA. A faint dark rim keeps dots visible over white.
        let dot = (0.85 * self.scale + 0.5 - distance).clamp(0., 1.);
        let rim = (1.45 * self.scale + 0.5 - distance).clamp(0., 1.);
        let value = (238. * dot) as u8;
        let alpha = (255. * dot + 92. * rim * (1. - dot)) as u8;
        [value, value, value, alpha]
    }
}

struct Strip {
    hwnd: HWND,
    layout: Layout,
}

impl Strip {
    fn new(layout: Layout) -> Option<Self> {
        // An unowned popup can sit below Freely and never activates or takes input.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                layout.origin.x,
                layout.origin.y,
                layout.size.cx,
                layout.size.cy,
                None,
                None,
                None,
                None,
            )
        }
        .ok()?;
        Some(Self { hwnd, layout })
    }

    fn paint(&self, panel: HWND) -> Option<()> {
        let layout = self.layout;
        let size = layout.size;
        let pixels = size.cx.checked_mul(size.cy)?;
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size.cx,
                biHeight: -size.cy,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                biSizeImage: pixels.checked_mul(4)? as u32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        // This fresh top-down 32-bit DIB has no row padding. Initialize every
        // pixel before GDI sees it, then release the DC before the bitmap.
        let bitmap = unsafe {
            Owned::new(CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?)
        };
        let data = unsafe {
            std::slice::from_raw_parts_mut(bits.cast::<MaybeUninit<[u8; 4]>>(), pixels as usize)
        };
        for (y, row) in data.chunks_exact_mut(size.cx as usize).enumerate() {
            for (x, pixel) in row.iter_mut().enumerate() {
                pixel.write(layout.pixel(x as i32, y as i32));
            }
        }
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: if layout.snapped { 178 } else { 108 },
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let old = SelectObject(dc, (*bitmap).into());
            let painted = !old.is_invalid()
                && UpdateLayeredWindow(
                    self.hwnd,
                    None,
                    Some(&layout.origin),
                    Some(&size),
                    Some(dc),
                    Some(&POINT::default()),
                    Default::default(),
                    Some(&blend),
                    ULW_ALPHA,
                )
                .is_ok();
            if !old.is_invalid() {
                SelectObject(dc, old);
            }
            let _ = DeleteDC(dc);
            if !painted {
                return None;
            }
            crate::windows_app::capture_privacy::before_show(self.hwnd);
            SetWindowPos(
                self.hwnd,
                Some(panel),
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            )
            .ok()
        }
    }
}

impl Drop for Strip {
    fn drop(&mut self) {
        // Created, updated and destroyed by the same native message handler.
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORK: RECT = RECT {
        left: -1920,
        top: -46,
        right: 0,
        bottom: 954,
    };

    #[test]
    fn strips_span_only_the_active_work_area_and_clip_the_outermost_dot() {
        let edge = |position| Guide {
            position,
            snapped: true,
        };
        let left = Layout::new(edge(-1920.), true, WORK, 144).unwrap();
        assert_eq!(left.origin, POINT { x: -1920, y: -46 });
        assert_eq!(left.size.cy, 1000);
        assert_eq!(left.center, 0);
        let bottom = Layout::new(edge(954.), false, WORK, 144).unwrap();
        assert_eq!(bottom.origin.x, -1920);
        assert_eq!(bottom.size.cx, 1920);
        assert_eq!(bottom.origin.y + bottom.size.cy, WORK.bottom);
        assert_eq!(bottom.origin.y + bottom.center, WORK.bottom - 1);
        assert!(Layout::new(edge(0.), false, RECT::default(), 96).is_none());
    }

    #[test]
    fn dots_have_transparent_gaps_and_scale_with_the_display() {
        let guide = Guide {
            position: -960.,
            snapped: false,
        };
        for scale in [1, 2] {
            let layout = Layout::new(guide, true, WORK, 96 * scale).unwrap();
            let pixel = |y| layout.pixel(layout.center, y * scale as i32);
            assert_eq!(pixel(0), [0; 4]);
            assert_eq!(pixel(6), [0; 4]);
            assert_eq!(pixel(3), pixel(9));
            assert!(pixel(3)[0] > 200);
            let [blue, _, _, alpha] = pixel(4);
            assert!(alpha > blue); // rim remains visible on a white desktop
        }
    }

    #[test]
    fn native_guides_paint_without_input_and_reuse_their_windows() {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetWindowLongPtrW, GetWindowRect, IsWindow, IsWindowVisible, GWL_EXSTYLE,
        };

        // Exercise the real DIB and layered window path off the visible desktop.
        let work = RECT {
            left: -30000,
            top: -30000,
            right: -28800,
            bottom: -29200,
        };
        let mut guide = Guide {
            position: -29400.,
            snapped: false,
        };
        let parent = Strip::new(Layout::new(guide, true, work, 96).unwrap()).unwrap();
        let mut guides = Guides::default();
        let mut first = None;
        for snapped in [false, true] {
            guide.snapped = snapped;
            guides.update(
                parent.hwnd,
                SnapGuides {
                    x: Some(guide),
                    y: None,
                },
                work,
                96,
            );
            let strip = guides.0[0].as_ref().expect("could not paint guide");
            assert_eq!(*first.get_or_insert(strip.hwnd), strip.hwnd);
            assert!(unsafe { IsWindowVisible(strip.hwnd) }.as_bool());
            let style = unsafe { GetWindowLongPtrW(strip.hwnd, GWL_EXSTYLE) } as u32;
            let flags = (WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED).0;
            assert_eq!(style & flags, flags);
            let mut frame = RECT::default();
            unsafe { GetWindowRect(strip.hwnd, &mut frame) }.unwrap();
            assert_eq!((frame.top, frame.bottom), (work.top, work.bottom));
        }
        guides.update(parent.hwnd, SnapGuides::default(), work, 96);
        assert!(!unsafe { IsWindow(first) }.as_bool());
    }

    #[test]
    fn ending_a_drag_destroys_the_overlay_even_if_the_panel_never_moved() {
        use super::super::NativeEvents;
        use windows::Win32::UI::WindowsAndMessaging::{
            IsWindow, WM_CANCELMODE, WM_CAPTURECHANGED, WM_DISPLAYCHANGE, WM_EXITSIZEMOVE,
        };

        let (send, _receive) = tokio::sync::mpsc::channel(1);
        let events = NativeEvents::new(send);
        let guide = Guide {
            position: -960.,
            snapped: true,
        };
        let layout = Layout::new(guide, true, WORK, 96).unwrap();
        for message in [
            WM_CANCELMODE,
            WM_CAPTURECHANGED,
            WM_DISPLAYCHANGE,
            WM_EXITSIZEMOVE,
        ] {
            // Use a real HWND without showing it or moving the desktop pointer.
            let strip = Strip::new(layout).unwrap();
            let hwnd = strip.hwnd;
            events.guides.set(Guides([Some(strip), None]));
            events.on_message(HWND::default(), message);
            assert!(!unsafe { IsWindow(Some(hwnd)) }.as_bool());
        }
    }
}
