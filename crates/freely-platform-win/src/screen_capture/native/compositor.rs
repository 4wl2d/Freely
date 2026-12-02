//! Opt-in QA capture from an explicitly selected Windows display.

use super::{
    copy_frame, create_device, graphics_capture_supported, native_error, screen_size, Apartment,
    CapturePool, CopyRegion, ScreenCaptureError, ScreenCrop, ScreenFrame, CANCEL_POLL,
    CAPTURE_ADMISSION, FRAME_TIMEOUT,
};
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use windows::core::{factory, IInspectable, BOOL};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{Direct3D11CaptureFrame, GraphicsCaptureItem};
use windows::Win32::Foundation::{E_POINTER, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

const MAX_CAPTURE: Duration = Duration::from_secs(20);
const MAX_FRAME_BYTES: usize = 512 * 1024 * 1024;
const MAX_SAMPLES: usize = 2_000;
const MAX_DISPLAYS: usize = 64;

pub struct CompositorSample {
    pub timestamp_ns: u64,
    pub frame: ScreenFrame,
}

#[derive(PartialEq)]
struct Monitor {
    handle: HMONITOR,
    device: String,
    bounds: RECT,
}

impl Monitor {
    fn read(handle: HMONITOR) -> Option<Self> {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: cbSize advertises the larger structure that starts with MONITORINFO.
        if !unsafe { GetMonitorInfoW(handle, (&raw mut info).cast()) }.as_bool() {
            return None;
        }
        let length = info.szDevice.iter().position(|unit| *unit == 0)?;
        let device = String::from_utf16(&info.szDevice[..length]).ok()?;
        (!device.is_empty()).then_some(Self {
            handle,
            device,
            bounds: info.monitorInfo.rcMonitor,
        })
    }

    fn is_current(&self) -> bool {
        Self::read(self.handle).as_ref() == Some(self)
    }
}

fn displays() -> Result<Vec<Monitor>, ScreenCaptureError> {
    unsafe extern "system" fn collect(
        handle: HMONITOR,
        _: HDC,
        _: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        // SAFETY: EnumDisplayMonitors invokes this callback before returning.
        let monitors = unsafe { &mut *(data.0 as *mut Vec<Monitor>) };
        if monitors.len() >= MAX_DISPLAYS {
            return BOOL(0);
        }
        if let Some(monitor) = Monitor::read(handle) {
            monitors.push(monitor);
        }
        BOOL(1)
    }
    let mut monitors: Vec<Monitor> = Vec::new();
    let data = LPARAM((&raw mut monitors) as isize);
    if !unsafe { EnumDisplayMonitors(None, None, Some(collect), data) }.as_bool() {
        return Err(ScreenCaptureError::Unsupported);
    }
    Ok(monitors)
}

pub fn qa_compositor_displays() -> Result<Vec<String>, ScreenCaptureError> {
    Ok(displays()?
        .into_iter()
        .map(|monitor| {
            format!(
                "{}  ({}, {}) to ({}, {})",
                monitor.device,
                monitor.bounds.left,
                monitor.bounds.top,
                monitor.bounds.right,
                monitor.bounds.bottom,
            )
        })
        .collect())
}

struct Source {
    item: GraphicsCaptureItem,
    closed: i64,
}

impl Drop for Source {
    fn drop(&mut self) {
        let _ = self.item.RemoveClosed(self.closed);
    }
}

struct Frame(Direct3D11CaptureFrame);

impl Drop for Frame {
    fn drop(&mut self) {
        let _ = self.0.Close();
    }
}

/// Captures the cropped composed pixels of the exact QA display in memory.
/// The operator supplies its GDI name, physical resolution and capture region.
pub fn capture_qa_compositor(
    display: &str,
    crop: ScreenCrop,
    duration: Duration,
    ready: impl FnOnce(),
) -> Result<Vec<CompositorSample>, ScreenCaptureError> {
    if duration.is_zero() || duration > MAX_CAPTURE {
        return Err(ScreenCaptureError::InvalidFrame);
    }
    let frame_bytes = CopyRegion::for_frame(crop.preview_size, Some(crop))?
        .size()
        .packed_len()?;
    let max_samples = MAX_SAMPLES.min(MAX_FRAME_BYTES / frame_bytes);
    let _lease = CAPTURE_ADMISSION.reserve()?;
    let _apartment = Apartment::initialize()?;
    if !graphics_capture_supported() {
        return Err(ScreenCaptureError::Unsupported);
    }
    let mut matches = displays()?
        .into_iter()
        .filter(|item| item.device == display);
    let monitor = matches
        .next()
        .ok_or(ScreenCaptureError::SourceUnavailable)?;
    if matches.next().is_some() || !monitor.is_current() {
        return Err(ScreenCaptureError::SourceUnavailable);
    }
    let interop =
        factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().map_err(native_error)?;
    let item: GraphicsCaptureItem =
        unsafe { interop.CreateForMonitor(monitor.handle) }.map_err(native_error)?;
    let closed = Arc::new(AtomicBool::new(false));
    let closed_callback = closed.clone();
    let callback = TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_, _| {
        closed_callback.store(true, Ordering::Release);
        Ok(())
    });
    let token = item.Closed(&callback).map_err(native_error)?;
    let source = Source {
        item,
        closed: token,
    };
    let check_source = || {
        if closed.load(Ordering::Acquire) || !monitor.is_current() {
            Err(ScreenCaptureError::SourceUnavailable)
        } else {
            Ok(())
        }
    };
    check_source()?;
    let initial = source.item.Size().map_err(native_error)?;
    CopyRegion::for_frame(screen_size(initial)?, Some(crop))?;
    let (device, context) = create_device()?;
    let (pool, arrived) = CapturePool::new(&device, &source.item, initial)?;
    pool.session().StartCapture().map_err(native_error)?;
    let mut deadline = Instant::now() + FRAME_TIMEOUT;
    let mut staging = None;
    let mut samples: Vec<CompositorSample> = Vec::new();
    let mut ready = Some(ready);
    while let Some(wait) = deadline.checked_duration_since(Instant::now()) {
        check_source()?;
        match arrived.recv_timeout(CANCEL_POLL.min(wait)) {
            Ok(()) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(ScreenCaptureError::WorkerStopped);
            }
        }
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let frame = match pool.pool.TryGetNextFrame() {
            Ok(frame) => Frame(frame),
            Err(error) if error.code() == E_POINTER => continue,
            Err(error) => return Err(native_error(error)),
        };
        let timestamp_ns =
            timespan_qpc_ns(frame.0.SystemRelativeTime().map_err(native_error)?.Duration)
                .ok_or(ScreenCaptureError::InvalidFrame)?;
        if let Some(previous) = samples.last() {
            if timestamp_ns < previous.timestamp_ns {
                return Err(ScreenCaptureError::InvalidFrame);
            }
            if timestamp_ns == previous.timestamp_ns {
                continue;
            }
        }
        if samples.len() == max_samples {
            return Err(ScreenCaptureError::FrameTooLarge);
        }
        let map_deadline = (now + FRAME_TIMEOUT).min(deadline);
        let pixels = copy_frame(
            &frame.0,
            &device,
            &context,
            initial,
            Some(crop),
            &mut staging,
            || {
                if closed.load(Ordering::Acquire) {
                    Err(ScreenCaptureError::SourceUnavailable)
                } else if Instant::now() >= map_deadline {
                    Err(ScreenCaptureError::TimedOut)
                } else {
                    Ok(())
                }
            },
        );
        drop(frame);
        check_source()?;
        let pixels = match pixels {
            Err(ScreenCaptureError::TimedOut)
                if !samples.is_empty() && Instant::now() >= deadline =>
            {
                break;
            }
            result => result?,
        };
        samples.push(CompositorSample {
            timestamp_ns,
            frame: pixels,
        });
        if let Some(ready) = ready.take() {
            deadline = Instant::now() + duration;
            ready();
        }
    }
    check_source()?;
    if samples.is_empty() {
        return Err(ScreenCaptureError::TimedOut);
    }
    Ok(samples)
}

fn timespan_qpc_ns(ticks_100ns: i64) -> Option<u64> {
    // SystemRelativeTime is compositor-render QPC in WinRT TimeSpan units.
    let ticks = u64::try_from(ticks_100ns).ok()?;
    (ticks != 0).then_some(ticks)?.checked_mul(100)
}

#[test]
fn compositor_timespan_is_absolute_qpc_in_nanoseconds() {
    assert_eq!(timespan_qpc_ns(123_456_789), Some(12_345_678_900));
    assert_eq!(timespan_qpc_ns(0), None);
    assert_eq!(timespan_qpc_ns(-1), None);
    assert_eq!(timespan_qpc_ns(i64::MAX), None);
}
