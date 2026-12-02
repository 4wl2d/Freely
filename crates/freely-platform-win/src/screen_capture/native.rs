use super::{mapped_layout, CopyRegion, ScreenCaptureError, ScreenCrop, ScreenFrame, ScreenSize};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Weak};
use std::time::{Duration, Instant};
use windows::core::{Error, IInspectable, Interface, HRESULT};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCapturePicker,
    GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{ERROR_CANCELLED, E_ABORT, E_ACCESSDENIED, E_POINTER, HWND};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_BOX,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, DXGI_ERROR_WAS_STILL_DRAWING};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::Shell::IInitializeWithWindow;
use windows::Win32::UI::WindowsAndMessaging::IsWindow;

mod compositor;
mod presentation;
pub use compositor::{capture_qa_compositor, qa_compositor_displays, CompositorSample};
pub use presentation::{presentation_windows, PresentationWindow, WindowsPresentationCapture};

const FRAME_TIMEOUT: Duration = Duration::from_millis(1500);
const CANCEL_POLL: Duration = Duration::from_millis(20);
const ROWS_PER_ADMISSION_CHECK: usize = 32;
const CAPTURE_PIXEL_FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;

const CAPTURES_BLOCKED: usize = 1 << (usize::BITS - 1);
const WORKER_COUNT_MASK: usize = CAPTURES_BLOCKED - 1;
static CAPTURE_ADMISSION: CaptureAdmission = CaptureAdmission::new();

/// Whether all Presentation and still capture workers have released their
/// native resources. Close admission before relying on this snapshot for readiness.
pub fn screen_captures_drained() -> bool {
    CAPTURE_ADMISSION.is_drained()
}

/// Prevent new capture workers from starting during display sharing without
/// releasing any existing worker's reservation.
pub fn set_screen_captures_blocked(blocked: bool) {
    CAPTURE_ADMISSION.set_blocked(blocked);
}

// Count and admission share a word so a reservation cannot race past a closed gate.
struct CaptureAdmission {
    state: AtomicUsize,
}

impl CaptureAdmission {
    const fn new() -> Self {
        Self {
            state: AtomicUsize::new(0),
        }
    }

    fn is_drained(&self) -> bool {
        self.state.load(Ordering::Acquire) & WORKER_COUNT_MASK == 0
    }

    fn set_blocked(&self, blocked: bool) {
        if blocked {
            self.state.fetch_or(CAPTURES_BLOCKED, Ordering::AcqRel);
        } else {
            self.state.fetch_and(WORKER_COUNT_MASK, Ordering::AcqRel);
        }
    }

    fn reserve(&'static self) -> Result<WorkerLease, ScreenCaptureError> {
        self.state
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                if state < WORKER_COUNT_MASK {
                    Some(state + 1)
                } else {
                    None
                }
            })
            .map_err(|_| ScreenCaptureError::Suspended)?;
        Ok(WorkerLease(self))
    }
}

struct WorkerLease(&'static CaptureAdmission);

impl Drop for WorkerLease {
    fn drop(&mut self) {
        self.0.state.fetch_sub(1, Ordering::AcqRel);
    }
}

pub fn graphics_capture_supported() -> bool {
    GraphicsCaptureSession::IsSupported().unwrap_or(false)
}

/// Invoke on the owning Windows UI thread after the user opens the capture picker.
pub async fn pick_screen_source(
    owner: HWND,
) -> Result<Option<WindowsScreenSource>, ScreenCaptureError> {
    if owner.is_invalid() || !unsafe { IsWindow(Some(owner)) }.as_bool() {
        return Err(ScreenCaptureError::MissingOwner);
    }
    if !graphics_capture_supported() {
        return Err(ScreenCaptureError::Unsupported);
    }
    let picker = GraphicsCapturePicker::new().map_err(native_error)?;
    let initializer: IInitializeWithWindow = picker.cast().map_err(native_error)?;
    unsafe { initializer.Initialize(owner) }.map_err(native_error)?;
    let operation = picker.PickSingleItemAsync().map_err(native_error)?;
    let item = match operation.await {
        Ok(item) => item,
        Err(error)
            if matches!(error.code(), E_POINTER | E_ABORT)
                || error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(native_error(error)),
    };
    let closed = Arc::new(SourceClosure::default());
    let on_close = closed.clone();
    let closed_handler =
        TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_, _| {
            on_close.close();
            Ok(())
        });
    let closed_token = item.Closed(&closed_handler).map_err(native_error)?;
    Ok(Some(WindowsScreenSource {
        selection: Arc::new(Selection {
            item,
            closed,
            closed_token,
            busy: AtomicBool::new(false),
        }),
    }))
}

