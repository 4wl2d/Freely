use super::SetupWindow;
use anyhow::{bail, Context as _, Result};
use freely_platform_win::ort_tdt::verify_runtime;
use gpui::{AsyncApp, Window, WindowHandle};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use serde::Serialize;
use std::fs::OpenOptions;
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
    GetPixel, ReleaseDC, SelectObject, CLR_INVALID, HDC,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS, PW_CLIENTONLY};
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetClientRect, IsWindowVisible, SetWindowPos, WindowFromPoint, GA_ROOT,
    HWND_TOPMOST, PW_RENDERFULLCONTENT, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
};

pub(super) const INITIAL_COLOR: u32 = 0x0000ff;
const REPAINT_COLOR: u32 = 0x00ff00;
const PAINT_POLL: Duration = Duration::from_millis(40);
const PAINT_TIMEOUT: Duration = Duration::from_secs(5);
const APP_TIMEOUT: Duration = Duration::from_secs(25);

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SmokeResult {
    schema_version: u8,
    architecture: &'static str,
    rendered: bool,
    repainted: bool,
    first_frame_readback: &'static str,
    repaint_readback: &'static str,
    onnx_runtime_loaded: bool,
    renderer: Option<gpui::GpuSpecs>,
}

/// GPUI initialization or the desktop compositor can fail before the event loop is responsive.
/// Dropping the sender when application startup returns disarms this process-local deadline.
pub(super) fn start_deadline() -> Result<SyncSender<()>> {
    let (sender, receiver) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("freely-smoke-deadline".into())
        .spawn(move || {
            if let Err(RecvTimeoutError::Timeout) = receiver.recv_timeout(APP_TIMEOUT) {
                eprintln!("Freely smoke verification timed out");
                std::process::exit(1);
            }
        })
        .context("starting the smoke deadline")?;
    Ok(sender)
}

pub(super) async fn run(
    view: WindowHandle<SetupWindow>,
    cx: &mut AsyncApp,
    output: &Path,
) -> Result<()> {
    let architecture = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        _ => bail!("unsupported Windows process architecture"),
    };
    if std::env::var_os("ORT_DYLIB_PATH").is_some_and(|path| !path.is_empty()) {
        bail!("installed smoke must use the bundled ONNX Runtime");
    }

    let window = view.update(cx, |_, window, _| {
        window.activate_window();
        hwnd(window)
    })??;
    // A runner's shell may retain the foreground after the programmatic activate.
    // Pin only this disposable smoke window above it while reading composed pixels.
    unsafe {
        SetWindowPos(
            window,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )
    }
    .context("showing the installed smoke window")?;
    cx.background_executor()
        .spawn(async { verify_runtime() })
        .await
        .context("initializing bundled ONNX Runtime")?;
    eprintln!("Installed Freely loaded its ONNX Runtime");
    let first_frame_readback = await_color(window, cx, INITIAL_COLOR)
        .await
        .context("first paint")?;
    view.update(cx, |setup, _, cx| {
        setup.smoke_color = Some(REPAINT_COLOR);
        cx.notify();
    })?;
    let repaint_readback = await_color(window, cx, REPAINT_COLOR)
        .await
        .context("repaint")?;
    let renderer = view
        .update(cx, |_, window, _| window.gpu_specs())
        .ok()
        .flatten();

    let result = SmokeResult {
        schema_version: 1,
        architecture,
        rendered: true,
        repainted: true,
        first_frame_readback,
        repaint_readback,
        onnx_runtime_loaded: true,
        renderer,
    };
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)
        .context("creating smoke result file")?;
    serde_json::to_writer(file, &result).context("writing smoke result")
}

