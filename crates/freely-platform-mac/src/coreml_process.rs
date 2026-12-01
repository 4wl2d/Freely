use crate::CoreMlTdtEngine;
use freely_stt::tdt::MAX_MODEL_SAMPLES;
use freely_stt::{SpeechEngine, SpeechHypothesis, SttError};
use parking_lot::Mutex;
use std::ffi::OsStr;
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
const MAX_PCM_BYTES: usize = MAX_MODEL_SAMPLES * size_of::<f32>();
const MAX_RESPONSE_BYTES: usize = 64 * 1024;
const PCM_CHUNK_BYTES: usize = 16 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(4);
// Cold Neural Engine compilation can take more than nine seconds for the encoder alone.
const LOAD_TIMEOUT: Duration = Duration::from_secs(45);
const WRITE_TIMEOUT: Duration = Duration::from_millis(250);
const DECODE_TIMEOUT: Duration = Duration::from_secs(5);
const CANCEL_GRACE: Duration = Duration::from_millis(32);

const READY: u8 = 1;
const DECODE: u8 = 2;
const CANCEL: u8 = 3;
const TRANSCRIPT: u8 = 4;
const CANCELLED: u8 = 5;
const FAILED: u8 = 6;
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
    io::Error::new(io::ErrorKind::InvalidData, "invalid Core ML worker message")
}

fn check_deadline(deadline: Instant) -> io::Result<()> {
    if Instant::now() >= deadline {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Core ML worker deadline elapsed",
        ));
    }
    Ok(())
}

fn interrupted() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "Core ML worker interrupted")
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
    deadline: Instant,
    aborted: &impl Fn() -> bool,
) -> io::Result<()> {
    let header = make_header(DECODE, id, size_of_val(samples))?;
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
}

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

    fn into_stt_error(self) -> SttError {
        if self.is_disconnected() {
            SttError::WorkerDisconnected
        } else {
            SttError::InferenceFailed(self.error().to_string())
        }
    }
}

impl WorkerProcess {
    fn spawn(executable: &Path, model_dir: &Path) -> io::Result<Self> {
        let executable = executable.canonicalize()?;
        if executable != std::env::current_exe()?.canonicalize()? {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Core ML worker must be the current executable",
            ));
        }
        let (parent, child) = UnixStream::pair()?;
        parent.set_read_timeout(Some(POLL_INTERVAL))?;
        parent.set_write_timeout(Some(POLL_INTERVAL))?;
        let mut command = Command::new(executable);
        command.env_clear();
        let args = [OsStr::new(WORKER_FLAG), model_dir.as_os_str()];
        // Re-enter the fixture through libtest on the same worker socket.
        #[cfg(test)]
        let args = if model_dir == Path::new(tests::WORKER_FIXTURE_TEST) {
            command.env(tests::WORKER_FIXTURE_ENV, "1");
            [OsStr::new("--exact"), model_dir.as_os_str()]
        } else {
            args
        };
        let child = command
            .args(args)
            .stdin(Stdio::from(OwnedFd::from(child)))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Self {
            child,
            stream: parent,
            next_id: 1,
        })
    }

    fn wait_until_ready(&mut self, aborted: impl Fn() -> bool) -> io::Result<()> {
        let deadline = Instant::now() + LOAD_TIMEOUT;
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
            return Err(io::Error::other("Core ML worker could not load model"));
        }
        Err(invalid_protocol())
    }

    fn decode(
        &mut self,
        samples: &[f32],
        cancelled: impl Fn() -> bool,
    ) -> Result<Result<SpeechHypothesis, SttError>, DecodeIpcError> {
        let id = self.next_id;
        self.next_id = id
            .checked_add(1)
            .ok_or_else(|| DecodeIpcError::WriteRequest(invalid_protocol()))?;
        send_pcm(
            &mut self.stream,
            id,
            samples,
            Instant::now() + WRITE_TIMEOUT,
            &cancelled,
        )
        .map_err(DecodeIpcError::WriteRequest)?;

        let decode_deadline = Instant::now() + DECODE_TIMEOUT;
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
                    "Core ML worker inference failed".into(),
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
}

impl Drop for WorkerProcess {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(Shutdown::Both);
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            // Reap our own child after SIGKILL before acknowledging unload.
            let _ = self.child.wait();
        }
    }
}

/// Native inference in one supervised child shared by both sources.
///
/// Core ML can retain process memory after every model is released. Ending
/// this worker process on session stop releases its address space.
pub struct CoreMlProcessEngine {
    model_dir: PathBuf,
    executable: PathBuf,
    worker: Mutex<Option<WorkerProcess>>,
    pid: AtomicU32,
    unloads: AtomicUsize,
    incidents: Mutex<CoreMlWorkerIncidents>,
}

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

