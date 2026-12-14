//! A local speech engine owns its job, pipes and current worker identity.
//! Only the pipe bridge and protocol are portable to non-Windows tests.

mod bridge;
mod incidents;
#[cfg(target_os = "windows")]
mod job;
#[cfg(target_os = "windows")]
mod ort;
mod protocol;
mod timing;
#[cfg(all(target_os = "windows", feature = "whisper-local"))]
mod whisper;

#[cfg(target_os = "windows")]
pub use incidents::OrtWorkerIncidents;
#[cfg(target_os = "windows")]
pub use ort::{
    run_ort_worker, run_ort_worker_with_cropped_actual_mel,
    run_ort_worker_with_cropped_partial_actual_mel, run_ort_worker_without_intra_op_spinning,
    OrtProcessEngine,
};
#[cfg(target_os = "windows")]
pub use timing::OrtDecodeTiming;
#[cfg(all(target_os = "windows", feature = "whisper-local"))]
pub use whisper::{run_whisper_worker, WhisperProcessEngine, WHISPER_WORKER_FLAG};

#[cfg(any(all(target_os = "windows", feature = "whisper-local"), test))]
use freely_stt::whisper_models::WHISPER_MAX_MODEL_SAMPLES;
use freely_stt::worker_protocol::{is_disconnected, is_worker_deadline};
use incidents::WorkerReason;
use std::time::Duration;
#[cfg(target_os = "windows")]
use {
    bridge::{decode, wait_ready, PipeBridge},
    freely_stt::tdt::MAX_MODEL_SAMPLES,
    freely_stt::worker_protocol::{decode_transport_error, invalid_protocol},
    freely_stt::{SpeechDecodeIntent, SpeechHypothesis, SttError},
    incidents::{IncidentObserver, WorkerPhase},
    job::JobChild,
    parking_lot::Mutex,
    std::io,
    std::path::{Path, PathBuf},
    std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
    std::time::Instant,
    timing::DecodeTimingObserver,
};

#[cfg(target_os = "windows")]
pub const ORT_WORKER_FLAG: &str = "--internal-ort-worker";
#[cfg(target_os = "windows")]
pub const ORT_NO_SPINNING_WORKER_FLAG: &str = "--internal-ort-worker-no-intra-spinning";
#[cfg(target_os = "windows")]
pub const ORT_CROP_ACTUAL_MEL_WORKER_FLAG: &str = "--internal-ort-worker-crop-actual-mel";
#[cfg(target_os = "windows")]
pub const ORT_CROP_PARTIAL_ACTUAL_MEL_WORKER_FLAG: &str =
    "--internal-ort-worker-crop-partial-actual-mel";
#[cfg(target_os = "windows")]
const LOAD_TIMEOUT: Duration = Duration::from_secs(90);
const DECODE_TIMEOUT: Duration = Duration::from_secs(8);
#[cfg(all(target_os = "windows", feature = "whisper-local"))]
const WHISPER_DECODE_TIMEOUT: Duration = Duration::from_secs(45);
fn transport_reason(error: &std::io::Error) -> WorkerReason {
    match error.kind() {
        std::io::ErrorKind::TimedOut if is_worker_deadline(error) => WorkerReason::Deadline,
        std::io::ErrorKind::InvalidData => WorkerReason::InvalidReply,
        _ if is_disconnected(error) => WorkerReason::PipeDisconnected,
        _ => WorkerReason::OtherTransport,
    }
}

#[cfg(target_os = "windows")]
#[derive(Clone, Copy)]
enum OrtMode {
    Standard,
    WithoutIntraOpSpinning,
    CropActualMel,
    CropPartialActualMel,
}

#[cfg(target_os = "windows")]
impl OrtMode {
    fn worker_flag(self) -> &'static str {
        match self {
            Self::Standard => ORT_WORKER_FLAG,
            Self::WithoutIntraOpSpinning => ORT_NO_SPINNING_WORKER_FLAG,
            Self::CropActualMel => ORT_CROP_ACTUAL_MEL_WORKER_FLAG,
            Self::CropPartialActualMel => ORT_CROP_PARTIAL_ACTUAL_MEL_WORKER_FLAG,
        }
    }
}

#[cfg(target_os = "windows")]
enum WorkerBackend {
    Ort(OrtMode),
    #[cfg(feature = "whisper-local")]
    Whisper {
        model_id: String,
        language: Option<&'static str>,
    },
}

