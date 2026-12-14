//! ONNX entry points and opt-in diagnostics. The Windows process owner is
//! shared with Whisper, but the replay modes apply to the ONNX encoder only.

use super::incidents::IncidentObserver;
use super::protocol::serve;
use super::timing::DecodeTimingObserver;
use super::{OrtDecodeTiming, OrtMode, OrtWorkerIncidents, ProcessEngine, WorkerBackend};
use crate::OrtInt8TdtEngine;
use freely_stt::tdt::MAX_MODEL_SAMPLES;
use freely_stt::{SpeechDecodeIntent, SpeechEngine, SpeechHypothesis, SttError};
use parking_lot::Mutex;
use std::io;
use std::os::windows::io::{AsHandle, OwnedHandle};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// One supervised ONNX Runtime process per speech engine, shared across audio sources.
pub struct OrtProcessEngine(ProcessEngine);

impl OrtProcessEngine {
    pub fn new(model_root: impl AsRef<Path>, executable: impl AsRef<Path>) -> Self {
        Self::new_with_mode(model_root.as_ref(), executable.as_ref(), OrtMode::Standard)
    }

    /// Starts a separate worker for a short ONNX speech probe with idle spinning disabled.
    pub fn new_without_intra_op_spinning(
        model_root: impl AsRef<Path>,
        executable: impl AsRef<Path>,
    ) -> Self {
        Self::new_with_mode(
            model_root.as_ref(),
            executable.as_ref(),
            OrtMode::WithoutIntraOpSpinning,
        )
    }

    /// Starts a diagnostic worker that removes verified padding in the initial encoder pass.
    pub fn new_with_cropped_actual_mel(
        model_root: impl AsRef<Path>,
        executable: impl AsRef<Path>,
    ) -> Self {
        Self::new_with_mode(
            model_root.as_ref(),
            executable.as_ref(),
            OrtMode::CropActualMel,
        )
    }

    /// Crops mel padding only for explicitly partial windows in a diagnostic replay.
    pub fn new_with_cropped_partial_actual_mel(
        model_root: impl AsRef<Path>,
        executable: impl AsRef<Path>,
    ) -> Self {
        Self::new_with_mode(
            model_root.as_ref(),
            executable.as_ref(),
            OrtMode::CropPartialActualMel,
        )
    }

    fn new_with_mode(model_root: &Path, executable: &Path, mode: OrtMode) -> Self {
        Self(ProcessEngine::new(
            model_root,
            executable,
            WorkerBackend::Ort(mode),
        ))
    }

    /// The worker being loaded or serving inference, without locking the engine.
    pub fn worker_pid(&self) -> Option<u32> {
        self.0.worker_pid()
    }

    /// Holds the actual owned child identity for a diagnostic that prohibits respawn.
    #[doc(hidden)]
    pub fn pin_loaded_worker_for_diagnostics(
        &self,
        cancel: &AtomicBool,
    ) -> Result<OwnedHandle, SttError> {
        let mut worker = self.0.worker.lock();
        self.0.ensure_worker(&mut worker, || {
            self.0.unloading() || cancel.load(Ordering::Acquire)
        })?;
        let child = &worker.as_ref().ok_or(SttError::NotLoaded)?.child.child;
        Ok(child.as_handle().try_clone_to_owned()?)
    }

    /// Uses a loaded diagnostic worker without starting a new process.
    #[doc(hidden)]
    pub fn transcribe_loaded_for_diagnostics(
        &self,
        samples: &[f32],
        cancel: &AtomicBool,
    ) -> Result<SpeechHypothesis, SttError> {
        self.0
            .transcribe_inner(samples, cancel, SpeechDecodeIntent::Final, false)
    }

    /// Retains a short incident history for the explicitly opted-in speech replay.
    pub fn enable_incident_observation(&mut self) {
        self.0.observer = Some(Mutex::new(IncidentObserver::new()));
    }

    pub fn incidents(&self) -> OrtWorkerIncidents {
        self.0
            .observer
            .as_ref()
            .map_or_else(OrtWorkerIncidents::default, |observer| {
                observer.lock().snapshot()
            })
    }

    /// Opt-in timing for a bounded offline replay. Normal speech does not read this clock.
    pub fn enable_decode_timing(&mut self) {
        self.0.decode_timing = Some(Box::new(Mutex::new(DecodeTimingObserver::default())));
    }

    /// Consumes the timing samples and returns aggregate values only.
    pub fn take_decode_timing(&self) -> Option<OrtDecodeTiming> {
        self.0
            .decode_timing
            .as_ref()
            .map(|observer| std::mem::take(&mut *observer.lock()).finish())
    }
}

impl SpeechEngine for OrtProcessEngine {
    fn ensure_loaded(&self) -> Result<(), SttError> {
        self.0.ensure_loaded()
    }

    fn ensure_loaded_with_cancel(&self, cancel: &AtomicBool) -> Result<(), SttError> {
        self.0.ensure_loaded_with_cancel(cancel)
    }

    fn unload(&self) {
        self.0.unload();
    }

    fn is_loaded(&self) -> bool {
        self.0.is_loaded()
    }

    fn backend_name(&self) -> &'static str {
        "onnx-process-int8-tdt-v3"
    }

    fn transcribe(
        &self,
        samples: &[f32],
        cancel: &AtomicBool,
    ) -> Result<SpeechHypothesis, SttError> {
        self.0
            .transcribe(samples, cancel, SpeechDecodeIntent::Final)
    }

    fn transcribe_with_intent(
        &self,
        samples: &[f32],
        cancel: &AtomicBool,
        intent: SpeechDecodeIntent,
    ) -> Result<SpeechHypothesis, SttError> {
        self.0.transcribe(samples, cancel, intent)
    }
}

pub fn run_ort_worker(model_root: impl AsRef<Path>) -> Result<(), SttError> {
    run_configured_ort_worker(model_root.as_ref(), OrtMode::Standard)
}

pub fn run_ort_worker_without_intra_op_spinning(
    model_root: impl AsRef<Path>,
) -> Result<(), SttError> {
    run_configured_ort_worker(model_root.as_ref(), OrtMode::WithoutIntraOpSpinning)
}

pub fn run_ort_worker_with_cropped_actual_mel(
    model_root: impl AsRef<Path>,
) -> Result<(), SttError> {
    run_configured_ort_worker(model_root.as_ref(), OrtMode::CropActualMel)
}

pub fn run_ort_worker_with_cropped_partial_actual_mel(
    model_root: impl AsRef<Path>,
) -> Result<(), SttError> {
    run_configured_ort_worker(model_root.as_ref(), OrtMode::CropPartialActualMel)
}

fn run_configured_ort_worker(model_root: &Path, mode: OrtMode) -> Result<(), SttError> {
    if !model_root.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "worker model path must be absolute",
        )
        .into());
    }
    let engine = OrtInt8TdtEngine::new(model_root)
        .map_err(|error| SttError::LoadFailed(error.to_string()))?;
    let engine = match mode {
        OrtMode::Standard => engine,
        OrtMode::WithoutIntraOpSpinning => engine.without_intra_op_spinning(),
        OrtMode::CropActualMel => engine.with_cropped_actual_mel(),
        OrtMode::CropPartialActualMel => engine.with_cropped_partial_actual_mel(),
    };
    serve(io::stdin(), io::stdout().lock(), &engine, MAX_MODEL_SAMPLES)
}
