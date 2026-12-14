//! Child-side entry points and request handling. A dedicated reader can
//! cancel a running decode and detect loss of the parent during native load.

use super::socket::{send_frame, POLL_INTERVAL, WRITE_TIMEOUT};
#[cfg(feature = "whisper-local")]
use super::{validate_whisper_path, WHISPER_LIMITS};
use super::{WorkerLimits, COREML_LIMITS};
use crate::CoreMlTdtEngine;
use freely_stt::worker_protocol::{invalid_protocol, Framing, Kind};
#[cfg(feature = "whisper-local")]
use freely_stt::{whisper_cpp::WhisperCppEngine, whisper_models::whisper_models};
use freely_stt::{SpeechEngine, SttError};
use std::io;
use std::net::Shutdown;
use std::os::fd::FromRawFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Instant;

pub(super) fn serve(
    mut stream: UnixStream,
    engine: &dyn SpeechEngine,
    max_samples: usize,
    on_disconnect: impl FnOnce() + Send + 'static,
) -> Result<(), SttError> {
    stream.set_write_timeout(Some(POLL_INTERVAL))?;
    let reader = stream.try_clone()?;
    let (requests, decoder) = Framing::ImmediateStart.request_channel(max_samples);
    let stopping = Arc::new(AtomicBool::new(false));
    let read_stopping = stopping.clone();
    let control = thread::Builder::new()
        .name("local-speech-control".into())
        .spawn(move || {
            let result = requests.read_from(reader);
            if !read_stopping.load(Ordering::Acquire) {
                on_disconnect();
            }
            result
        })?;
    let result = (|| {
        let loaded = engine.ensure_loaded();
        send_frame(
            &mut stream,
            if loaded.is_ok() {
                Kind::Ready
            } else {
                Kind::Failed
            },
            0,
            &[],
            Instant::now() + WRITE_TIMEOUT,
            || false,
        )?;
        loaded?;
        while let Some(reply) = decoder.next_reply(engine) {
            send_frame(
                &mut stream,
                reply.kind,
                reply.id,
                &reply.payload,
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