async fn await_color(window: HWND, cx: &mut AsyncApp, expected: u32) -> Result<&'static str> {
    let started = Instant::now();
    loop {
        let visible = screen_pixel(window);
        if color_matches(visible, expected) {
            return Ok("composedDesktop");
        }
        // PrintWindow reads only our own client region. A blank, stale or failed
        // readback cannot satisfy the two distinct, ordered smoke colors.
        let printed = if started.elapsed() >= Duration::from_secs(1) {
            print_window_pixel(window)
        } else {
            None
        };
        if color_matches(printed, expected) {
            return Ok("windowReadback");
        }
        if started.elapsed() >= PAINT_TIMEOUT {
            bail!("Expected Freely frame {expected:#08x}; desktop pixel {visible:?}, own window pixel {printed:?}");
        }
        cx.background_executor().timer(PAINT_POLL).await;
    }
}

fn hwnd(window: &Window) -> Result<HWND> {
    let handle = HasWindowHandle::window_handle(window)
        .map_err(|error| anyhow::anyhow!("GPUI window handle is unavailable: {error}"))?;
    match handle.as_raw() {
        RawWindowHandle::Win32(handle) => Ok(HWND(handle.hwnd.get() as *mut _)),
        _ => bail!("GPUI did not create a Win32 window"),
    }
}

fn client_size(window: HWND) -> Option<RECT> {
    let mut client = RECT::default();
    unsafe { GetClientRect(window, &mut client) }.ok()?;
    (client.right >= 64 && client.bottom >= 64).then_some(client)
}

fn sample_point(client: RECT) -> POINT {
    POINT {
        x: client.right / 2,
        y: client.bottom - 20,
    }
}

fn screen_pixel(window: HWND) -> Option<u32> {
    // GPUI's frame callback runs before Present and the renderer logs rather than returns
    // presentation errors. Sample the composed desktop where this application's own visible
    // window is on top, near the center of the strip we draw at the bottom of its client area.
    unsafe {
        if !IsWindowVisible(window).as_bool() || DwmFlush().is_err() {
            return None;
        }
        let mut point = sample_point(client_size(window)?);
        if !ClientToScreen(window, &mut point).as_bool()
            || GetAncestor(WindowFromPoint(point), GA_ROOT) != window
        {
            return None;
        }

        let dc = GetDC(None);
        if dc.is_invalid() {
            return None;
        }
        let observed = read_pixel(dc, point);
        let _ = ReleaseDC(None, dc);
        observed
    }
}

fn print_window_pixel(window: HWND) -> Option<u32> {
    let client = client_size(window)?;
    if client.right > 4096 || client.bottom > 4096 {
        return None;
    }
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return None;
        }
        let copy = CreateCompatibleDC(Some(screen));
        let image = CreateCompatibleBitmap(screen, client.right, client.bottom);
        let _ = ReleaseDC(None, screen);
        let observed = if !copy.is_invalid() && !image.is_invalid() {
            let previous = SelectObject(copy, image.into());
            if previous.is_invalid() {
                None
            } else {
                let flags = PRINT_WINDOW_FLAGS(PW_CLIENTONLY.0 | PW_RENDERFULLCONTENT);
                let observed = PrintWindow(window, copy, flags)
                    .as_bool()
                    .then(|| read_pixel(copy, sample_point(client)))
                    .flatten();
                let _ = SelectObject(copy, previous);
                observed
            }
        } else {
            None
        };
        if !image.is_invalid() {
            let _ = DeleteObject(image.into());
        }
        if !copy.is_invalid() {
            let _ = DeleteDC(copy);
        }
        observed
    }
}

fn read_pixel(dc: HDC, point: POINT) -> Option<u32> {
    let color = unsafe { GetPixel(dc, point.x, point.y) }.0;
    (color != CLR_INVALID)
        .then_some(((color & 0xff) << 16) | (color & 0xff00) | ((color >> 16) & 0xff))
}

fn color_matches(actual: Option<u32>, expected: u32) -> bool {
    actual.is_some_and(|actual| {
        [0, 8, 16]
            .iter()
            .all(|offset| channel(actual, *offset).abs_diff(channel(expected, *offset)) <= 4)
    })
}

fn channel(rgb: u32, offset: u32) -> u8 {
    (rgb >> offset) as u8
}
