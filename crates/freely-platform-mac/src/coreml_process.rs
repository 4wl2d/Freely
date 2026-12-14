//! Supervise one local model process shared by all active audio sources.
//! The parent serializes inference and reaps failed children. The socket module
//! handles deadlines and the worker module runs the child's control loop.

mod socket;
#[cfg(test)]
mod tests;
mod worker;

use socket::WorkerProcess;
pub use worker::run_coreml_worker;
#[cfg(feature = "whisper-local")]
pub use worker::run_whisper_worker;

use freely_stt::tdt::MAX_MODEL_SAMPLES;
use freely_stt::worker_protocol::{decode_transport_error, is_disconnected};
#[cfg(feature = "whisper-local")]
use freely_stt::{
    whisper_cpp::normalize_whisper_language,
    whisper_models::{WhisperModel, WHISPER_MAX_MODEL_SAMPLES},
};
use freely_stt::{SpeechDecodeIntent, SpeechEngine, SpeechHypothesis, SttError};
use parking_lot::Mutex;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::time::Duration;

const WORKER_FLAG: &str = "--coreml-worker";
#[cfg(feature = "whisper-local")]
pub const WHISPER_WORKER_FLAG: &str = "--internal-whisper-worker";
struct WorkerLimits {
    max_samples: usize,
    load_timeout: Duration,
    decode_timeout: Duration,
}

const COREML_LIMITS: WorkerLimits = WorkerLimits {
    max_samples: MAX_MODEL_SAMPLES,
    // Cold Neural Engine compilation can take more than nine seconds for the encoder alone.
    load_timeout: Duration::from_secs(45),
    decode_timeout: Duration::from_secs(5),
};

#[cfg(feature = "whisper-local")]
const WHISPER_LIMITS: WorkerLimits = WorkerLimits {
    max_samples: WHISPER_MAX_MODEL_SAMPLES,
    load_timeout: Duration::from_secs(90),
    decode_timeout: Duration::from_secs(45),
};

enum WorkerBackend {
    CoreMl,
    #[cfg(feature = "whisper-local")]
    Whisper {
        model_id: String,
        language: Option<&'static str>,
    },
}

impl WorkerBackend {
    fn configure(&self, command: &mut Command, model_dir: &Path) {
        match self {
            Self::CoreMl => {
                // Re-enter the fixture through libtest on the same worker socket.
                #[cfg(test)]
                if model_dir == Path::new(tests::WORKER_FIXTURE_TEST) {
                    command
                        .env(tests::WORKER_FIXTURE_ENV, "1")
                        .arg("--exact")
                        .arg(model_dir);
                    return;
                }
                command.arg(WORKER_FLAG).arg(model_dir);
            }
            #[cfg(feature = "whisper-local")]
            Self::Whisper { model_id, language } => {
                command
                    .arg(WHISPER_WORKER_FLAG)
                    .arg(model_dir)
                    .arg(model_id)
                    .args(*language);
            }
        }
    }

    fn limits(&self) -> &'static WorkerLimits {
        match self {
            Self::CoreMl => &COREML_LIMITS,
            #[cfg(feature = "whisper-local")]
            Self::Whisper { .. } => &WHISPER_LIMITS,
        }
    }
}

#[derive(Debug)]
enum DecodeIpcError {
    WriteRequest(io::Error),
    ReadResponse(io::Error),
}

impl DecodeIpcError {
    fn error(&self) -> &io::Error {
        match self {
            Self::WriteRequest(error) | Self::ReadResponse(error) => error,
        }
    }

    fn into_stt_error(self, worker_reaped: bool) -> SttError {
        decode_transport_error(self.error(), false, worker_reaped)
    }
}

enum WorkerExecutable {
    Current(PathBuf),
    #[cfg(feature = "speech-benchmark")]
    PackagedBenchmark(PathBuf),
}

impl WorkerExecutable {
    fn resolve(&self) -> io::Result<PathBuf> {
        match self {
            Self::Current(path) => {
                let executable = path.canonicalize()?;
                if executable != std::env::current_exe()?.canonicalize()? {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "local speech worker must be the current executable",
                    ));
                }
                Ok(executable)
            }
            #[cfg(feature = "speech-benchmark")]
            Self::PackagedBenchmark(path) => path.canonicalize(),
        }
    }
}

