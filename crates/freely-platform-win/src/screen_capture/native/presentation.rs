use super::{
    copy_frame, create_device, graphics_capture_supported, native_error, screen_size, Apartment,
    CapturePool, CANCEL_POLL, FRAME_TIMEOUT,
};
use crate::screen_capture::{PresentationUpdate, ScreenCaptureError};
use parking_lot::Mutex;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Instant;
use windows::core::{factory, IInspectable, BOOL};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{Direct3D11CaptureFrame, GraphicsCaptureItem};
use windows::Win32::Foundation::{E_POINTER, HWND, LPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetAncestor, GetShellWindow, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
    IsWindow, IsWindowVisible, GA_ROOT,
};

const MAX_WINDOWS: usize = 256;
const MAX_TITLE_UNITS: usize = 256;

static PRESENTATION_WORKERS: AtomicUsize = AtomicUsize::new(0);

/// Whether all Presentation workers in this process have released their native
/// resources. The caller must keep new captures from starting while relying on
/// this snapshot.
pub fn presentations_drained() -> bool {
    PRESENTATION_WORKERS.load(Ordering::Acquire) == 0
}

struct WorkerLease(&'static AtomicUsize);

impl WorkerLease {
    fn acquire(workers: &'static AtomicUsize) -> Self {
        workers.fetch_add(1, Ordering::AcqRel);
        Self(workers)
    }
}

impl Drop for WorkerLease {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct WindowIdentity {
    // Store the opaque Win32 value so the validated identity can cross threads.
    handle: usize,
    pid: u32,
    thread: u32,
}

impl WindowIdentity {
    fn eligible(hwnd: HWND) -> Option<Self> {
        if hwnd.is_invalid()
            || hwnd == unsafe { GetShellWindow() }
            || !unsafe { IsWindow(Some(hwnd)) }.as_bool()
        {
            return None;
        }
        let mut pid = 0;
        let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if thread == 0 || pid == 0 || pid == std::process::id() {
            return None;
        }
        if unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd
            || !unsafe { IsWindowVisible(hwnd) }.as_bool()
            || unsafe { IsIconic(hwnd) }.as_bool()
        {
            return None;
        }
        let mut cloaked = 0u32;
        unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                (&mut cloaked as *mut u32).cast(),
                std::mem::size_of::<u32>() as u32,
            )
        }
        .ok()?;
        (cloaked == 0).then_some(Self {
            handle: hwnd.0 as usize,
            pid,
            thread,
        })
    }

    fn hwnd(self) -> HWND {
        HWND(self.handle as *mut c_void)
    }

    fn is_current(self) -> bool {
        Self::eligible(self.hwnd()) == Some(self)
    }
}

/// A visible top-level window returned by the local source chooser.
#[derive(Clone)]
pub struct PresentationWindow {
    identity: WindowIdentity,
    title: String,
}

impl PresentationWindow {
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Start capture after the user explicitly selects this window.
    ///
    /// Native startup and source loss are reported by the capture's poll method.
    pub fn start(&self) -> Result<WindowsPresentationCapture, ScreenCaptureError> {
        if !self.identity.is_current() {
            return Err(ScreenCaptureError::SourceUnavailable);
        }
        let identity = self.identity;
        let slot = Arc::new(Mutex::new(PresentationUpdate::Waiting));
        let worker_slot = slot.clone();
        let lease = WorkerLease::acquire(&PRESENTATION_WORKERS);
        std::thread::Builder::new()
            .name("freely-presentation-capture".to_owned())
            .spawn(move || {
                // Hold through stream teardown and the worker's last state update.
                let _lease = lease;
                let worker = CaptureWorker(worker_slot);
                if let Err(error) = stream(identity, &worker.0) {
                    worker.0.lock().lose(error);
                }
            })
            .map_err(|_| ScreenCaptureError::WorkerStopped)?;
        Ok(WindowsPresentationCapture { identity, slot })
    }
}

/// Enumerate explicitly selectable external windows. Window titles stay local.
pub fn presentation_windows() -> Result<Vec<PresentationWindow>, ScreenCaptureError> {
    unsafe extern "system" fn collect(hwnd: HWND, state: LPARAM) -> BOOL {
        // SAFETY: EnumWindows invokes collect synchronously with the unique list pointer below.
        let windows = unsafe { &mut *(state.0 as *mut Vec<PresentationWindow>) };
        if windows.len() < MAX_WINDOWS {
            if let Some(identity) = WindowIdentity::eligible(hwnd) {
                let mut text = [0u16; MAX_TITLE_UNITS];
                let len = unsafe { GetWindowTextW(hwnd, &mut text) }.max(0) as usize;
                let title = String::from_utf16_lossy(&text[..len.min(text.len())]);
                let title = title.trim();
                if !title.is_empty() && identity.is_current() {
                    windows.push(PresentationWindow {
                        identity,
                        title: title.to_owned(),
                    });
                }
            }
        }
        BOOL(1)
    }

    let mut windows = Vec::<PresentationWindow>::new();
    unsafe {
        EnumWindows(
            Some(collect),
            LPARAM(&mut windows as *mut Vec<PresentationWindow> as isize),
        )
    }
    .map_err(native_error)?;
    windows.sort_by(|left, right| left.title.cmp(&right.title));
    Ok(windows)
}

