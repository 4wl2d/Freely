#[cfg(target_os = "macos")]
pub mod audio_capture;
#[cfg(target_os = "macos")]
pub mod audio_tap;
#[cfg(target_os = "macos")]
pub mod coreml_process;
#[cfg(target_os = "macos")]
pub mod coreml_tdt;
#[cfg(target_os = "macos")]
pub mod memory;
#[cfg(target_os = "macos")]
pub mod panel;
#[cfg(target_os = "macos")]
pub mod presentation_stream;
#[cfg(target_os = "macos")]
pub mod presentation_window;
#[cfg(target_os = "macos")]
pub mod screen_capture;

#[cfg(target_os = "macos")]
pub use coreml_process::{run_coreml_worker, CoreMlProcessEngine, CoreMlWorkerIncidents};
#[cfg(all(target_os = "macos", feature = "whisper-local"))]
pub use coreml_process::{run_whisper_worker, MacSpeechProcessEngine, WHISPER_WORKER_FLAG};
#[cfg(target_os = "macos")]
pub use coreml_tdt::CoreMlTdtEngine;
#[cfg(target_os = "macos")]
pub use memory::{current_process_memory, ProcessMemorySnapshot};

/// Desktop and Preview each run the launcher, panel, host and session separately.
#[cfg(target_os = "macos")]
fn is_freely_bundle(bundle: &str) -> bool {
    matches!(bundle, "local.freely.app" | "local.freely.rust-preview")
        || bundle.starts_with("local.freely.app.")
        || bundle.starts_with("local.freely.rust-preview.")
}
