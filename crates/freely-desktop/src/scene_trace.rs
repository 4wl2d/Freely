//! Opt-in, content-free timing of text elements written to the GPUI scene.

use gpui::{
    px, AnyElement, App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId,
    IntoElement, LayoutId, Pixels, Window,
};
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use uuid::Uuid;

const MAX_SAMPLES: usize = 16_384;
const QUEUE_SIZE: usize = 256;
pub const BENCHMARK_SCENE_DIR_ENV: &str = "FREELY_BENCHMARK_SCENE_DIR";

static DIRECTORY: LazyLock<Option<PathBuf>> = LazyLock::new(|| {
    let directory = std::env::var_os(BENCHMARK_SCENE_DIR_ENV)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    #[cfg(target_os = "windows")]
    let directory = directory.and_then(windows_benchmark_directory);
    directory
});
static RECORDER: LazyLock<Option<Recorder>> = LazyLock::new(Recorder::open);

pub fn benchmark_directory() -> Option<&'static Path> {
    DIRECTORY.as_deref()
}

#[cfg(target_os = "windows")]
fn windows_benchmark_directory(path: PathBuf) -> Option<PathBuf> {
    use std::path::{Component, Prefix};
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE};

    let local_drive = |path: &Path| {
        let Some(Component::Prefix(prefix)) = path.components().next() else {
            return false;
        };
        let drive = match prefix.kind() {
            Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => drive,
            _ => return false,
        };
        let root = [u16::from(drive), u16::from(b':'), u16::from(b'\\'), 0];
        // GetDriveTypeW reads this NUL-terminated drive root during the call.
        let kind = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) };
        matches!(kind, DRIVE_FIXED | DRIVE_RAMDISK | DRIVE_REMOVABLE)
    };
    if !path.is_absolute() || !local_drive(&path) {
        return None;
    }
    let resolved = path.canonicalize().ok()?;
    (local_drive(&resolved) && resolved.is_dir()).then_some(resolved)
}

pub fn enabled() -> bool {
    benchmark_directory().is_some()
}

pub fn enable_session_diagnostics() {
    if enabled() {
        freely_diag::FREELY_LOG.set_verbose(true);
    }
}

/// Write the ended session's admission evidence on a worker, outside GPUI.
pub async fn export_automatic_help(session_id: Option<Uuid>) {
    let (Some(session_id), Some(directory)) = (session_id, benchmark_directory()) else {
        return;
    };
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        let report = AutomaticHelpReport {
            trace: freely_diag::FREELY_LOG.automatic_help_trace(session_id),
            capture_clock_anchor: capture_clock_anchor(),
        };
        let mut bytes = serde_json::to_vec(&report)?;
        bytes.push(b'\n');
        let file_name = format!("automatic-help-{}-{session_id}.json", std::process::id());
        create_trace_file(&directory.join(file_name))?.write_all(&bytes)?;
        Ok(())
    })
    .await;
    if !matches!(result, Ok(Ok(()))) {
        tracing::warn!("Failed to write automatic-help benchmark evidence");
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AutomaticHelpReport {
    #[serde(flatten)]
    trace: freely_diag::AutomaticHelpTrace,
    capture_clock_anchor: Option<CaptureClockAnchor>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CaptureClockAnchor {
    clock: &'static str,
    host_before_ns: u64,
    capture_clock_seconds: f64,
    host_after_ns: u64,
}

fn capture_clock_anchor() -> Option<CaptureClockAnchor> {
    let host_before_ns = clock_ns()?;
    let capture_clock_seconds = freely_audio::monotonic_uptime_seconds();
    let host_after_ns = clock_ns()?;
    (host_before_ns <= host_after_ns).then_some(CaptureClockAnchor {
        clock: CLOCK_NAME,
        host_before_ns,
        capture_clock_seconds,
        host_after_ns,
    })
}

fn create_trace_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "surface", rename_all = "snake_case")]
pub enum TextScene {
    Transcript {
        segment_id: Uuid,
        revision: u64,
        final_text: bool,
    },
    Answer {
        generation_id: Uuid,
        completed: bool,
    },
}

#[derive(Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Event {
    ScenePainted {
        clock: &'static str,
        timestamp_ns: u64,
        #[serde(flatten)]
        text: TextScene,
    },
    TraceIncomplete,
}

struct Recorder {
    sender: SyncSender<Event>,
    seen: Mutex<HashSet<TextScene>>,
    incomplete: Arc<AtomicBool>,
}