/// Owns one source for the lifetime of the capture. Dropping it also stops it.
pub struct WindowsPresentationCapture {
    identity: WindowIdentity,
    slot: Arc<Mutex<PresentationUpdate>>,
}

impl WindowsPresentationCapture {
    /// Revalidate the window using Win32 and DWM, then take the newest packed
    /// frame or observe the capture's terminal state.
    pub fn poll(&self) -> PresentationUpdate {
        let _ = check_source(self.identity, &self.slot);
        self.slot.lock().take_update()
    }

    /// Immediately discard the buffered frame and reject any later publication.
    pub fn stop(&self) {
        self.slot.lock().stop();
    }
}

impl Drop for WindowsPresentationCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

struct CaptureWorker(Arc<Mutex<PresentationUpdate>>);

impl Drop for CaptureWorker {
    fn drop(&mut self) {
        self.0.lock().lose(ScreenCaptureError::WorkerStopped);
    }
}

struct CaptureItem {
    item: GraphicsCaptureItem,
    closed: i64,
}

impl Drop for CaptureItem {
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

fn stream(
    identity: WindowIdentity,
    slot: &Arc<Mutex<PresentationUpdate>>,
) -> Result<(), ScreenCaptureError> {
    let _apartment = Apartment::initialize()?;
    if !graphics_capture_supported() {
        return Err(ScreenCaptureError::Unsupported);
    }
    let interop =
        factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().map_err(native_error)?;
    check_source(identity, slot)?;
    let item: GraphicsCaptureItem =
        unsafe { interop.CreateForWindow(identity.hwnd()) }.map_err(native_error)?;
    let closed_slot = slot.clone();
    let closed = TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_, _| {
        closed_slot
            .lock()
            .lose(ScreenCaptureError::SourceUnavailable);
        Ok(())
    });
    let closed = item.Closed(&closed).map_err(native_error)?;
    let source = CaptureItem { item, closed };
    check_source(identity, slot)?;

    let mut size = source.item.Size().map_err(native_error)?;
    screen_size(size)?.check_frame()?;
    let (device, context) = create_device()?;
    let (pool, frames) = CapturePool::new(&device, &source.item, size)?;
    // The system capture border remains enabled. Overlapping popup/tool windows
    // stay outside the window selected for Presentation.
    pool.session()
        .SetIncludeSecondaryWindows(false)
        .map_err(native_error)?;
    check_source(identity, slot)?;
    pool.session().StartCapture().map_err(native_error)?;
    let mut first_frame_deadline = Some(Instant::now() + FRAME_TIMEOUT);
    let mut staging = None;

    loop {
        check_source(identity, slot)?;
        if first_frame_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Err(ScreenCaptureError::TimedOut);
        }
        match frames.recv_timeout(CANCEL_POLL) {
            Ok(()) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(ScreenCaptureError::WorkerStopped);
            }
        }
        check_active(slot)?;
        let frame = match pool.pool.TryGetNextFrame() {
            Ok(frame) => Frame(frame),
            // A queued notification can outlive its frame, especially after Recreate.
            Err(error) if error.code() == E_POINTER => continue,
            Err(error) => return Err(native_error(error)),
        };
        let content = frame.0.ContentSize().map_err(native_error)?;
        if content.Width != size.Width || content.Height != size.Height {
            drop(frame);
            slot.lock().clear_frame();
            screen_size(content)?.check_frame()?;
            staging = None;
            pool.recreate(content)?;
            size = content;
            first_frame_deadline = Some(Instant::now() + FRAME_TIMEOUT);
            continue;
        }
        let deadline = Instant::now() + FRAME_TIMEOUT;
        let pixels = copy_frame(
            &frame.0,
            &device,
            &context,
            size,
            None,
            &mut staging,
            || {
                check_active(slot)?;
                if Instant::now() >= deadline {
                    return Err(ScreenCaptureError::TimedOut);
                }
                Ok(())
            },
        )?;
        drop(frame);
        check_source(identity, slot)?;
        slot.lock().publish(pixels);
        first_frame_deadline = None;
    }
}

fn check_active(slot: &Mutex<PresentationUpdate>) -> Result<(), ScreenCaptureError> {
    match &*slot.lock() {
        PresentationUpdate::Lost(error) => Err(*error),
        PresentationUpdate::Stopped => Err(ScreenCaptureError::Cancelled),
        _ => Ok(()),
    }
}

fn check_source(
    identity: WindowIdentity,
    slot: &Mutex<PresentationUpdate>,
) -> Result<(), ScreenCaptureError> {
    check_active(slot)?;
    if identity.is_current() {
        Ok(())
    } else {
        slot.lock().lose(ScreenCaptureError::SourceUnavailable);
        Err(ScreenCaptureError::SourceUnavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_and_replaced_workers_count_until_their_lease_drops() {
        static WORKERS: AtomicUsize = AtomicUsize::new(0);
        let replaced = WorkerLease::acquire(&WORKERS);
        let pending = WorkerLease::acquire(&WORKERS);
        let launch = move || drop(pending);
        assert_eq!(WORKERS.load(Ordering::Acquire), 2);

        // A failed spawn drops its launch closure. The replaced worker still owns its lease.
        drop(launch);
        assert_eq!(WORKERS.load(Ordering::Acquire), 1);
        drop(replaced);
        assert_eq!(WORKERS.load(Ordering::Acquire), 0);
    }
}
