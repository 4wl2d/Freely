#[cfg(any(target_os = "windows", test))]
mod incidents;
#[cfg(target_os = "windows")]
mod job;
mod protocol;
#[cfg(any(target_os = "windows", test))]
mod timing;
#[cfg(all(target_os = "windows", feature = "whisper-local"))]
mod whisper;

#[cfg(target_os = "windows")]
pub use incidents::OrtWorkerIncidents;
#[cfg(target_os = "windows")]
pub use timing::OrtDecodeTiming;
#[cfg(all(target_os = "windows", feature = "whisper-local"))]
pub use whisper::{run_whisper_worker, WhisperProcessEngine, WHISPER_WORKER_FLAG};

#[cfg(target_os = "windows")]
use crate::OrtInt8TdtEngine;
use freely_stt::tdt::MAX_MODEL_SAMPLES;
use freely_stt::{SpeechDecodeIntent, SpeechEngine, SpeechHypothesis, SttError};
#[cfg(any(target_os = "windows", test))]
use incidents::WorkerReason;
#[cfg(target_os = "windows")]
use incidents::{IncidentObserver, WorkerPhase};
#[cfg(target_os = "windows")]
use job::JobChild;
#[cfg(target_os = "windows")]
use parking_lot::Mutex;
use protocol::{
    invalid_protocol, read_reply, serve, write_request, Reply, Request, CANCELLED, FAILED, READY,
    TRANSCRIPT,
};
use std::io::{self, Read, Write};
#[cfg(target_os = "windows")]
use std::os::windows::io::{AsHandle, OwnedHandle};
#[cfg(target_os = "windows")]
use std::path::{Path, PathBuf};
#[cfg(target_os = "windows")]
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
#[cfg(target_os = "windows")]
use timing::DecodeTimingObserver;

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
#[cfg(any(all(target_os = "windows", feature = "whisper-local"), test))]
const WHISPER_MAX_MODEL_SAMPLES: usize = 30 * freely_stt::tdt::SAMPLE_RATE;
#[cfg(all(target_os = "windows", feature = "whisper-local"))]
const WHISPER_DECODE_TIMEOUT: Duration = Duration::from_secs(45);
const CANCEL_GRACE: Duration = Duration::from_millis(200);
const POLL_INTERVAL: Duration = Duration::from_millis(8);
const PIPE_JOIN_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Debug, thiserror::Error)]
#[error("speech worker deadline elapsed")]
struct WorkerDeadlineElapsed;

struct PipeBridge {
    requests: Option<SyncSender<Request>>,
    replies: Receiver<io::Result<Reply>>,
    threads: [JoinHandle<()>; 2],
}

impl PipeBridge {
    fn start(
        mut output: impl Read + Send + 'static,
        mut input: impl Write + Send + 'static,
    ) -> io::Result<Self> {
        // One decode can be queued with its cancellation before the writer wakes.
        let (request, writer) = mpsc::sync_channel(2);
        let (reader, replies) = mpsc::sync_channel(1);
        let failures = reader.clone();
        let write = thread::Builder::new()
            .name("freely-speech-pipe-out".into())
            .spawn(move || {
                for message in writer {
                    if let Err(error) = write_request(&mut input, message) {
                        let _ = failures.try_send(Err(error));
                        break;
                    }
                }
            })?;
        let read = thread::Builder::new()
            .name("freely-speech-pipe-in".into())
            .spawn(move || loop {
                let reply = read_reply(&mut output);
                let failed = reply.is_err();
                if reader.try_send(reply).is_err() || failed {
                    break;
                }
            })?;
        Ok(Self {
            requests: Some(request),
            replies,
            threads: [write, read],
        })
    }

    fn send(&self, message: Request) -> io::Result<()> {
        self.requests
            .as_ref()
            .ok_or(io::ErrorKind::BrokenPipe)?
            .try_send(message)
            .map_err(|_| io::ErrorKind::BrokenPipe.into())
    }

    fn receive(&self, mut deadline: impl FnMut() -> io::Result<Instant>) -> io::Result<Reply> {
        loop {
            let remaining = deadline()?.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    WorkerDeadlineElapsed,
                ));
            }
            match self.replies.recv_timeout(remaining.min(POLL_INTERVAL)) {
                Ok(reply) => return reply,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(io::ErrorKind::BrokenPipe.into()),
            }
        }
    }

    fn disconnect(&mut self) {
        self.requests.take();
    }

    fn join(self) -> bool {
        drop(self.requests);
        let deadline = Instant::now() + PIPE_JOIN_TIMEOUT;
        let mut joined = true;
        for thread in self.threads {
            while !thread.is_finished() {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                std::thread::park_timeout(remaining.min(POLL_INTERVAL));
            }
            joined &= thread.is_finished() && thread.join().is_ok();
        }
        joined
    }
}

fn wait_ready(
    bridge: &PipeBridge,
    timeout: Duration,
    aborted: impl Fn() -> bool,
) -> io::Result<()> {
    if aborted() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    bridge.send(Request::Start)?;
    let deadline = Instant::now() + timeout;
    let response = bridge.receive(|| {
        if aborted() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(deadline)
    })?;
    if response.id != 0 || !response.payload.is_empty() {
        return Err(invalid_protocol());
    }
    match response.kind {
        READY => Ok(()),
        FAILED => Err(io::Error::other(
            "speech worker could not load the verified local model",
        )),
        _ => Err(invalid_protocol()),
    }
}