impl Recorder {
    fn open() -> Option<Self> {
        let directory = benchmark_directory()?;
        let file_name = format!("scene-{}-{}.jsonl", std::process::id(), Uuid::new_v4());
        let mut file = create_trace_file(&directory.join(file_name)).ok()?;
        let (sender, receiver) = mpsc::sync_channel(QUEUE_SIZE);
        let incomplete = Arc::new(AtomicBool::new(false));
        let lost = Arc::clone(&incomplete);
        std::thread::Builder::new()
            .name("freely-scene-trace".into())
            .spawn(move || loop {
                let event = if lost.load(Ordering::Acquire) {
                    Event::TraceIncomplete
                } else {
                    match receiver.recv_timeout(Duration::from_millis(100)) {
                        Ok(event) => event,
                        Err(RecvTimeoutError::Timeout) => continue,
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                };
                let Ok(mut line) = serde_json::to_vec(&event) else {
                    break;
                };
                line.push(b'\n');
                if file.write_all(&line).is_err() || matches!(event, Event::TraceIncomplete) {
                    break;
                }
            })
            .ok()?;
        Some(Self {
            sender,
            seen: Mutex::default(),
            incomplete,
        })
    }

    fn record(&self, text: TextScene, timestamp_ns: u64) {
        if self.incomplete.load(Ordering::Acquire) {
            return;
        }
        let mut seen = self.seen.lock();
        if seen.contains(&text) {
            return;
        }
        if seen.len() < MAX_SAMPLES
            && self
                .sender
                .try_send(Event::ScenePainted {
                    clock: CLOCK_NAME,
                    timestamp_ns,
                    text,
                })
                .is_ok()
        {
            seen.insert(text);
        } else {
            self.incomplete.store(true, Ordering::Release);
        }
    }
}

/// Observe the layout and paint of the original text element without inserting
/// a container or changing its position.
pub fn observe(element: impl IntoElement, scene: Option<TextScene>) -> AnyElement {
    let element = element.into_element();
    // Open the opt-in sidecar outside the element paint callback.
    match scene.filter(|_| enabled() && RECORDER.is_some()) {
        Some(scene) => Observed { element, scene }.into_any(),
        None => element.into_any(),
    }
}

struct Observed<E> {
    element: E,
    scene: TextScene,
}

impl<E: Element> IntoElement for Observed<E> {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl<E: Element> Element for Observed<E> {
    type RequestLayoutState = E::RequestLayoutState;
    type PrepaintState = E::PrepaintState;

    fn id(&self) -> Option<ElementId> {
        self.element.id()
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        self.element.source_location()
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        self.element.request_layout(id, inspector, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.element
            .prepaint(id, inspector, bounds, state, window, cx)
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.element
            .paint(id, inspector, bounds, state, prepaint, window, cx);
        let clip = window.content_mask().bounds;
        if bounds.size.width > px(0.)
            && bounds.size.height > px(0.)
            && clip.size.width > px(0.)
            && clip.size.height > px(0.)
            && bounds.intersects(&clip)
        {
            if let (Some(recorder), Some(timestamp_ns)) = (RECORDER.as_ref(), clock_ns()) {
                // A generation can complete before its first answer scene.
                if let TextScene::Answer {
                    generation_id,
                    completed: true,
                } = self.scene
                {
                    recorder.record(
                        TextScene::Answer {
                            generation_id,
                            completed: false,
                        },
                        timestamp_ns,
                    );
                }
                recorder.record(self.scene, timestamp_ns);
            }
        }
    }
}

#[cfg(target_os = "macos")]
const CLOCK_NAME: &str = "macos_uptime_raw";

#[cfg(target_os = "macos")]
fn clock_ns() -> Option<u64> {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { libc::clock_gettime(libc::CLOCK_UPTIME_RAW, &mut time) } != 0 {
        return None;
    }
    u64::try_from(time.tv_sec)
        .ok()?
        .checked_mul(1_000_000_000)?
        .checked_add(u64::try_from(time.tv_nsec).ok()?)
}

#[cfg(target_os = "windows")]
const CLOCK_NAME: &str = "windows_qpc";

#[cfg(target_os = "windows")]
/// Nanoseconds on the system-wide Windows performance counter.
pub fn clock_ns() -> Option<u64> {
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

    static FREQUENCY: LazyLock<Option<u64>> = LazyLock::new(|| {
        let mut frequency = 0;
        unsafe { QueryPerformanceFrequency(&mut frequency) }.ok()?;
        u64::try_from(frequency)
            .ok()
            .filter(|frequency| *frequency != 0)
    });
    let frequency = (*FREQUENCY)?;
    let mut count = 0;
    unsafe { QueryPerformanceCounter(&mut count) }.ok()?;
    let ticks = u128::try_from(count).ok()?;
    u64::try_from(ticks * 1_000_000_000 / u128::from(frequency)).ok()
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;

    #[test]
    fn windows_benchmark_directory_requires_an_existing_local_folder() {
        let folder = tempfile::tempdir().unwrap();
        assert_eq!(
            windows_benchmark_directory(folder.path().to_path_buf()),
            Some(folder.path().canonicalize().unwrap())
        );
        let file = folder.path().join("fixture.txt");
        File::create(&file).unwrap();
        for invalid in [
            file,
            folder.path().join("missing"),
            PathBuf::from("relative"),
            PathBuf::from(r"\\server\share\trace"),
            PathBuf::from(r"\\?\UNC\server\share\trace"),
        ] {
            assert!(windows_benchmark_directory(invalid).is_none());
        }
    }
}
