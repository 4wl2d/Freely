use crate::CoreMlTdtEngine;
use freely_stt::tdt::MAX_MODEL_SAMPLES;
#[cfg(feature = "whisper-local")]
use freely_stt::whisper_cpp::{normalize_whisper_language, WhisperCppEngine};
#[cfg(feature = "whisper-local")]
use freely_stt::whisper_models::{whisper_models, WhisperModel};
use freely_stt::{SpeechDecodeIntent, SpeechEngine, SpeechHypothesis, SttError};
use parking_lot::Mutex;
use std::io::{self, Read, Write};
use std::mem::{size_of, size_of_val};
use std::net::Shutdown;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

const WORKER_FLAG: &str = "--coreml-worker";
#[cfg(feature = "whisper-local")]
pub const WHISPER_WORKER_FLAG: &str = "--internal-whisper-worker";
const MAX_RESPONSE_BYTES: usize = 64 * 1024;
const PCM_CHUNK_BYTES: usize = 16 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(4);
const WRITE_TIMEOUT: Duration = Duration::from_millis(250);
// A full PCM request crosses the socket in many chunks. Give it up to
// half the two-second capture queue, charged against the decode deadline.
const PCM_TRANSFER_TIMEOUT: Duration = Duration::from_secs(1);
const CANCEL_GRACE: Duration = Duration::from_millis(32);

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
    max_samples: 30 * freely_stt::tdt::SAMPLE_RATE,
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

const READY: u8 = 1;
const DECODE: u8 = 2;
const CANCEL: u8 = 3;
const TRANSCRIPT: u8 = 4;
const CANCELLED: u8 = 5;
const FAILED: u8 = 6;
const DECODE_PARTIAL: u8 = 7;
const HEADER_LEN: usize = 13;

struct Frame {
    kind: u8,
    id: u64,
    payload: Vec<u8>,
}

struct Header {
    kind: u8,
    id: u64,
    length: usize,
}

fn invalid_protocol() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid local speech worker message",
    )
}

#[derive(Debug, thiserror::Error)]
#[error("local speech worker deadline elapsed")]
struct WorkerDeadlineElapsed;

fn check_deadline(deadline: Instant) -> io::Result<()> {
    if Instant::now() >= deadline {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            WorkerDeadlineElapsed,
        ));
    }
    Ok(())
}

fn interrupted() -> io::Error {
    io::Error::new(
        io::ErrorKind::Interrupted,
        "local speech worker interrupted",
    )
}