fn decode(
    bridge: &PipeBridge,
    id: u64,
    samples: &[f32],
    intent: SpeechDecodeIntent,
    timeout: Duration,
    cancelled: impl Fn() -> bool,
    stopping: impl Fn() -> bool,
) -> io::Result<Result<SpeechHypothesis, SttError>> {
    if cancelled() || stopping() {
        return Ok(Err(SttError::Cancelled));
    }
    bridge.send(Request::Decode {
        id,
        samples: samples.to_vec(),
        intent,
    })?;
    let decode_deadline = Instant::now() + timeout;
    let mut cancel_deadline = None;
    let response = bridge.receive(|| {
        if stopping() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if cancelled() && cancel_deadline.is_none() {
            bridge.send(Request::Cancel { id })?;
            cancel_deadline = Some(Instant::now() + CANCEL_GRACE);
        }
        Ok(cancel_deadline
            .unwrap_or(decode_deadline)
            .min(decode_deadline))
    })?;
    if response.id != id {
        return Err(invalid_protocol());
    }
    let result = match response.kind {
        TRANSCRIPT => {
            Ok(serde_json::from_slice(&response.payload).map_err(|_| invalid_protocol())?)
        }
        CANCELLED if response.payload.is_empty() => Err(SttError::Cancelled),
        FAILED if response.payload.is_empty() => Err(SttError::InferenceFailed(
            "speech worker inference failed".into(),
        )),
        _ => return Err(invalid_protocol()),
    };
    Ok(if cancelled() || stopping() {
        Err(SttError::Cancelled)
    } else {
        result
    })
}

#[cfg(any(target_os = "windows", test))]
fn is_pipe_disconnect(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::UnexpectedEof
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::NotConnected
    )
}

#[cfg(any(target_os = "windows", test))]
fn is_worker_deadline(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|cause| cause.is::<WorkerDeadlineElapsed>())
}

#[cfg(any(target_os = "windows", test))]
fn decode_transport_error(
    error: io::Error,
    cancelled_or_stopping: bool,
    recover_onnx_deadline: bool,
) -> SttError {
    if cancelled_or_stopping {
        SttError::Cancelled
    } else if is_pipe_disconnect(&error) {
        SttError::WorkerDisconnected
    } else if recover_onnx_deadline && is_worker_deadline(&error) {
        SttError::WorkerTimedOut
    } else {
        SttError::InferenceFailed(error.to_string())
    }
}

#[cfg(any(target_os = "windows", test))]
fn transport_reason(error: &io::Error) -> WorkerReason {
    match error.kind() {
        io::ErrorKind::TimedOut if is_worker_deadline(error) => WorkerReason::Deadline,
        io::ErrorKind::InvalidData => WorkerReason::InvalidReply,
        _ if is_pipe_disconnect(error) => WorkerReason::PipeDisconnected,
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
}

#[cfg(target_os = "windows")]
impl ProcessEngine {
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
        let worker_intent = if matches!(
            &self.backend,
            WorkerBackend::Ort(OrtMode::CropPartialActualMel)
        ) {
            intent
        } else {
            SpeechDecodeIntent::Final
        };
        let started = self.decode_timing.as_ref().map(|_| Instant::now());
        let decoded = active.decode(samples, worker_intent, cancelled, stopping);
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
                let recover_onnx_deadline =
                    stopped && matches!(&self.backend, WorkerBackend::Ort(_));
                Err(decode_transport_error(
                    error,
                    cancelled() || stopping(),
                    recover_onnx_deadline,
                ))
            }
        }
    }
}

/// One supervised ONNX Runtime process per speech engine, shared across audio sources.
#[cfg(target_os = "windows")]
pub struct OrtProcessEngine(ProcessEngine);

#[cfg(target_os = "windows")]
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

#[cfg(target_os = "windows")]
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

#[cfg(target_os = "windows")]
pub fn run_ort_worker(model_root: impl AsRef<Path>) -> Result<(), SttError> {
    run_configured_ort_worker(model_root.as_ref(), OrtMode::Standard)
}

#[cfg(target_os = "windows")]
pub fn run_ort_worker_without_intra_op_spinning(
    model_root: impl AsRef<Path>,
) -> Result<(), SttError> {
    run_configured_ort_worker(model_root.as_ref(), OrtMode::WithoutIntraOpSpinning)
}

#[cfg(target_os = "windows")]
pub fn run_ort_worker_with_cropped_actual_mel(
    model_root: impl AsRef<Path>,
) -> Result<(), SttError> {
    run_configured_ort_worker(model_root.as_ref(), OrtMode::CropActualMel)
}

#[cfg(target_os = "windows")]
pub fn run_ort_worker_with_cropped_partial_actual_mel(
    model_root: impl AsRef<Path>,
) -> Result<(), SttError> {
    run_configured_ort_worker(model_root.as_ref(), OrtMode::CropPartialActualMel)
}

#[cfg(target_os = "windows")]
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
    serve(
        io::stdin(),
        io::stdout().lock(),
        &engine,
        MAX_MODEL_SAMPLES,
        matches!(mode, OrtMode::CropPartialActualMel),
    )
}

#[cfg(test)]
mod tests;