impl CoreMlProcessEngine {
    pub fn new(model_dir: impl AsRef<Path>, executable: impl AsRef<Path>) -> Self {
        Self {
            model_dir: model_dir.as_ref().to_owned(),
            executable: executable.as_ref().to_owned(),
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

    fn remove_worker(&self, worker: &mut Option<WorkerProcess>) {
        drop(worker.take());
        self.pid.store(0, Ordering::Release);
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
        let mut active =
            WorkerProcess::spawn(&self.executable, &self.model_dir).map_err(|error| {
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

impl SpeechEngine for CoreMlProcessEngine {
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
        "coreml-process-tdt-v3"
    }

    fn transcribe(
        &self,
        samples: &[f32],
        cancel: &AtomicBool,
    ) -> Result<SpeechHypothesis, SttError> {
        let cancelled = || cancel.load(Ordering::Acquire) || self.unloading();
        if cancelled() {
            return Err(SttError::Cancelled);
        }
        if samples.is_empty() || samples.len() > MAX_MODEL_SAMPLES {
            return Err(SttError::InvalidWindow(format!(
                "expected 1..={MAX_MODEL_SAMPLES} samples, got {}",
                samples.len()
            )));
        }
        let mut worker = self.worker.lock();
        self.ensure_worker(&mut worker, &cancelled)?;
        if cancelled() {
            return Err(SttError::Cancelled);
        }
        let active = worker.as_mut().ok_or(SttError::NotLoaded)?;
        match active.decode(samples, cancelled) {
            Ok(_) if cancelled() => Err(SttError::Cancelled),
            Ok(result) => result,
            Err(error) => {
                // Sample the child before Drop can send its own termination signal.
                let observed_status = active.child.try_wait();
                self.remove_worker(&mut worker);
                if cancelled() {
                    self.incidents.lock().cancelled_ipc += 1;
                    Err(SttError::Cancelled)
                } else {
                    let mut incidents = self.incidents.lock();
                    incidents.record_decode_ipc(&error);
                    incidents.record_worker_status(observed_status);
                    Err(error.into_stt_error())
                }
            }
        }
    }
}

struct Job {
    id: u64,
    samples: Vec<f32>,
    cancelled: Arc<AtomicBool>,
}

type ActiveJob = Mutex<Option<(u64, Arc<AtomicBool>)>>;

fn read_requests(
    mut stream: UnixStream,
    requests: mpsc::SyncSender<Job>,
    active: &ActiveJob,
) -> io::Result<()> {
    let mut last_id = 0;
    loop {
        let header = receive_header(&mut stream, MAX_PCM_BYTES, &mut |_| Ok(()))?;
        match header.kind {
            DECODE if header.id > last_id && header.length != 0 && header.length % 4 == 0 => {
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
        .name("coreml-control".into())
        .spawn(move || {
            let result = read_requests(reader, requests, &read_active);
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
                engine.transcribe(&job.samples, &job.cancelled)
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
        .map_err(|_| io::Error::other("Core ML control thread failed"))?;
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
    // Own a distinct descriptor. It cannot be inherited by another process.
    let fd = unsafe { libc::fcntl(libc::STDIN_FILENO, libc::F_DUPFD_CLOEXEC, 3) };
    if fd < 0 {
        return Err(io::Error::last_os_error().into());
    }
    let stream = unsafe { UnixStream::from_raw_fd(fd) };
    if !stream.local_addr()?.is_unnamed() || !stream.peer_addr()?.is_unnamed() {
        return Err(invalid_protocol().into());
    }
    serve(stream, &CoreMlTdtEngine::new(model_dir), || {
        // The owning app has disconnected. Exit even if native model load or
        // prediction is stuck and cannot reach a cooperative cancellation check.
        unsafe { libc::_exit(0) }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsFd;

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
            DecodeIpcError::WriteRequest(io::ErrorKind::BrokenPipe.into()).into_stt_error(),
            SttError::WorkerDisconnected
        ));
        assert!(matches!(
            DecodeIpcError::ReadResponse(io::ErrorKind::UnexpectedEof.into()).into_stt_error(),
            SttError::WorkerDisconnected
        ));
        for kind in [io::ErrorKind::TimedOut, io::ErrorKind::InvalidData] {
            assert!(matches!(
                DecodeIpcError::ReadResponse(kind.into()).into_stt_error(),
                SttError::InferenceFailed(_)
            ));
        }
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

    #[test]
    fn worker_exit_during_decode_allows_fresh_audio() {
        if std::env::var_os(WORKER_FIXTURE_ENV).is_some() {
            let socket = io::stdin().as_fd().try_clone_to_owned().unwrap();
            serve(
                UnixStream::from(socket),
                &TestEngine::ExitOnSentinelAudio,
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
    fn active_cancellation_preserves_worker_for_next_request() {
        let (mut parent, child) = pair();
        let (entered, started) = mpsc::channel();
        let serving =
            thread::spawn(move || serve(child, &TestEngine::AwaitCancellation(entered), || {}));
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
        header[9..].copy_from_slice(&((MAX_PCM_BYTES as u32) + 1).to_le_bytes());
        parent.write_all(&header).unwrap();
        let result = receive_frame(&mut child, MAX_PCM_BYTES, |_| Ok(()));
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
                Instant::now() + Duration::from_secs(2),
                &|| false,
            )
            .unwrap();
        });
        let header = receive_header(&mut child, MAX_PCM_BYTES, &mut |_| Ok(())).unwrap();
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
            serve(child, &TestEngine::AwaitCancellation(entered), move || {
                let _ = disconnect.send(());
            })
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