#[derive(Clone)]
pub struct WindowsScreenSource {
    selection: Arc<Selection>,
}

type SourceClosedCallback = dyn Fn() + Send + Sync;

/// Keeps a close notification registered with the picker item while retained.
/// A callback already in flight may complete after this handle is dropped.
#[must_use = "dropping the subscription detaches the close callback"]
pub struct ScreenSourceClosedSubscription {
    _callback: Arc<SourceClosedCallback>,
}

#[derive(Default)]
struct SourceClosure {
    closed: AtomicBool,
    subscribers: Mutex<Vec<Weak<SourceClosedCallback>>>,
}

impl SourceClosure {
    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    fn subscribe(
        &self,
        callback: impl Fn() + Send + Sync + 'static,
    ) -> Result<ScreenSourceClosedSubscription, ScreenCaptureError> {
        let mut subscribers = self.subscribers.lock();
        if self.is_closed() {
            drop(subscribers);
            callback();
            return Err(ScreenCaptureError::SourceUnavailable);
        }
        let callback: Arc<SourceClosedCallback> = Arc::new(callback);
        subscribers.retain(|subscriber| subscriber.strong_count() != 0);
        subscribers.push(Arc::downgrade(&callback));
        Ok(ScreenSourceClosedSubscription {
            _callback: callback,
        })
    }

    fn close(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        let subscribers = std::mem::take(&mut *self.subscribers.lock());
        for subscriber in subscribers.into_iter().filter_map(|weak| weak.upgrade()) {
            subscriber();
        }
    }
}

struct Selection {
    item: GraphicsCaptureItem,
    closed: Arc<SourceClosure>,
    closed_token: i64,
    busy: AtomicBool,
}

impl Drop for Selection {
    fn drop(&mut self) {
        self.closed.close();
        let _ = self.item.RemoveClosed(self.closed_token);
    }
}

impl WindowsScreenSource {
    pub fn is_available(&self) -> bool {
        !self.selection.closed.is_closed()
    }

    /// Registers a one-shot notification that does not keep the picker item alive.
    /// An already unavailable source invokes the callback before returning an error.
    pub fn subscribe_closed(
        &self,
        callback: impl Fn() + Send + Sync + 'static,
    ) -> Result<ScreenSourceClosedSubscription, ScreenCaptureError> {
        self.selection.closed.subscribe(callback)
    }

    /// Reads the picker item's current physical pixel extent without capturing.
    pub fn current_size(&self) -> Result<ScreenSize, ScreenCaptureError> {
        if !self.is_available() {
            return Err(ScreenCaptureError::SourceUnavailable);
        }
        let size = screen_size(self.selection.item.Size().map_err(native_error)?)?;
        if !self.is_available() {
            return Err(ScreenCaptureError::SourceUnavailable);
        }
        size.check_frame()?;
        Ok(size)
    }

    pub fn display_name(&self) -> Result<String, ScreenCaptureError> {
        if !self.is_available() {
            return Err(ScreenCaptureError::SourceUnavailable);
        }
        Ok(self
            .selection
            .item
            .DisplayName()
            .map_err(native_error)?
            .to_string_lossy())
    }

