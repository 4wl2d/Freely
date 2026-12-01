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
use windows::Win32::Graphics::Gdi::{ClientToScreen, GetDC, GetPixel, ReleaseDC, CLR_INVALID};
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetClientRect, IsWindowVisible, WindowFromPoint, GA_ROOT,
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
    onnx_runtime_loaded: bool,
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

    view.update(cx, |_, window, _| window.activate_window())?;
    await_color(view, cx, INITIAL_COLOR)
        .await
        .context("first paint")?;
    view.update(cx, |setup, _, cx| {
        setup.smoke_color = Some(REPAINT_COLOR);
        cx.notify();
    })?;
    await_color(view, cx, REPAINT_COLOR)
        .await
        .context("repaint")?;
    cx.background_executor()
        .spawn(async { verify_runtime() })
        .await
        .context("initializing bundled ONNX Runtime")?;

    let result = SmokeResult {
        schema_version: 1,
        architecture,
        rendered: true,
        repainted: true,
        onnx_runtime_loaded: true,
    };
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)
        .context("creating smoke result file")?;
    serde_json::to_writer(file, &result).context("writing smoke result")
}

async fn await_color(
    view: WindowHandle<SetupWindow>,
    cx: &mut AsyncApp,
    expected: u32,
) -> Result<()> {
    let deadline = Instant::now() + PAINT_TIMEOUT;
    loop {
        if screen_pixel_matches(view.update(cx, |_, window, _| hwnd(window))??, expected) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!("Freely's rendered client area is not visible on the desktop");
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

fn screen_pixel_matches(window: HWND, expected: u32) -> bool {
    // GPUI's frame callback runs before Present and the renderer logs rather than returns
    // presentation errors. Sample the composed desktop where this application's own visible
    // window is on top, near the center of the strip we draw at the bottom of its client area.
    unsafe {
        let mut client = RECT::default();
        if !IsWindowVisible(window).as_bool()
            || GetClientRect(window, &mut client).is_err()
            || client.right < 32
            || client.bottom < 32
            || DwmFlush().is_err()
        {
            return false;
        }
        let mut point = POINT {
            x: client.right / 2,
            y: client.bottom - 8,
        };
        if !ClientToScreen(window, &mut point).as_bool()
            || GetAncestor(WindowFromPoint(point), GA_ROOT) != window
        {
            return false;
        }

        let dc = GetDC(None);
        if dc.is_invalid() {
            return false;
        }
        let observed = GetPixel(dc, point.x, point.y).0;
        let _ = ReleaseDC(None, dc);
        let rgb = ((observed & 0xff) << 16) | (observed & 0xff00) | ((observed >> 16) & 0xff);
        observed != CLR_INVALID
            && [0, 8, 16]
                .iter()
                .all(|offset| channel(rgb, *offset).abs_diff(channel(expected, *offset)) <= 4)
    }
}

fn channel(rgb: u32, offset: u32) -> u8 {
    (rgb >> offset) as u8
}