/// Native inference in one supervised child shared by both sources.
///
/// Ending the worker releases the model and its native allocations on session stop.
pub struct MacSpeechProcessEngine {
    model_dir: PathBuf,
    executable: WorkerExecutable,
    backend: WorkerBackend,
    worker: Mutex<Option<WorkerProcess>>,
    pid: AtomicU32,
    unloads: AtomicUsize,
    incidents: Mutex<CoreMlWorkerIncidents>,
}

pub type CoreMlProcessEngine = MacSpeechProcessEngine;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct CoreMlWorkerIncidents {
    pub unexpected_exit: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_unexpected_exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_unexpected_exit_signal: Option<i32>,
    pub wait_status_failed: u64,
    pub spawn_failed: u64,
    pub readiness_failed: u64,
    pub cancelled_ipc: u64,
    pub timed_out_ipc: u64,
    pub request_write_timeouts: u64,
    pub response_read_timeouts: u64,
    pub readiness_timeouts: u64,
    pub disconnected_ipc: u64,
    pub invalid_ipc: u64,
    pub other_ipc: u64,
}

impl CoreMlWorkerIncidents {
    fn record_worker_status(&mut self, status: io::Result<Option<ExitStatus>>) {
        match status {
            Ok(Some(status)) => {
                self.unexpected_exit += 1;
                self.last_unexpected_exit_code = status.code();
                self.last_unexpected_exit_signal = status.signal();
            }
            Ok(None) => {}
            Err(_) => self.wait_status_failed += 1,
        }
    }

    fn record_decode_ipc(&mut self, failure: &DecodeIpcError) {
        match failure.error().kind() {
            io::ErrorKind::TimedOut => {
                self.timed_out_ipc += 1;
                match failure {
                    DecodeIpcError::WriteRequest(_) => self.request_write_timeouts += 1,
                    DecodeIpcError::ReadResponse(_) => self.response_read_timeouts += 1,
                }
            }
            _ if is_disconnected(failure.error()) => self.disconnected_ipc += 1,
            io::ErrorKind::InvalidData => self.invalid_ipc += 1,
            _ => self.other_ipc += 1,
        }
    }
}

impl MacSpeechProcessEngine {
    pub fn new(model_dir: impl AsRef<Path>, executable: impl AsRef<Path>) -> Self {
        Self::with_backend(
            model_dir.as_ref(),
            WorkerExecutable::Current(executable.as_ref().to_owned()),
            WorkerBackend::CoreMl,
        )
    }

    /// Use a separately verified package's headless worker in an offline benchmark.
    #[cfg(feature = "speech-benchmark")]
    pub fn new_packaged_benchmark(model_dir: &Path, executable: PathBuf) -> Self {
        Self::with_backend(
            model_dir,
            WorkerExecutable::PackagedBenchmark(executable),
            WorkerBackend::CoreMl,
        )
    }

    #[cfg(feature = "whisper-local")]
    pub fn new_whisper(
        model: &WhisperModel,
        model_dir: &Path,
        executable: &Path,
        language: Option<&str>,
    ) -> Result<Self, SttError> {
        validate_whisper_path(model_dir)?;
        Ok(Self::with_backend(
            model_dir,
            WorkerExecutable::Current(executable.to_owned()),
            WorkerBackend::Whisper {
                model_id: model.manifest().id.clone(),
                language: normalize_whisper_language(language)?,
            },
        ))
    }

    fn with_backend(
        model_dir: &Path,
        executable: WorkerExecutable,
        backend: WorkerBackend,
    ) -> Self {
        Self {
            model_dir: model_dir.to_owned(),
            executable,
            backend,
            worker: Mutex::new(None),
            pid: AtomicU32::new(0),
            unloads: AtomicUsize::new(0),
            incidents: Mutex::default(),
        }
    }

    /// The PID being loaded or serving inference, without taking the worker lock.
    pub fn worker_pid(&self) -> Option<u32> {
        let pid = self.pid.load(Ordering::Acquire);
        (pid != 0).then_some(pid)
    }

    /// Typed worker failures only, with no PCM, transcript or path data.
    pub fn incidents(&self) -> CoreMlWorkerIncidents {
        *self.incidents.lock()
    }

