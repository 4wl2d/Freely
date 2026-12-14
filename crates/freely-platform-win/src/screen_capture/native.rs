//! Picker and D3D11 capture resources. A frame is closed before its pool
//! and a mapped texture is always unmapped, including on cancellation.

use super::lifecycle::{
    check_capture, ScreenSourceClosedSubscription, SourceClosure, CAPTURE_ADMISSION,
};
use super::{
    copy_mapped_rows, CopyRegion, ScreenCaptureError, ScreenCrop, ScreenFrame, ScreenSize,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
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
const CAPTURE_PIXEL_FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;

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
    let source = CaptureItem::observe(item, move || on_close.close())?;
    Ok(Some(WindowsScreenSource {
        selection: Arc::new(Selection {
            source,
            closed,
            busy: AtomicBool::new(false),
        }),
    }))
}

#[derive(Clone)]
pub struct WindowsScreenSource {
    selection: Arc<Selection>,
}

/// Own one WinRT Closed registration for exactly the item's lifetime.
struct CaptureItem {
    item: GraphicsCaptureItem,
    closed: i64,
}

impl CaptureItem {
    fn observe(
        item: GraphicsCaptureItem,
        on_close: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, ScreenCaptureError> {
        let handler = TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_, _| {
            on_close();
            Ok(())
        });
        let closed = item.Closed(&handler).map_err(native_error)?;
        Ok(Self { item, closed })
    }
}

impl Drop for CaptureItem {
    fn drop(&mut self) {
        let _ = self.item.RemoveClosed(self.closed);
    }
}

struct Selection {
    source: CaptureItem,
    closed: Arc<SourceClosure>,
    busy: AtomicBool,
}

impl Drop for Selection {
    fn drop(&mut self) {
        self.closed.close();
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
        let size = screen_size(self.selection.source.item.Size().map_err(native_error)?)?;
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
            .source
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
        if !self.is_available() {
            return Err(ScreenCaptureError::SourceUnavailable);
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

struct Frame(Direct3D11CaptureFrame);

impl Drop for Frame {
    fn drop(&mut self) {
        let _ = self.0.Close();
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

    fn try_frame(&self) -> Result<Option<Frame>, ScreenCaptureError> {
        match self.pool.TryGetNextFrame() {
            Ok(frame) => Ok(Some(Frame(frame))),
            // A queued notification can outlive its frame, especially after Recreate.
            Err(error) if error.code() == E_POINTER => Ok(None),
            Err(error) => Err(native_error(error)),
        }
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

    let initial = selection.source.item.Size().map_err(native_error)?;
    CopyRegion::for_frame(screen_size(initial)?, crop)?;
    let (device, context) = create_device()?;
    let (operation, receiver) = CapturePool::new(&device, &selection.source.item, initial)?;
    check()?;
    operation.session().StartCapture().map_err(native_error)?;

    let frame = loop {
        check()?;
        match receiver.recv_timeout(CANCEL_POLL) {
            Ok(()) => {
                check()?;
                if let Some(frame) = operation.try_frame()? {
                    break frame;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(ScreenCaptureError::WorkerStopped)
            }
        }
    };
    let result = copy_frame(&frame.0, &device, &context, initial, crop, &mut None, check);
    drop(frame);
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
    let copied = {
        let _mapped = MappedTexture {
            context,
            texture: staging,
        };
        // SAFETY: D3D11 has mapped the validated staging texture. The guard
        // holds it mapped until the last row (or cancellation) is processed.
        unsafe {
            copy_mapped_rows(
                output,
                mapping.pData.cast(),
                mapping.RowPitch as usize,
                &check,
            )
        }
    };
    check()?;
    copied
}

struct MappedTexture<'a> {
    context: &'a ID3D11DeviceContext,
    texture: &'a ID3D11Texture2D,
}

impl Drop for MappedTexture<'_> {
    fn drop(&mut self) {
        unsafe { self.context.Unmap(self.texture, 0) };
    }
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

fn screen_size(size: SizeInt32) -> Result<ScreenSize, ScreenCaptureError> {
    Ok(ScreenSize {
        width: u32::try_from(size.Width).map_err(|_| ScreenCaptureError::InvalidFrame)?,
        height: u32::try_from(size.Height).map_err(|_| ScreenCaptureError::InvalidFrame)?,
    })
}

fn native_error(error: Error) -> ScreenCaptureError {
    if error.code() == E_ACCESSDENIED {
        ScreenCaptureError::AccessDenied
    } else {
        ScreenCaptureError::Native(error.code().0 as u32)
    }
}
