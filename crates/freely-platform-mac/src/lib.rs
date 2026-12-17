//! macOS adapters for Core Audio, Core ML, ScreenCaptureKit and AppKit.
//! Native handles live here. The host and desktop crates decide when to
//! start and stop each resource and how to present errors to the user.

#![cfg(target_os = "macos")]

pub mod audio_capture;
mod audio_properties;
pub mod audio_tap;
pub mod capture_privacy;
mod clock;
pub mod coreml_process;
pub mod coreml_tdt;
pub mod memory;
pub mod panel;
pub mod presentation_stream;
pub mod presentation_window;
pub mod screen_capture;

pub use clock::raw_uptime_ns;
pub use coreml_process::{run_coreml_worker, CoreMlProcessEngine, CoreMlWorkerIncidents};
#[cfg(feature = "whisper-local")]
pub use coreml_process::{run_whisper_worker, MacSpeechProcessEngine, WHISPER_WORKER_FLAG};
pub use coreml_tdt::CoreMlTdtEngine;
pub use memory::{current_process_memory, ProcessMemorySnapshot};

/// Desktop and Preview each run the launcher, panel, host and session separately.
fn is_freely_bundle(bundle: &str) -> bool {
    matches!(bundle, "local.freely.app" | "local.freely.rust-preview")
        || bundle.starts_with("local.freely.app.")
        || bundle.starts_with("local.freely.rust-preview.")
}