    fn unloading(&self) -> bool {
        self.unloads.load(Ordering::Acquire) != 0
    }

    fn remove_worker(&self, worker: &mut Option<WorkerProcess>) -> bool {
        let reaped = worker.take().is_some_and(|mut worker| worker.stop());
        self.pid.store(0, Ordering::Release);
        reaped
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
            match active.child.try_wait() {
                Ok(None) => return Ok(()),
                status => self.incidents.lock().record_worker_status(status),
            }
            self.remove_worker(worker);
        }
        let mut active = WorkerProcess::spawn(&self.executable, &self.model_dir, &self.backend)
            .map_err(|error| {
                self.incidents.lock().spawn_failed += 1;
                SttError::LoadFailed(error.to_string())
            })?;
        self.pid.store(active.child.id(), Ordering::Release);
        if let Err(error) = active.wait_until_ready(&aborted) {
            if !aborted() {
                let mut incidents = self.incidents.lock();
                incidents.readiness_failed += 1;
                if error.kind() == io::ErrorKind::TimedOut {
                    incidents.readiness_timeouts += 1;
                }
            }
            drop(active);
            self.pid.store(0, Ordering::Release);
            return if aborted() {
                Err(SttError::Cancelled)
            } else {
                Err(SttError::LoadFailed(error.to_string()))
            };
        }
        *worker = Some(active);
        Ok(())
    }
}

impl SpeechEngine for MacSpeechProcessEngine {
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
        if let Some(active) = worker.as_mut() {
            match active.child.try_wait() {
                Ok(None) => return true,
                status => self.incidents.lock().record_worker_status(status),
            }
        }
        self.remove_worker(&mut worker);
        false
    }

    fn backend_name(&self) -> &'static str {
        match self.backend {
            WorkerBackend::CoreMl => "coreml-process-tdt-v3",
            #[cfg(feature = "whisper-local")]
            WorkerBackend::Whisper { .. } => "whisper-process-cpu",
        }
    }

    fn transcribe(
        &self,
        samples: &[f32],
        cancel: &AtomicBool,
    ) -> Result<SpeechHypothesis, SttError> {
        self.transcribe_with_intent(samples, cancel, SpeechDecodeIntent::Final)
    }

    fn transcribe_with_intent(
        &self,
        samples: &[f32],
        cancel: &AtomicBool,
        intent: SpeechDecodeIntent,
    ) -> Result<SpeechHypothesis, SttError> {
        let cancelled = || cancel.load(Ordering::Acquire) || self.unloading();
        if cancelled() {
            return Err(SttError::Cancelled);
        }
        let max_samples = self.backend.limits().max_samples;
        if samples.is_empty() || samples.len() > max_samples {
            return Err(SttError::InvalidWindow(format!(
                "expected 1..={max_samples} samples, got {}",
                samples.len()
            )));
        }
        #[cfg(feature = "whisper-local")]
        if matches!(self.backend, WorkerBackend::Whisper { .. })
            && samples.iter().any(|sample| !sample.is_finite())
        {
            return Err(SttError::InvalidWindow(
                "Expected finite 16 kHz audio.".into(),
            ));
        }
        let mut worker = self.worker.lock();
        self.ensure_worker(&mut worker, cancelled)?;
        if cancelled() {
            return Err(SttError::Cancelled);
        }
        let active = worker.as_mut().ok_or(SttError::NotLoaded)?;
        match active.decode(samples, intent, cancelled) {
            Ok(_) if cancelled() => Err(SttError::Cancelled),
            Ok(result) => result,
            Err(error) => {
                // Sample the child before cleanup can send its own termination signal.
                let observed_status = active.child.try_wait();
                let reaped = self.remove_worker(&mut worker);
                if cancelled() {
                    self.incidents.lock().cancelled_ipc += 1;
                    Err(SttError::Cancelled)
                } else {
                    let mut incidents = self.incidents.lock();
                    incidents.record_decode_ipc(&error);
                    incidents.record_worker_status(observed_status);
                    Err(error.into_stt_error(reaped))
                }
            }
        }
    }
}

#[cfg(feature = "whisper-local")]
fn validate_whisper_path(model_dir: &Path) -> Result<(), SttError> {
    if !model_dir.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Whisper worker model path must be absolute",
        )
        .into());
    }
    Ok(())
}