    pub async fn capture_still(
        &self,
        crop: Option<ScreenCrop>,
    ) -> Result<ScreenFrame, ScreenCaptureError> {
        self.capture_still_while(crop, || true).await
    }

    /// Capture one frame while the caller's scope remains valid. The predicate
    /// must be callable on the WGC worker without waiting for the caller.
    pub async fn capture_still_while(
        &self,
        crop: Option<ScreenCrop>,
        admitted: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<ScreenFrame, ScreenCaptureError> {
        if !self.is_available() {
            return Err(ScreenCaptureError::SourceUnavailable);
        }
        if !admitted() {
            return Err(ScreenCaptureError::Cancelled);
        }
        let selection = self.selection.clone();
        selection
            .busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| ScreenCaptureError::Busy)?;
        let busy = BusySelection(selection);
        let cancel = CancelCapture(Arc::new(AtomicBool::new(false)));
        let worker_cancel = cancel.0.clone();
        let admitted = Arc::new(admitted);
        let worker_admitted = Arc::clone(&admitted);
        let lease = CAPTURE_ADMISSION.reserve()?;
        let frame = tokio::task::spawn_blocking(move || {
            // The caller can stop awaiting while WGC still owns a session. Only
            // the worker releases its reservation, after capture and selection cleanup.
            let _lease = lease;
            let selection = busy;
            capture(&selection.0, crop, &worker_cancel, worker_admitted.as_ref())
        })
        .await
        .map_err(|_| ScreenCaptureError::WorkerStopped)??;
        if !admitted() {
            return Err(ScreenCaptureError::Cancelled);
        }
        Ok(frame)
    }
}

struct BusySelection(Arc<Selection>);

impl Drop for BusySelection {
    fn drop(&mut self) {
        self.0.busy.store(false, Ordering::Release);
    }
}

struct CancelCapture(Arc<AtomicBool>);

impl Drop for CancelCapture {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

struct Apartment;

impl Apartment {
    fn initialize() -> Result<Self, ScreenCaptureError> {
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.map_err(native_error)?;
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: captures own this successful initialization on their worker thread.
        unsafe { RoUninitialize() };
    }
}

struct CapturePool {
    graphics: IDirect3DDevice,
    pool: Direct3D11CaptureFramePool,
    arrived: Option<i64>,
    capture: Option<GraphicsCaptureSession>,
}

impl CapturePool {
    fn new(
        device: &ID3D11Device,
        item: &GraphicsCaptureItem,
        initial: SizeInt32,
    ) -> Result<(Self, mpsc::Receiver<()>), ScreenCaptureError> {
        let dxgi: IDXGIDevice = device.cast().map_err(native_error)?;
        let graphics: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
            .and_then(|object| object.cast())
            .map_err(native_error)?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &graphics,
            CAPTURE_PIXEL_FORMAT,
            1,
            initial,
        )
        .map_err(native_error)?;
        let mut operation = Self {
            graphics,
            pool,
            arrived: None,
            capture: None,
        };
        let (sender, receiver) = mpsc::sync_channel(1);
        let arrived =
            TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |_, _| {
                let _ = sender.try_send(());
                Ok(())
            });
        operation.arrived = Some(
            operation
                .pool
                .FrameArrived(&arrived)
                .map_err(native_error)?,
        );
        operation.capture = Some(
            operation
                .pool
                .CreateCaptureSession(item)
                .map_err(native_error)?,
        );
        Ok((operation, receiver))
    }

    fn session(&self) -> &GraphicsCaptureSession {
        self.capture.as_ref().expect("created capture session")
    }

    fn recreate(&self, size: SizeInt32) -> Result<(), ScreenCaptureError> {
        self.pool
            .Recreate(&self.graphics, CAPTURE_PIXEL_FORMAT, 1, size)
            .map_err(native_error)
    }
}

