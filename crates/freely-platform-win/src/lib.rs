#[cfg(any(target_os = "windows", test))]
mod ort_process;
pub mod ort_tdt;
pub mod panel_win;
#[cfg(any(target_os = "windows", test))]
pub mod screen_capture;
pub mod wasapi_capture;
pub mod wasapi_loopback;

#[cfg(target_os = "windows")]
pub use ort_process::{run_ort_worker, OrtProcessEngine, ORT_WORKER_FLAG};
pub use ort_tdt::{OrtInt8TdtEngine, OrtModelInstallation};