#[cfg(target_os = "windows")]
impl WorkerBackend {
    fn spawn(&self, executable: &Path, model_root: &Path) -> io::Result<JobChild> {
        match self {
            Self::Ort(mode) => JobChild::spawn(executable, model_root, mode.worker_flag(), &[]),
            #[cfg(feature = "whisper-local")]
            Self::Whisper { model_id, language } => {
                let mut arguments = vec![model_id.as_str()];
                arguments.extend(*language);
                JobChild::spawn(executable, model_root, WHISPER_WORKER_FLAG, &arguments)
            }
        }
    }

    fn max_samples(&self) -> usize {
        match self {
            Self::Ort(_) => MAX_MODEL_SAMPLES,
            #[cfg(feature = "whisper-local")]
            Self::Whisper { .. } => WHISPER_MAX_MODEL_SAMPLES,
        }
    }

    fn decode_timeout(&self) -> Duration {
        match self {
            Self::Ort(_) => DECODE_TIMEOUT,
            #[cfg(feature = "whisper-local")]
            Self::Whisper { .. } => WHISPER_DECODE_TIMEOUT,
        }
    }
}

#[cfg(target_os = "windows")]
struct WorkerProcess {
    child: JobChild,
    bridge: Option<PipeBridge>,
    next_id: u64,
    decode_timeout: Duration,
}

#[cfg(target_os = "windows")]
impl WorkerProcess {
    fn spawn(executable: &Path, model_root: &Path, backend: &WorkerBackend) -> io::Result<Self> {
        let mut child = backend.spawn(executable, model_root)?;
        let input = child.child.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
        let output = child.child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
        let bridge = PipeBridge::start(output, input)?;
        Ok(Self {
            child,
            bridge: Some(bridge),
            next_id: 1,
            decode_timeout: backend.decode_timeout(),
        })
    }

    fn alive(&mut self) -> bool {
        matches!(self.child.child.try_wait(), Ok(None))
    }

    fn bridge(&self) -> &PipeBridge {
        self.bridge.as_ref().expect("worker has pipes before drop")
    }

    fn wait_until_ready(&self, aborted: impl Fn() -> bool) -> io::Result<()> {
        wait_ready(self.bridge(), LOAD_TIMEOUT, aborted)
    }

    fn decode(
        &mut self,
        samples: &[f32],
        intent: SpeechDecodeIntent,
        cancelled: impl Fn() -> bool,
        stopping: impl Fn() -> bool,
    ) -> io::Result<Result<SpeechHypothesis, SttError>> {
        let id = self.next_id;
        self.next_id = id.checked_add(1).ok_or_else(invalid_protocol)?;
        decode(
            self.bridge(),
            id,
            samples,
            intent,
            self.decode_timeout,
            cancelled,
            stopping,
        )
    }

    fn stop(&mut self) -> bool {
        let Some(mut bridge) = self.bridge.take() else {
            return false;
        };
        bridge.disconnect();
        if !self.child.stop() {
            return false;
        }
        let pipes_joined = bridge.join();
        if !pipes_joined {
            tracing::warn!("speech worker pipes did not close after process termination");
        }
        pipes_joined
    }
}

#[cfg(target_os = "windows")]
impl Drop for WorkerProcess {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(target_os = "windows")]
struct ProcessEngine {
    model_root: PathBuf,
    executable: PathBuf,
    backend: WorkerBackend,
    worker: Mutex<Option<WorkerProcess>>,
    observer: Option<Mutex<IncidentObserver>>,
    decode_timing: Option<Box<Mutex<DecodeTimingObserver>>>,
    pid: AtomicU32,
    unloads: AtomicUsize,
}

#[cfg(target_os = "windows")]
impl ProcessEngine {
    fn new(model_root: &Path, executable: &Path, backend: WorkerBackend) -> Self {
        Self {
            model_root: model_root.to_path_buf(),
            executable: executable.to_path_buf(),
            backend,
            worker: Mutex::new(None),
            observer: None,
            decode_timing: None,
            pid: AtomicU32::new(0),
            unloads: AtomicUsize::new(0),
        }
    }

    fn worker_pid(&self) -> Option<u32> {
        let pid = self.pid.load(Ordering::Acquire);
        (pid != 0).then_some(pid)
    }

    fn unloading(&self) -> bool {
        self.unloads.load(Ordering::Acquire) != 0
    }

    fn remove_worker(&self, worker: &mut Option<WorkerProcess>) -> bool {
        let stopped = worker.take().is_some_and(|mut worker| worker.stop());
        self.pid.store(0, Ordering::Release);
        stopped
    }

