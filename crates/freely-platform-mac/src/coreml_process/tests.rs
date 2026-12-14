use super::socket::{
    check_deadline, receive_frame, receive_header, send_frame, send_pcm, worker_socket_pair,
};
use super::worker::serve;
use super::*;
#[cfg(feature = "whisper-local")]
use freely_stt::whisper_models::whisper_models;
use freely_stt::worker_protocol::{Kind, Reply, HEADER_BYTES, MAX_RESPONSE_BYTES, PCM_CHUNK_BYTES};
use std::io::{Read, Write};
use std::mem::{size_of, size_of_val};
use std::net::Shutdown;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::thread;
use std::time::Instant;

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
    worker_socket_pair().unwrap()
}

fn send(stream: &mut UnixStream, kind: Kind, id: u64, payload: &[u8]) {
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

fn receive(stream: &mut UnixStream) -> Reply {
    let deadline = Instant::now() + Duration::from_secs(2);
    receive_frame(stream, MAX_RESPONSE_BYTES, |_| check_deadline(deadline)).unwrap()
}

fn assert_worker_reaped(pid: u32) {
    // The PID is from a child owned by this test. WNOHANG cannot block.
    let result = unsafe { libc::waitpid(pid as libc::pid_t, std::ptr::null_mut(), libc::WNOHANG) };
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
    use freely_stt::worker_protocol::Framing;

    let (mut parent, child) = pair();
    let serving = thread::spawn(move || {
        serve(
            child,
            &TestEngine::ExitOnSentinelAudio,
            WHISPER_LIMITS.max_samples,
            || {},
        )
    });
    assert_eq!(receive(&mut parent).kind, Kind::Ready);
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
    assert_eq!((reply.kind, reply.id), (Kind::Transcript, 1));

    let oversized_bytes = (30 * 16_000 + 1) * size_of::<f32>();
    parent
        .write_all(
            &Framing::ImmediateStart
                .encode(Kind::Decode, 2, oversized_bytes)
                .unwrap(),
        )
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

    let engine = CoreMlProcessEngine::new(WORKER_FIXTURE_TEST, std::env::current_exe().unwrap());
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
fn one_pcm_chunk_fits_before_the_control_thread_is_scheduled() {
    let (mut parent, mut child) = pair();
    let samples = vec![0.25; PCM_CHUNK_BYTES / size_of::<f32>()];
    send_pcm(
        &mut parent,
        1,
        &samples,
        SpeechDecodeIntent::Partial,
        Instant::now() + Duration::from_millis(250),
        &|| false,
    )
    .unwrap();
    let header = receive_header(&mut child, PCM_CHUNK_BYTES, &mut |_| Ok(())).unwrap();
    assert_eq!(
        (header.id, header.kind, header.length),
        (1, Kind::DecodePartial, PCM_CHUNK_BYTES)
    );
    let mut data = vec![0; header.length];
    child.read_exact(&mut data).unwrap();
    assert!(data
        .as_chunks::<4>()
        .0
        .iter()
        .all(|bytes| f32::from_le_bytes(*bytes) == 0.25));
}

#[test]
fn brief_scheduling_stall_during_a_long_window_preserves_the_worker() {
    let engine = CoreMlProcessEngine::new(WORKER_FIXTURE_TEST, std::env::current_exe().unwrap());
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
    let engine = CoreMlProcessEngine::new(WORKER_FIXTURE_TEST, std::env::current_exe().unwrap());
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
    let engine = CoreMlProcessEngine::new(WORKER_FIXTURE_TEST, std::env::current_exe().unwrap());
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
fn cancellation_during_the_last_ready_read_wins() {
    let mut worker = WorkerProcess::spawn(
        &WorkerExecutable::Current(std::env::current_exe().unwrap()),
        Path::new(WORKER_FIXTURE_TEST),
        &WorkerBackend::CoreMl,
    )
    .unwrap();
    // Queue a complete reply so the first read cannot time out. Simulate a stop
    // immediately after the pre-read check, before readiness is committed.
    let (parent, mut child) = pair();
    let _fixture_stream = std::mem::replace(&mut worker.stream, parent);
    send(&mut child, Kind::Ready, 0, &[]);
    let cancelled = AtomicBool::new(false);
    let result = worker.wait_until_ready(|| cancelled.swap(true, Ordering::AcqRel));
    assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::Interrupted));
}

#[test]
fn cancellation_cannot_target_the_readiness_handshake() {
    let (mut parent, child) = pair();
    let serving = thread::spawn(move || {
        serve(
            child,
            &TestEngine::ExitOnSentinelAudio,
            MAX_MODEL_SAMPLES,
            || {},
        )
    });
    assert_eq!(receive(&mut parent).kind, Kind::Ready);
    send(&mut parent, Kind::Cancel, 0, &[]);
    parent.shutdown(Shutdown::Write).unwrap();
    assert!(matches!(
        serving.join().unwrap(),
        Err(SttError::Io(error)) if error.kind() == io::ErrorKind::InvalidData
    ));
}

#[test]
fn socket_uses_the_original_partial_decode_bytes() {
    let (mut parent, mut child) = pair();
    send_pcm(
        &mut parent,
        0x0102_0304_0506_0708,
        &[1.0, -0.5],
        SpeechDecodeIntent::Partial,
        Instant::now() + Duration::from_secs(2),
        &|| false,
    )
    .unwrap();
    let mut request = [0; 21];
    child.read_exact(&mut request).unwrap();
    assert_eq!(
        request,
        [7, 8, 7, 6, 5, 4, 3, 2, 1, 8, 0, 0, 0, 0, 0, 128, 63, 0, 0, 0, 191,]
    );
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
    assert_eq!((ready.kind, ready.id), (Kind::Ready, 0));

    send(&mut parent, Kind::Decode, 1, &1.0f32.to_le_bytes());
    started.recv_timeout(Duration::from_secs(2)).unwrap();
    send(&mut parent, Kind::Cancel, 1, &[]);
    let cancelled = receive(&mut parent);
    assert_eq!((cancelled.kind, cancelled.id), (Kind::Cancelled, 1));

    send(&mut parent, Kind::Cancel, 1, &[]);
    send(&mut parent, Kind::Decode, 2, &2.0f32.to_le_bytes());
    let next = receive(&mut parent);
    assert_eq!((next.kind, next.id), (Kind::Transcript, 2));
    let response: SpeechHypothesis = serde_json::from_slice(&next.payload).unwrap();
    assert_eq!(response.text, "ready");
    drop(parent);
    serving.join().unwrap().unwrap();
}

#[test]
fn rejects_oversized_payload_from_header_alone() {
    let (mut parent, mut child) = pair();
    let mut header = [0; HEADER_BYTES];
    header[0] = 2;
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
    assert_eq!((header.kind, header.id), (Kind::Decode, 7));
    assert_eq!(header.length, size_of_val(expected.as_slice()));
    let mut bytes = vec![0; header.length];
    child.read_exact(&mut bytes).unwrap();
    assert_eq!(
        bytes,
        expected
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect::<Vec<_>>()
    );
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
    assert_eq!(receive(&mut parent).kind, Kind::Ready);
    send(&mut parent, Kind::Decode, 1, &1.0f32.to_le_bytes());
    started.recv_timeout(Duration::from_secs(2)).unwrap();
    drop(parent);
    disconnected.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(matches!(
        serving.join().unwrap(),
        Err(SttError::Io(error)) if
            matches!(error.kind(), io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset)
    ));
}