fn retryable_io(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::Interrupted | io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

fn read_checked(
    stream: &mut UnixStream,
    mut buffer: &mut [u8],
    check: &mut impl FnMut(&mut UnixStream) -> io::Result<()>,
) -> io::Result<()> {
    while !buffer.is_empty() {
        check(stream)?;
        match stream.read(buffer) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(count) => buffer = &mut buffer[count..],
            Err(error) if retryable_io(&error) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn receive_header(
    stream: &mut UnixStream,
    max_payload: usize,
    check: &mut impl FnMut(&mut UnixStream) -> io::Result<()>,
) -> io::Result<Header> {
    let mut header = [0; HEADER_LEN];
    read_checked(stream, &mut header, check)?;
    let length = u32::from_le_bytes(header[9..].try_into().unwrap()) as usize;
    if length > max_payload {
        return Err(invalid_protocol());
    }
    Ok(Header {
        kind: header[0],
        id: u64::from_le_bytes(header[1..9].try_into().unwrap()),
        length,
    })
}

fn receive_frame(
    stream: &mut UnixStream,
    max_payload: usize,
    mut check: impl FnMut(&mut UnixStream) -> io::Result<()>,
) -> io::Result<Frame> {
    let header = receive_header(stream, max_payload, &mut check)?;
    let mut payload = vec![0; header.length];
    read_checked(stream, &mut payload, &mut check)?;
    Ok(Frame {
        kind: header.kind,
        id: header.id,
        payload,
    })
}

fn make_header(kind: u8, id: u64, length: usize) -> io::Result<[u8; HEADER_LEN]> {
    let length = u32::try_from(length).map_err(|_| invalid_protocol())?;
    let mut header = [0; HEADER_LEN];
    header[0] = kind;
    header[1..9].copy_from_slice(&id.to_le_bytes());
    header[9..].copy_from_slice(&length.to_le_bytes());
    Ok(header)
}

fn write_checked(
    stream: &mut UnixStream,
    mut buffer: &[u8],
    deadline: Instant,
    aborted: &impl Fn() -> bool,
) -> io::Result<()> {
    while !buffer.is_empty() {
        if aborted() {
            return Err(interrupted());
        }
        check_deadline(deadline)?;
        match stream.write(buffer) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(count) => buffer = &buffer[count..],
            Err(error) if retryable_io(&error) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn send_frame(
    stream: &mut UnixStream,
    kind: u8,
    id: u64,
    payload: &[u8],
    deadline: Instant,
    aborted: impl Fn() -> bool,
) -> io::Result<()> {
    let header = make_header(kind, id, payload.len())?;
    write_checked(stream, &header, deadline, &aborted)?;
    write_checked(stream, payload, deadline, &aborted)
}

fn send_pcm(
    stream: &mut UnixStream,
    id: u64,
    samples: &[f32],
    intent: SpeechDecodeIntent,
    deadline: Instant,
    aborted: &impl Fn() -> bool,
) -> io::Result<()> {
    let kind = match intent {
        SpeechDecodeIntent::Partial => DECODE_PARTIAL,
        SpeechDecodeIntent::Final => DECODE,
    };
    let header = make_header(kind, id, size_of_val(samples))?;
    write_checked(stream, &header, deadline, aborted)?;
    let mut bytes = [0; PCM_CHUNK_BYTES];
    for chunk in samples.chunks(PCM_CHUNK_BYTES / size_of::<f32>()) {
        let body = &mut bytes[..size_of_val(chunk)];
        for (encoded, sample) in body.chunks_exact_mut(4).zip(chunk) {
            encoded.copy_from_slice(&sample.to_le_bytes());
        }
        write_checked(stream, body, deadline, aborted)?;
    }
    Ok(())
}

fn receive_pcm(stream: &mut UnixStream, length: usize) -> io::Result<Vec<f32>> {
    let mut bytes = [0; PCM_CHUNK_BYTES];
    let mut samples = Vec::with_capacity(length / size_of::<f32>());
    let mut remaining = length;
    while remaining > 0 {
        let read = remaining.min(bytes.len());
        let body = &mut bytes[..read];
        read_checked(stream, body, &mut |_| Ok(()))?;
        samples.extend(
            body.chunks_exact(4)
                .map(|encoded| f32::from_le_bytes(encoded.try_into().unwrap())),
        );
        remaining -= read;
    }
    Ok(samples)
}

struct WorkerProcess {
    child: Child,
    stream: UnixStream,
    next_id: u64,
    limits: &'static WorkerLimits,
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

    fn is_disconnected(&self) -> bool {
        matches!(
            self.error().kind(),
            io::ErrorKind::UnexpectedEof
                | io::ErrorKind::BrokenPipe
                | io::ErrorKind::ConnectionReset
                | io::ErrorKind::ConnectionAborted
                | io::ErrorKind::NotConnected
        )
    }

    fn into_stt_error(self, worker_reaped: bool) -> SttError {
        if self.is_disconnected() {
            SttError::WorkerDisconnected
        } else if worker_reaped
            && self
                .error()
                .get_ref()
                .is_some_and(|cause| cause.is::<WorkerDeadlineElapsed>())
        {
            SttError::WorkerTimedOut
        } else {
            SttError::InferenceFailed(self.error().to_string())
        }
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

impl WorkerProcess {
    fn spawn(
        executable: &WorkerExecutable,
        model_dir: &Path,
        backend: &WorkerBackend,
    ) -> io::Result<Self> {
        let executable = executable.resolve()?;
        let (parent, child) = UnixStream::pair()?;
        parent.set_read_timeout(Some(POLL_INTERVAL))?;
        parent.set_write_timeout(Some(POLL_INTERVAL))?;
        let mut command = Command::new(executable);
        command.env_clear();
        backend.configure(&mut command, model_dir);
        let child = command
            .stdin(Stdio::from(OwnedFd::from(child)))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Self {
            child,
            stream: parent,
            next_id: 1,
            limits: backend.limits(),
        })
    }

    fn wait_until_ready(&mut self, aborted: impl Fn() -> bool) -> io::Result<()> {
        let deadline = Instant::now() + self.limits.load_timeout;
        let ready = receive_frame(&mut self.stream, 0, |_| {
            if aborted() {
                return Err(interrupted());
            }
            check_deadline(deadline)
        })?;
        if ready.kind == READY && ready.id == 0 {
            return Ok(());
        }
        if ready.kind == FAILED && ready.id == 0 {
            return Err(io::Error::other("local speech worker could not load model"));
        }
        Err(invalid_protocol())
    }

    fn decode(
        &mut self,
        samples: &[f32],
        intent: SpeechDecodeIntent,
        cancelled: impl Fn() -> bool,
    ) -> Result<Result<SpeechHypothesis, SttError>, DecodeIpcError> {
        let id = self.next_id;
        self.next_id = id
            .checked_add(1)
            .ok_or_else(|| DecodeIpcError::WriteRequest(invalid_protocol()))?;
        let started = Instant::now();
        send_pcm(
            &mut self.stream,
            id,
            samples,
            intent,
            started + PCM_TRANSFER_TIMEOUT,
            &cancelled,
        )
        .map_err(DecodeIpcError::WriteRequest)?;

        let decode_deadline = started + self.limits.decode_timeout;
        let mut cancel_deadline = None;
        let reply = receive_frame(&mut self.stream, MAX_RESPONSE_BYTES, |stream| {
            if cancelled() && cancel_deadline.is_none() {
                let deadline = Instant::now() + CANCEL_GRACE;
                send_frame(stream, CANCEL, id, &[], deadline, || false)?;
                cancel_deadline = Some(deadline);
            }
            check_deadline(
                cancel_deadline
                    .unwrap_or(decode_deadline)
                    .min(decode_deadline),
            )
        })
        .map_err(DecodeIpcError::ReadResponse)?;
        if reply.id != id {
            return Err(DecodeIpcError::ReadResponse(invalid_protocol()));
        }
        let result = match reply.kind {
            TRANSCRIPT => serde_json::from_slice(&reply.payload).map_err(|_| invalid_protocol()),
            CANCELLED if reply.payload.is_empty() => return Ok(Err(SttError::Cancelled)),
            FAILED if reply.payload.is_empty() => {
                return Ok(Err(SttError::InferenceFailed(
                    "local speech worker inference failed".into(),
                )))
            }
            _ => Err(invalid_protocol()),
        }
        .map_err(DecodeIpcError::ReadResponse)?;
        Ok(if cancelled() {
            Err(SttError::Cancelled)
        } else {
            Ok(result)
        })
    }

    fn stop(&mut self) -> bool {
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return true;
        }
        let _ = self.stream.shutdown(Shutdown::Both);
        let _ = self.child.kill();
        // A new decoder may only recover from a deadline after the old child is reaped.
        self.child.wait().is_ok()
    }
}

impl Drop for WorkerProcess {
    fn drop(&mut self) {
        self.stop();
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
            _ if failure.is_disconnected() => self.disconnected_ipc += 1,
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

struct Job {
    id: u64,
    samples: Vec<f32>,
    intent: SpeechDecodeIntent,
    cancelled: Arc<AtomicBool>,
}

type ActiveJob = Mutex<Option<(u64, Arc<AtomicBool>)>>;

fn read_requests(
    mut stream: UnixStream,
    requests: mpsc::SyncSender<Job>,
    active: &ActiveJob,
    max_samples: usize,
) -> io::Result<()> {
    let mut last_id = 0;
    loop {
        let header = receive_header(&mut stream, max_samples * size_of::<f32>(), &mut |_| Ok(()))?;
        match header.kind {
            DECODE | DECODE_PARTIAL
                if header.id > last_id && header.length != 0 && header.length % 4 == 0 =>
            {
                if active.lock().is_some() {
                    return Err(invalid_protocol());
                }
                last_id = header.id;
                let samples = receive_pcm(&mut stream, header.length)?;
                let cancelled = Arc::new(AtomicBool::new(false));
                *active.lock() = Some((header.id, cancelled.clone()));
                requests
                    .try_send(Job {
                        id: header.id,
                        samples,
                        intent: if header.kind == DECODE_PARTIAL {
                            SpeechDecodeIntent::Partial
                        } else {
                            SpeechDecodeIntent::Final
                        },
                        cancelled,
                    })
                    .map_err(|_| invalid_protocol())?;
            }
            CANCEL if header.id <= last_id && header.length == 0 => {
                if let Some((id, cancelled)) = active.lock().as_ref() {
                    if *id == header.id {
                        cancelled.store(true, Ordering::Release);
                    }
                }
            }
            _ => return Err(invalid_protocol()),
        }
    }
}

fn serve(
    mut stream: UnixStream,
    engine: &dyn SpeechEngine,
    max_samples: usize,
    on_disconnect: impl FnOnce() + Send + 'static,
) -> Result<(), SttError> {
    stream.set_write_timeout(Some(POLL_INTERVAL))?;
    let reader = stream.try_clone()?;
    let active = Arc::new(ActiveJob::default());
    let stopping = Arc::new(AtomicBool::new(false));
    let (requests, receive) = mpsc::sync_channel(1);
    let read_active = active.clone();
    let read_stopping = stopping.clone();
    let control = thread::Builder::new()
        .name("local-speech-control".into())
        .spawn(move || {
            let result = read_requests(reader, requests, &read_active, max_samples);
            if let Some((_, cancelled)) = read_active.lock().as_ref() {
                cancelled.store(true, Ordering::Release);
            }
            if !read_stopping.load(Ordering::Acquire) {
                on_disconnect();
            }
            result
        })?;
    let result = (|| {
        let loaded = engine.ensure_loaded();
        send_frame(
            &mut stream,
            if loaded.is_ok() { READY } else { FAILED },
            0,
            &[],
            Instant::now() + WRITE_TIMEOUT,
            || false,
        )?;
        loaded?;
        for job in receive {
            let inference = if job.cancelled.load(Ordering::Acquire) {
                Err(SttError::Cancelled)
            } else {
                engine.transcribe_with_intent(&job.samples, &job.cancelled, job.intent)
            };
            let cancelled = job.cancelled.load(Ordering::Acquire);
            *active.lock() = None;
            let (kind, payload) = match inference {
                _ if cancelled => (CANCELLED, Vec::new()),
                Err(SttError::Cancelled) => (CANCELLED, Vec::new()),
                Err(_) => (FAILED, Vec::new()),
                Ok(hypothesis) => match serde_json::to_vec(&hypothesis) {
                    Ok(payload) if payload.len() <= MAX_RESPONSE_BYTES => (TRANSCRIPT, payload),
                    _ => (FAILED, Vec::new()),
                },
            };
            send_frame(
                &mut stream,
                kind,
                job.id,
                &payload,
                Instant::now() + WRITE_TIMEOUT,
                || false,
            )?;
        }
        Ok::<(), SttError>(())
    })();
    stopping.store(true, Ordering::Release);
    let _ = stream.shutdown(Shutdown::Both);
    let read_result = control
        .join()
        .map_err(|_| io::Error::other("local speech control thread failed"))?;
    result?;
    match read_result {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Run the private worker entry point before starting the app or its runtime.
/// The parent connects an anonymous UNIX socket to descriptor zero.
pub fn run_coreml_worker(model_dir: impl AsRef<Path>) -> Result<(), SttError> {
    run_owned_worker(&CoreMlTdtEngine::new(model_dir), &COREML_LIMITS)
}

#[cfg(feature = "whisper-local")]
pub fn run_whisper_worker(
    model_dir: impl AsRef<Path>,
    model_id: &str,
    language: Option<&str>,
) -> Result<(), SttError> {
    let model_dir = model_dir.as_ref();
    validate_whisper_path(model_dir)?;
    let model = whisper_models()
        .map_err(|_| SttError::InvalidManifest("Could not read the Whisper catalog.".into()))?
        .iter()
        .find(|model| model.manifest().id == model_id)
        .ok_or_else(|| SttError::InvalidManifest("Unknown Whisper model ID.".into()))?;
    let engine = WhisperCppEngine::new(model, model_dir, language)?;
    run_owned_worker(&engine, &WHISPER_LIMITS)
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

fn run_owned_worker(engine: &dyn SpeechEngine, limits: &WorkerLimits) -> Result<(), SttError> {
    // Own a distinct descriptor. It cannot be inherited by another process.
    let fd = unsafe { libc::fcntl(libc::STDIN_FILENO, libc::F_DUPFD_CLOEXEC, 3) };
    if fd < 0 {
        return Err(io::Error::last_os_error().into());
    }
    let stream = unsafe { UnixStream::from_raw_fd(fd) };
    if !stream.local_addr()?.is_unnamed() || !stream.peer_addr()?.is_unnamed() {
        return Err(invalid_protocol().into());
    }
    serve(stream, engine, limits.max_samples, || {
        // The owning app has disconnected. Exit even if native model load or
        // prediction is stuck and cannot reach a cooperative cancellation check.
        unsafe { libc::_exit(0) }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsFd;

    const COREML_PCM_BYTES: usize = MAX_MODEL_SAMPLES * size_of::<f32>();

    pub(super) const WORKER_FIXTURE_TEST: &str =
        "coreml_process::tests::worker_exit_during_decode_allows_fresh_audio";
    pub(super) const WORKER_FIXTURE_ENV: &str = "FREELY_TEST_COREML_WORKER_FIXTURE";

    #[test]
    fn observed_worker_status_distinguishes_signal_exit_and_pid_still_running() {
        let mut incidents = CoreMlWorkerIncidents::default();
        incidents.record_worker_status(Ok(None));
        assert_eq!(incidents.unexpected_exit, 0);
        incidents.record_worker_status(Ok(Some(ExitStatus::from_raw(libc::SIGKILL))));
        assert_eq!(incidents.unexpected_exit, 1);
        assert_eq!(incidents.last_unexpected_exit_signal, Some(libc::SIGKILL));
        assert_eq!(incidents.last_unexpected_exit_code, None);
        incidents.record_worker_status(Ok(Some(ExitStatus::from_raw(7 << 8))));
        assert_eq!(incidents.unexpected_exit, 2);
        assert_eq!(incidents.last_unexpected_exit_code, Some(7));
        assert_eq!(incidents.last_unexpected_exit_signal, None);
    }

    #[test]
    fn timed_out_ipc_identifies_the_request_or_response_deadline() {
        let mut incidents = CoreMlWorkerIncidents::default();
        incidents.record_decode_ipc(&DecodeIpcError::WriteRequest(
            io::ErrorKind::TimedOut.into(),
        ));
        incidents.record_decode_ipc(&DecodeIpcError::ReadResponse(
            io::ErrorKind::TimedOut.into(),
        ));
        incidents.record_decode_ipc(&DecodeIpcError::ReadResponse(
            io::ErrorKind::UnexpectedEof.into(),
        ));
        assert_eq!(incidents.timed_out_ipc, 2);
        assert_eq!(incidents.request_write_timeouts, 1);
        assert_eq!(incidents.response_read_timeouts, 1);
        assert_eq!(incidents.disconnected_ipc, 1);
    }

    #[test]
    fn ipc_disconnects_are_typed_separately_from_deadline_and_corrupt_frames() {
        assert!(matches!(
            DecodeIpcError::WriteRequest(io::ErrorKind::BrokenPipe.into()).into_stt_error(false),
            SttError::WorkerDisconnected
        ));
        assert!(matches!(
            DecodeIpcError::ReadResponse(io::ErrorKind::UnexpectedEof.into()).into_stt_error(false),
            SttError::WorkerDisconnected
        ));
        for kind in [io::ErrorKind::TimedOut, io::ErrorKind::InvalidData] {
            assert!(matches!(
                DecodeIpcError::ReadResponse(kind.into()).into_stt_error(true),
                SttError::InferenceFailed(_)
            ));
        }
        let deadline = || check_deadline(Instant::now()).unwrap_err();
        assert!(matches!(
            DecodeIpcError::ReadResponse(deadline()).into_stt_error(false),
            SttError::InferenceFailed(_)
        ));
        assert!(matches!(
            DecodeIpcError::WriteRequest(deadline()).into_stt_error(true),
            SttError::WorkerTimedOut
        ));
        assert!(matches!(
            DecodeIpcError::WriteRequest(deadline()).into_stt_error(false),
            SttError::InferenceFailed(_)
        ));
    }

    enum TestEngine {
        AwaitCancellation(mpsc::Sender<()>),
        ExitOnSentinelAudio,
    }

    impl SpeechEngine for TestEngine {
        fn ensure_loaded(&self) -> Result<(), SttError> {
            Ok(())
        }

        fn unload(&self) {}

        fn is_loaded(&self) -> bool {
            true
        }

        fn backend_name(&self) -> &'static str {
            "test"
        }

        fn transcribe_with_intent(
            &self,
            samples: &[f32],
            cancel: &AtomicBool,
            intent: SpeechDecodeIntent,
        ) -> Result<SpeechHypothesis, SttError> {
            let mut result = self.transcribe(samples, cancel)?;
            if intent == SpeechDecodeIntent::Partial {
                result.text = "draft".into();
            }
            Ok(result)
        }

        fn transcribe(
            &self,
            samples: &[f32],
            cancel: &AtomicBool,
        ) -> Result<SpeechHypothesis, SttError> {
            if samples == [1.0] {
                match self {
                    Self::ExitOnSentinelAudio => std::process::exit(7),
                    Self::AwaitCancellation(entered) => {
                        let _ = entered.send(());
                        let deadline = Instant::now() + Duration::from_secs(2);
                        while !cancel.load(Ordering::Acquire) {
                            check_deadline(deadline)?;
                            thread::park_timeout(Duration::from_millis(1));
                        }
                        return Err(SttError::Cancelled);
                    }
                }
            }
            Ok(SpeechHypothesis {
                text: "ready".into(),
                confidence: None,
                token_count: 1,
                processing_ms: 0.0,
            })
        }
    }

    fn pair() -> (UnixStream, UnixStream) {
        let (parent, child) = UnixStream::pair().unwrap();
        parent.set_read_timeout(Some(POLL_INTERVAL)).unwrap();
        parent.set_write_timeout(Some(POLL_INTERVAL)).unwrap();
        (parent, child)
    }

    fn send(stream: &mut UnixStream, kind: u8, id: u64, payload: &[u8]) {
        send_frame(
            stream,
            kind,
            id,
            payload,
            Instant::now() + Duration::from_secs(2),
            || false,
        )
        .unwrap();
    }

    fn receive(stream: &mut UnixStream) -> Frame {
        let deadline = Instant::now() + Duration::from_secs(2);
        receive_frame(stream, MAX_RESPONSE_BYTES, |_| check_deadline(deadline)).unwrap()
    }

    fn assert_worker_reaped(pid: u32) {
        // The PID is from a child owned by this test. WNOHANG cannot block.
        let result =
            unsafe { libc::waitpid(pid as libc::pid_t, std::ptr::null_mut(), libc::WNOHANG) };
        assert_eq!(result, -1);
        assert_eq!(
            io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD)
        );
    }

    #[cfg(feature = "whisper-local")]
    #[test]
    fn whisper_worker_keeps_the_exact_multilingual_model_and_language() {
        let dir = Path::new("/freely-fixture-model");
        let executable = Path::new("FreelySession");
        let model = whisper_models()
            .unwrap()
            .iter()
            .find(|model| model.is_fast_recommendation())
            .unwrap();
        let engine =
            MacSpeechProcessEngine::new_whisper(model, dir, executable, Some("ru-RU")).unwrap();
        let mut command = Command::new(executable);
        engine.backend.configure(&mut command, dir);
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(
            args,
            [
                std::ffi::OsStr::new(WHISPER_WORKER_FLAG),
                dir.as_os_str(),
                std::ffi::OsStr::new(&model.manifest().id),
                std::ffi::OsStr::new("ru"),
            ]
        );
        assert_eq!(engine.worker_pid(), None);
        assert!(matches!(
            run_whisper_worker(dir, "whisper-base.en", None),
            Err(SttError::InvalidManifest(_))
        ));
    }

    #[cfg(feature = "whisper-local")]
    #[test]
    fn whisper_socket_carries_full_windows_and_rejects_larger_frames() {
        let (mut parent, child) = pair();
        let serving = thread::spawn(move || {
            serve(
                child,
                &TestEngine::ExitOnSentinelAudio,
                WHISPER_LIMITS.max_samples,
                || {},
            )
        });
        assert_eq!(receive(&mut parent).kind, READY);
        send_pcm(
            &mut parent,
            1,
            &vec![0.0; 30 * 16_000],
            SpeechDecodeIntent::Final,
            Instant::now() + Duration::from_secs(2),
            &|| false,
        )
        .unwrap();
        let reply = receive(&mut parent);
        assert_eq!((reply.kind, reply.id), (TRANSCRIPT, 1));

        let oversized_bytes = (30 * 16_000 + 1) * size_of::<f32>();
        parent
            .write_all(&make_header(DECODE, 2, oversized_bytes).unwrap())
            .unwrap();
        assert!(matches!(
            serving.join().unwrap(),
            Err(SttError::Io(error)) if error.kind() == io::ErrorKind::InvalidData
        ));
    }

    #[test]
    fn worker_exit_during_decode_allows_fresh_audio() {
        if std::env::var_os(WORKER_FIXTURE_ENV).is_some() {
            let socket = io::stdin().as_fd().try_clone_to_owned().unwrap();
            serve(
                UnixStream::from(socket),
                &TestEngine::ExitOnSentinelAudio,
                COREML_LIMITS.max_samples,
                || {},
            )
            .unwrap();
            return;
        }

        let engine =
            CoreMlProcessEngine::new(WORKER_FIXTURE_TEST, std::env::current_exe().unwrap());
        engine.ensure_loaded().unwrap();
        let original_pid = engine.worker_pid().unwrap();
        let cancel = AtomicBool::new(false);
        let draft = engine
            .transcribe_with_intent(&[2.0], &cancel, SpeechDecodeIntent::Partial)
            .unwrap();
        assert_eq!(draft.text, "draft");
        assert_eq!(engine.transcribe(&[2.0], &cancel).unwrap().text, "ready");
        assert_eq!(engine.worker_pid(), Some(original_pid));
        assert!(matches!(
            engine.transcribe(&[1.0], &cancel),
            Err(SttError::WorkerDisconnected)
        ));
        assert_eq!(engine.incidents().disconnected_ipc, 1);
        assert_eq!(engine.worker_pid(), None);
        assert_worker_reaped(original_pid);

        assert_eq!(engine.transcribe(&[2.0], &cancel).unwrap().text, "ready");
        let replacement_pid = engine.worker_pid().unwrap();
        assert_ne!(replacement_pid, original_pid);
        assert_eq!(engine.transcribe(&[3.0], &cancel).unwrap().text, "ready");
        assert_eq!(engine.worker_pid(), Some(replacement_pid));
        assert_eq!(engine.incidents().disconnected_ipc, 1);
        engine.unload();
        assert_eq!(engine.worker_pid(), None);
        assert_worker_reaped(replacement_pid);
    }

    #[test]
    fn brief_scheduling_stall_during_a_long_window_preserves_the_worker() {
        let engine =
            CoreMlProcessEngine::new(WORKER_FIXTURE_TEST, std::env::current_exe().unwrap());
        engine.ensure_loaded().unwrap();
        let pid = engine.worker_pid().unwrap();
        let writes = AtomicUsize::new(0);
        let reply = engine.worker.lock().as_mut().unwrap().decode(
            &vec![0.25; MAX_MODEL_SAMPLES],
            SpeechDecodeIntent::Partial,
            || {
                // Simulate descheduling between accepted PCM chunks. The peer
                // is healthy and has already consumed the request header.
                if writes.fetch_add(1, Ordering::Relaxed) == 2 {
                    thread::sleep(Duration::from_millis(320));
                }
                false
            },
        );
        assert_eq!(reply.unwrap().unwrap().text, "draft");
        assert_eq!(engine.worker_pid(), Some(pid));
        assert_eq!(
            engine
                .transcribe(&[2.0], &AtomicBool::new(false))
                .unwrap()
                .text,
            "ready"
        );
        engine.unload();
        assert_worker_reaped(pid);
    }

    #[test]
    fn blocked_pcm_transfer_reaps_the_worker_and_allows_only_fresh_audio() {
        let engine =
            CoreMlProcessEngine::new(WORKER_FIXTURE_TEST, std::env::current_exe().unwrap());
        engine.ensure_loaded().unwrap();
        let original = engine.worker_pid().unwrap();
        // Keep an unread socket open. The owned worker must still be retired
        // before the pipeline can request a new one for the next window.
        let (writer, _blocked_reader) = pair();
        let _original_stream =
            std::mem::replace(&mut engine.worker.lock().as_mut().unwrap().stream, writer);
        let cancel = AtomicBool::new(false);
        let result = engine.transcribe(&vec![0.5; MAX_MODEL_SAMPLES], &cancel);
        assert!(
            matches!(result, Err(SttError::WorkerTimedOut)),
            "{result:?}"
        );
        assert_eq!(engine.incidents().request_write_timeouts, 1);
        assert_worker_reaped(original);
        assert_eq!(engine.worker_pid(), None);
        assert_eq!(engine.transcribe(&[3.0], &cancel).unwrap().text, "ready");
        let replacement = engine.worker_pid().unwrap();
        assert_ne!(replacement, original);
        engine.unload();
        assert_worker_reaped(replacement);
    }

    #[test]
    fn decode_deadline_reaps_the_child_before_recovering_on_fresh_audio() {
        const EXPIRED: WorkerLimits = WorkerLimits {
            decode_timeout: Duration::ZERO,
            ..COREML_LIMITS
        };
        let engine =
            CoreMlProcessEngine::new(WORKER_FIXTURE_TEST, std::env::current_exe().unwrap());
        engine.ensure_loaded().unwrap();
        let original = engine.worker_pid().unwrap();
        engine.worker.lock().as_mut().unwrap().limits = &EXPIRED;
        let cancel = AtomicBool::new(false);
        let result = engine.transcribe(&[2.0], &cancel);
        assert!(
            matches!(result, Err(SttError::WorkerTimedOut)),
            "{result:?}"
        );
        assert_eq!(engine.incidents().response_read_timeouts, 1);
        assert_eq!(engine.worker_pid(), None);
        assert_worker_reaped(original);
        assert_eq!(engine.transcribe(&[3.0], &cancel).unwrap().text, "ready");
        let replacement = engine.worker_pid().unwrap();
        assert_ne!(replacement, original);
        engine.unload();
        assert_worker_reaped(replacement);
    }

    #[test]
    fn active_cancellation_preserves_worker_for_next_request() {
        let (mut parent, child) = pair();
        let (entered, started) = mpsc::channel();
        let serving = thread::spawn(move || {
            serve(
                child,
                &TestEngine::AwaitCancellation(entered),
                COREML_LIMITS.max_samples,
                || {},
            )
        });
        let ready = receive(&mut parent);
        assert_eq!((ready.kind, ready.id), (READY, 0));

        send(&mut parent, DECODE, 1, &1.0f32.to_le_bytes());
        started.recv_timeout(Duration::from_secs(2)).unwrap();
        send(&mut parent, CANCEL, 1, &[]);
        let cancelled = receive(&mut parent);
        assert_eq!((cancelled.kind, cancelled.id), (CANCELLED, 1));

        send(&mut parent, CANCEL, 1, &[]);
        send(&mut parent, DECODE, 2, &2.0f32.to_le_bytes());
        let next = receive(&mut parent);
        assert_eq!((next.kind, next.id), (TRANSCRIPT, 2));
        let response: SpeechHypothesis = serde_json::from_slice(&next.payload).unwrap();
        assert_eq!(response.text, "ready");
        drop(parent);
        serving.join().unwrap().unwrap();
    }

    #[test]
    fn rejects_oversized_payload_from_header_alone() {
        let (mut parent, mut child) = pair();
        let mut header = [0; HEADER_LEN];
        header[0] = DECODE;
        header[9..].copy_from_slice(&((COREML_PCM_BYTES as u32) + 1).to_le_bytes());
        parent.write_all(&header).unwrap();
        let result = receive_frame(&mut child, COREML_PCM_BYTES, |_| Ok(()));
        assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::InvalidData));
    }

    #[test]
    fn pcm_preserves_samples_across_chunks_and_short_tail() {
        let (mut parent, mut child) = pair();
        let expected: Vec<_> = (0..PCM_CHUNK_BYTES / size_of::<f32>() + 13)
            .map(|index| (index as f32) / -10_000.0)
            .collect();
        let sending = expected.clone();
        let send = thread::spawn(move || {
            send_pcm(
                &mut parent,
                7,
                &sending,
                SpeechDecodeIntent::Final,
                Instant::now() + Duration::from_secs(2),
                &|| false,
            )
            .unwrap();
        });
        let header = receive_header(&mut child, COREML_PCM_BYTES, &mut |_| Ok(())).unwrap();
        assert_eq!((header.kind, header.id), (DECODE, 7));
        assert_eq!(header.length, size_of_val(expected.as_slice()));
        assert_eq!(receive_pcm(&mut child, header.length).unwrap(), expected);
        send.join().unwrap();
    }

    #[test]
    fn parent_eof_signals_cancellation_of_active_work() {
        let (mut parent, child) = pair();
        let (entered, started) = mpsc::channel();
        let (disconnect, disconnected) = mpsc::channel();
        let serving = thread::spawn(move || {
            serve(
                child,
                &TestEngine::AwaitCancellation(entered),
                COREML_LIMITS.max_samples,
                move || {
                    let _ = disconnect.send(());
                },
            )
        });
        assert_eq!(receive(&mut parent).kind, READY);
        send(&mut parent, DECODE, 1, &1.0f32.to_le_bytes());
        started.recv_timeout(Duration::from_secs(2)).unwrap();
        drop(parent);
        disconnected.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(
            serving.join().unwrap(),
            Err(SttError::Io(error)) if
                matches!(error.kind(), io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset)
        ));
    }
}