    fn record_incident(
        &self,
        worker: &mut WorkerProcess,
        phase: WorkerPhase,
        reason: WorkerReason,
    ) {
        let Some(observer) = &self.observer else {
            return;
        };
        let child = &mut worker.child.child;
        let exit_code = child
            .try_wait()
            .ok()
            .flatten()
            .and_then(|status| status.code());
        observer.lock().record(phase, reason, child.id(), exit_code);
    }

    fn ensure_worker(
        &self,
        worker: &mut Option<WorkerProcess>,
        aborted: impl Fn() -> bool,
    ) -> Result<(), SttError> {
        if aborted() {
            return Err(SttError::Cancelled);
        }
        if let Some(active) = worker.as_mut() {
            if active.alive() {
                return Ok(());
            }
            self.record_incident(active, WorkerPhase::Availability, WorkerReason::Unavailable);
        }
        self.remove_worker(worker);
        let mut active = WorkerProcess::spawn(&self.executable, &self.model_root, &self.backend)
            .map_err(|error| SttError::LoadFailed(error.to_string()))?;
        self.pid.store(active.child.child.id(), Ordering::Release);
        let loaded = active.wait_until_ready(&aborted);
        let error = if aborted() {
            Some(SttError::Cancelled)
        } else {
            loaded.err().map(|error| {
                self.record_incident(&mut active, WorkerPhase::Startup, transport_reason(&error));
                SttError::LoadFailed(error.to_string())
            })
        };
        if let Some(error) = error {
            drop(active);
            self.pid.store(0, Ordering::Release);
            return Err(error);
        }
        *worker = Some(active);
        Ok(())
    }

    fn ensure_loaded(&self) -> Result<(), SttError> {
        self.ensure_worker(&mut self.worker.lock(), || self.unloading())
    }

    fn ensure_loaded_with_cancel(&self, cancel: &AtomicBool) -> Result<(), SttError> {
        self.ensure_worker(&mut self.worker.lock(), || {
            self.unloading() || cancel.load(Ordering::Acquire)
        })
    }

    fn unload(&self) {
        self.unloads.fetch_add(1, Ordering::AcqRel);
        let mut worker = self.worker.lock();
        self.remove_worker(&mut worker);
        self.unloads.fetch_sub(1, Ordering::AcqRel);
    }

    fn is_loaded(&self) -> bool {
        let mut worker = self.worker.lock();
        if worker.as_mut().is_some_and(WorkerProcess::alive) {
            return true;
        }
        self.remove_worker(&mut worker);
        false
    }

    fn transcribe(
        &self,
        samples: &[f32],
        cancel: &AtomicBool,
        intent: SpeechDecodeIntent,
    ) -> Result<SpeechHypothesis, SttError> {
        self.transcribe_inner(samples, cancel, intent, true)
    }

    fn transcribe_inner(
        &self,
        samples: &[f32],
        cancel: &AtomicBool,
        intent: SpeechDecodeIntent,
        allow_worker_start: bool,
    ) -> Result<SpeechHypothesis, SttError> {
        let cancelled = || cancel.load(Ordering::Acquire);
        let stopping = || self.unloading();
        if cancelled() || stopping() {
            return Err(SttError::Cancelled);
        }
        let max_samples = self.backend.max_samples();
        if samples.is_empty() || samples.len() > max_samples {
            return Err(SttError::InvalidWindow(format!(
                "expected 1..={max_samples} samples, got {}",
                samples.len()
            )));
        }
        let mut worker = self.worker.lock();
        if allow_worker_start {
            self.ensure_worker(&mut worker, || cancelled() || stopping())?;
        }
        let active = worker.as_mut().ok_or(SttError::NotLoaded)?;
        let started = self.decode_timing.as_ref().map(|_| Instant::now());
        let decoded = active.decode(samples, intent, cancelled, stopping);
        if let Some((observer, started)) = self.decode_timing.as_ref().zip(started) {
            let elapsed = started.elapsed();
            let native_ms = decoded
                .as_ref()
                .ok()
                .and_then(|response| response.as_ref().ok())
                .map(|hypothesis| hypothesis.processing_ms);
            observer
                .lock()
                .record(intent, samples.len(), elapsed, native_ms);
        }
        match decoded {
            Ok(result) => {
                if matches!(result, Err(SttError::InferenceFailed(_))) {
                    self.record_incident(
                        active,
                        WorkerPhase::Decode,
                        WorkerReason::WorkerReportedFailure,
                    );
                }
                result
            }
            Err(error) => {
                if !cancelled() && !stopping() {
                    self.record_incident(active, WorkerPhase::Decode, transport_reason(&error));
                }
                let stopped = self.remove_worker(&mut worker);
                Err(decode_transport_error(
                    &error,
                    cancelled() || stopping(),
                    stopped,
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests;
