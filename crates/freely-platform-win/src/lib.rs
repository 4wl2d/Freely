#[cfg(any(target_os = "windows", test))]
mod ort_process;
pub mod ort_tdt;
pub mod panel_win;
#[cfg(any(target_os = "windows", test))]
pub mod screen_capture;
pub mod wasapi_capture;
pub mod wasapi_loopback;

#[cfg(target_os = "windows")]
pub use ort_process::{
    run_ort_worker, run_ort_worker_with_cropped_actual_mel,
    run_ort_worker_with_cropped_partial_actual_mel, run_ort_worker_without_intra_op_spinning,
    OrtDecodeTiming, OrtProcessEngine, OrtWorkerIncidents, ORT_CROP_ACTUAL_MEL_WORKER_FLAG,
    ORT_CROP_PARTIAL_ACTUAL_MEL_WORKER_FLAG, ORT_NO_SPINNING_WORKER_FLAG, ORT_WORKER_FLAG,
};
#[cfg(all(target_os = "windows", feature = "whisper-local"))]
pub use ort_process::{run_whisper_worker, WhisperProcessEngine, WHISPER_WORKER_FLAG};
pub use ort_tdt::{OrtInt8TdtEngine, OrtModelInstallation};