impl Drop for CapturePool {
    fn drop(&mut self) {
        if let Some(capture) = self.capture.take() {
            let _ = capture.Close();
        }
        if let Some(token) = self.arrived {
            let _ = self.pool.RemoveFrameArrived(token);
        }
        let _ = self.pool.Close();
    }
}

fn capture(
    selection: &Selection,
    crop: Option<ScreenCrop>,
    cancel: &AtomicBool,
    admitted: &impl Fn() -> bool,
) -> Result<ScreenFrame, ScreenCaptureError> {
    let deadline = Instant::now() + FRAME_TIMEOUT;
    let check = || check_capture(&selection.closed, cancel, deadline, admitted);
    check()?;
    let _apartment = Apartment::initialize()?;

    let initial = selection.item.Size().map_err(native_error)?;
    CopyRegion::for_frame(screen_size(initial)?, crop)?;
    let (device, context) = create_device()?;
    let (operation, receiver) = CapturePool::new(&device, &selection.item, initial)?;
    check()?;
    operation.session().StartCapture().map_err(native_error)?;

    loop {
        check()?;
        match receiver.recv_timeout(CANCEL_POLL) {
            Ok(()) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(ScreenCaptureError::WorkerStopped)
            }
        }
    }
    check()?;
    let frame = operation.pool.TryGetNextFrame().map_err(native_error)?;
    let result = copy_frame(&frame, &device, &context, initial, crop, &mut None, &check);
    let _ = frame.Close();
    check()?;
    result
}

fn create_device() -> Result<(ID3D11Device, ID3D11DeviceContext), ScreenCaptureError> {
    let mut device = None;
    let mut context = None;
    unsafe {
        D3D11CreateDevice(
            None::<&windows::Win32::Graphics::Dxgi::IDXGIAdapter>,
            D3D_DRIVER_TYPE_HARDWARE,
            Default::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .map_err(native_error)?;
    device.zip(context).ok_or(ScreenCaptureError::Unsupported)
}

fn copy_frame(
    frame: &Direct3D11CaptureFrame,
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    initial: SizeInt32,
    crop: Option<ScreenCrop>,
    staging: &mut Option<StagingTexture>,
    check: impl Fn() -> Result<(), ScreenCaptureError>,
) -> Result<ScreenFrame, ScreenCaptureError> {
    let size = screen_size(frame.ContentSize().map_err(native_error)?)?;
    if size != screen_size(initial)? {
        return Err(ScreenCaptureError::SourceResized);
    }
    let area = CopyRegion::for_frame(size, crop)?;
    let output = area.size();
    let surface = frame.Surface().map_err(native_error)?;
    let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(native_error)?;
    let texture: ID3D11Texture2D = unsafe { access.GetInterface() }.map_err(native_error)?;
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { texture.GetDesc(&mut desc) };
    if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM
        || desc.Width < size.width
        || desc.Height < size.height
        || desc.SampleDesc.Count != 1
    {
        return Err(ScreenCaptureError::InvalidFrame);
    }
    if staging
        .as_ref()
        .is_some_and(|texture| texture.size != output)
    {
        *staging = None;
    }
    if staging.is_none() {
        *staging = Some(StagingTexture::new(device, output)?);
    }
    let staging = &staging.as_ref().expect("created staging texture").texture;
    let source = D3D11_BOX {
        left: area.left,
        top: area.top,
        front: 0,
        right: area.right,
        bottom: area.bottom,
        back: 1,
    };
    check()?;
    unsafe { context.CopySubresourceRegion(staging, 0, 0, 0, 0, &texture, 0, Some(&source)) };
    // Submit once before nonblocking mapping. No borrowed GPU pointer outlives Unmap.
    unsafe { context.Flush() };
    let mut mapping = D3D11_MAPPED_SUBRESOURCE::default();
    loop {
        check()?;
        match unsafe {
            context.Map(
                staging,
                0,
                D3D11_MAP_READ,
                D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                Some(&mut mapping),
            )
        } {
            Ok(()) => break,
            Err(error) if error.code() == DXGI_ERROR_WAS_STILL_DRAWING => {
                std::thread::sleep(CANCEL_POLL)
            }
            Err(error) => return Err(native_error(error)),
        }
    }
    let copied = copy_mapping(output, &mapping, &check);
    unsafe { context.Unmap(staging, 0) };
    check()?;
    copied
}

struct StagingTexture {
    size: ScreenSize,
    texture: ID3D11Texture2D,
}

impl StagingTexture {
    fn new(device: &ID3D11Device, size: ScreenSize) -> Result<Self, ScreenCaptureError> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size.width,
            Height: size.height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..Default::default()
        };
        let mut texture = None;
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }.map_err(native_error)?;
        Ok(Self {
            size,
            texture: texture.ok_or(ScreenCaptureError::InvalidFrame)?,
        })
    }
}

fn copy_mapping(
    size: ScreenSize,
    mapped: &D3D11_MAPPED_SUBRESOURCE,
    check: &impl Fn() -> Result<(), ScreenCaptureError>,
) -> Result<ScreenFrame, ScreenCaptureError> {
    if mapped.pData.is_null() {
        return Err(ScreenCaptureError::InvalidFrame);
    }
    let pitch = mapped.RowPitch as usize;
    let (row_bytes, mapped_bytes) = mapped_layout(size, pitch)?;
    // SAFETY: Map returned this staging texture and the format/dimensions have been checked.
    // Each copy stays within the last actual pixel of the mapped 2D subresource.
    let rows = unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), mapped_bytes) };
    let mut bgra = Vec::with_capacity(size.packed_len()?);
    for row in 0..size.height as usize {
        if row.is_multiple_of(ROWS_PER_ADMISSION_CHECK) {
            check()?;
        }
        let start = row * pitch;
        bgra.extend_from_slice(&rows[start..start + row_bytes]);
    }
    Ok(ScreenFrame { size, bgra })
}

fn screen_size(size: SizeInt32) -> Result<ScreenSize, ScreenCaptureError> {
    Ok(ScreenSize {
        width: u32::try_from(size.Width).map_err(|_| ScreenCaptureError::InvalidFrame)?,
        height: u32::try_from(size.Height).map_err(|_| ScreenCaptureError::InvalidFrame)?,
    })
}

fn check_capture(
    closed: &SourceClosure,
    cancel: &AtomicBool,
    deadline: Instant,
    admitted: &impl Fn() -> bool,
) -> Result<(), ScreenCaptureError> {
    if cancel.load(Ordering::Acquire) || !admitted() {
        return Err(ScreenCaptureError::Cancelled);
    }
    if closed.is_closed() {
        return Err(ScreenCaptureError::SourceUnavailable);
    }
    if Instant::now() >= deadline {
        return Err(ScreenCaptureError::TimedOut);
    }
    Ok(())
}

fn native_error(error: Error) -> ScreenCaptureError {
    if error.code() == E_ACCESSDENIED {
        ScreenCaptureError::AccessDenied
    } else {
        ScreenCaptureError::Native(error.code().0 as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_rechecks_admission_without_waiter_cancellation() {
        let closed = SourceClosure::default();
        let cancelled = AtomicBool::new(false);
        let current = AtomicBool::new(true);
        let admitted = || current.load(Ordering::Acquire);
        let deadline = Instant::now() + Duration::from_secs(30);
        assert_eq!(
            check_capture(&closed, &cancelled, deadline, &admitted),
            Ok(())
        );
        current.store(false, Ordering::Release);
        assert_eq!(
            check_capture(&closed, &cancelled, deadline, &admitted),
            Err(ScreenCaptureError::Cancelled)
        );
        assert!(!cancelled.load(Ordering::Acquire));
    }

    #[test]
    fn mapped_row_copy_drops_pixels_if_admission_changes_mid_frame() {
        let size = ScreenSize {
            width: 1,
            height: ROWS_PER_ADMISSION_CHECK as u32 + 1,
        };
        let mut pixels = vec![1_u8; size.packed_len().unwrap()];
        let mapping = D3D11_MAPPED_SUBRESOURCE {
            pData: pixels.as_mut_ptr().cast(),
            RowPitch: 4,
            ..Default::default()
        };
        let checks = AtomicUsize::new(0);
        let copied = copy_mapping(size, &mapping, &|| {
            if checks.fetch_add(1, Ordering::Relaxed) == 0 {
                Ok(())
            } else {
                Err(ScreenCaptureError::Cancelled)
            }
        });
        assert!(matches!(copied, Err(ScreenCaptureError::Cancelled)));
        assert_eq!(checks.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn picker_close_retires_active_subscriptions_once_and_fails_closed_for_a_late_subscriber() {
        let closure = SourceClosure::default();
        let close_count = Arc::new(AtomicUsize::new(0));
        let active_count = close_count.clone();
        let _subscription = closure
            .subscribe(move || {
                active_count.fetch_add(1, Ordering::Relaxed);
            })
            .unwrap();
        let detached = closure.subscribe(|| panic!("detached callback")).unwrap();
        drop(detached);

        closure.close();
        closure.close();
        assert_eq!(close_count.load(Ordering::Relaxed), 1);

        let late_count = close_count.clone();
        assert!(matches!(
            closure.subscribe(move || {
                late_count.fetch_add(1, Ordering::Relaxed);
            }),
            Err(ScreenCaptureError::SourceUnavailable)
        ));
        assert_eq!(close_count.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn closing_admission_keeps_running_and_queued_workers_counted() {
        static ADMISSION: CaptureAdmission = CaptureAdmission::new();
        let running = ADMISSION.reserve().unwrap();
        let queued = ADMISSION.reserve().unwrap();
        let launch = move || drop(queued);

        ADMISSION.set_blocked(true);
        assert!(matches!(
            ADMISSION.reserve(),
            Err(ScreenCaptureError::Suspended)
        ));
        assert!(!ADMISSION.is_drained());

        // A failed submission drops the closure while an earlier worker can still run.
        drop(launch);
        assert!(!ADMISSION.is_drained());
        drop(running);
        assert!(ADMISSION.is_drained());
        assert!(matches!(
            ADMISSION.reserve(),
            Err(ScreenCaptureError::Suspended)
        ));

        ADMISSION.set_blocked(false);
        let reopened = ADMISSION.reserve().unwrap();
        assert!(!ADMISSION.is_drained());
        drop(reopened);
        assert!(ADMISSION.is_drained());
    }

    #[test]
    fn dropping_a_blocking_waiter_keeps_the_lease_through_resource_cleanup() {
        const TIMEOUT: Duration = Duration::from_secs(10);
        static ADMISSION: CaptureAdmission = CaptureAdmission::new();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let (started, running) = mpsc::channel();
        let (release, finish) = mpsc::channel();
        let (cleaned, cleanup) = mpsc::channel();
        struct Cleanup(mpsc::Sender<bool>);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = self.0.send(!ADMISSION.is_drained());
            }
        }

        let lease = ADMISSION.reserve().unwrap();
        let job = runtime.spawn_blocking(move || {
            let _lease = lease;
            let _resources = Cleanup(cleaned);
            started.send(()).unwrap();
            finish.recv_timeout(TIMEOUT).unwrap();
        });
        running.recv_timeout(TIMEOUT).unwrap();

        ADMISSION.set_blocked(true);
        drop(job);
        assert!(!ADMISSION.is_drained());

        release.send(()).unwrap();
        assert!(cleanup.recv_timeout(TIMEOUT).unwrap());
        runtime.shutdown_timeout(TIMEOUT);
        assert!(ADMISSION.is_drained());
    }
}
