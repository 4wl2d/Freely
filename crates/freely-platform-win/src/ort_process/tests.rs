use super::bridge::{decode, wait_ready, PipeBridge};
use super::protocol::serve;
use super::{transport_reason, WorkerReason, DECODE_TIMEOUT, WHISPER_MAX_MODEL_SAMPLES};
use freely_stt::tdt::MAX_MODEL_SAMPLES;
use freely_stt::worker_protocol::{decode_transport_error, WorkerDeadlineElapsed};
use freely_stt::{SpeechDecodeIntent, SpeechEngine, SpeechHypothesis, SttError};
use std::io;
use std::io::pipe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

struct TestEngine {
    loading: Arc<AtomicBool>,
    release_load: Option<Receiver<()>>,
    decoding: Arc<AtomicBool>,
    release_decode: Option<Receiver<()>>,
    intents: Arc<parking_lot::Mutex<Vec<SpeechDecodeIntent>>>,
}

// A Receiver itself is not Sync. The stub is used only on the serving thread,
// but SpeechEngine still requires its concrete type to be Sync.
struct TestState(parking_lot::Mutex<TestEngine>);

impl SpeechEngine for TestState {
    fn ensure_loaded(&self) -> Result<(), SttError> {
        let state = self.0.lock();
        state.loading.store(true, Ordering::Release);
        if let Some(release) = &state.release_load {
            release.recv_timeout(Duration::from_secs(3)).unwrap();
        }
        Ok(())
    }

    fn unload(&self) {}

    fn is_loaded(&self) -> bool {
        true
    }

    fn backend_name(&self) -> &'static str {
        "pipe-test"
    }

    fn transcribe(
        &self,
        samples: &[f32],
        cancel: &AtomicBool,
    ) -> Result<SpeechHypothesis, SttError> {
        let state = self.0.lock();
        if samples == [1.0] {
            state.decoding.store(true, Ordering::Release);
            if let Some(release) = &state.release_decode {
                release.recv_timeout(Duration::from_secs(3)).unwrap();
            } else {
                let deadline = Instant::now() + Duration::from_secs(3);
                while !cancel.load(Ordering::Acquire) {
                    assert!(Instant::now() < deadline, "no cancellation was received");
                    thread::park_timeout(Duration::from_millis(1));
                }
                return Err(SttError::Cancelled);
            }
        }
        Ok(SpeechHypothesis {
            text: format!(
                "{:x}:{:x}",
                samples[0].to_bits(),
                samples.last().unwrap().to_bits()
            ),
            confidence: None,
            token_count: samples.len(),
            processing_ms: 0.0,
        })
    }

    fn transcribe_with_intent(
        &self,
        samples: &[f32],
        cancel: &AtomicBool,
        intent: SpeechDecodeIntent,
    ) -> Result<SpeechHypothesis, SttError> {
        self.0.lock().intents.lock().push(intent);
        self.transcribe(samples, cancel)
    }
}

fn start_serving(engine: TestEngine) -> (PipeBridge, JoinHandle<Result<(), SttError>>) {
    start_serving_with_limit(engine, MAX_MODEL_SAMPLES)
}

fn start_serving_with_limit(
    engine: TestEngine,
    max_samples: usize,
) -> (PipeBridge, JoinHandle<Result<(), SttError>>) {
    let (reply_read, reply_write) = pipe().unwrap();
    let (request_read, request_write) = pipe().unwrap();
    let server = thread::spawn(move || {
        serve(
            request_read,
            reply_write,
            &TestState(parking_lot::Mutex::new(engine)),
            max_samples,
        )
    });
    (
        PipeBridge::start(reply_read, request_write).unwrap(),
        server,
    )
}

fn engine() -> TestEngine {
    TestEngine {
        loading: Arc::new(AtomicBool::new(false)),
        release_load: None,
        decoding: Arc::new(AtomicBool::new(false)),
        release_decode: None,
        intents: Arc::default(),
    }
}

#[test]
fn closed_reply_pipe_is_a_recoverable_worker_disconnect() {
    let (reply_read, reply_write) = pipe().unwrap();
    let (_request_read, request_write) = pipe().unwrap();
    let bridge = PipeBridge::start(reply_read, request_write).unwrap();
    drop(reply_write);
    let error = decode(
        &bridge,
        1,
        &[1.0],
        SpeechDecodeIntent::Final,
        Duration::from_secs(2),
        || false,
        || false,
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    assert!(matches!(
        decode_transport_error(&error, false, false),
        SttError::WorkerDisconnected
    ));
    assert!(bridge.join());
}

#[test]
fn unconfirmed_deadline_and_corrupt_reply_are_fatal() {
    assert_eq!(
        transport_reason(&io::ErrorKind::TimedOut.into()),
        WorkerReason::OtherTransport
    );
    assert!(matches!(
        decode_transport_error(
            &io::Error::new(io::ErrorKind::TimedOut, WorkerDeadlineElapsed),
            false,
            false,
        ),
        SttError::InferenceFailed(_)
    ));
    for kind in [io::ErrorKind::TimedOut, io::ErrorKind::InvalidData] {
        assert!(matches!(
            decode_transport_error(&kind.into(), false, true),
            SttError::InferenceFailed(_)
        ));
    }
    assert!(matches!(
        decode_transport_error(
            &io::Error::new(io::ErrorKind::TimedOut, WorkerDeadlineElapsed),
            true,
            true,
        ),
        SttError::Cancelled
    ));
}

#[test]
fn an_elapsed_local_decode_is_recoverable_after_confirmed_worker_cleanup() {
    let (reply_read, reply_write) = pipe().unwrap();
    let (_request_read, request_write) = pipe().unwrap();
    let bridge = PipeBridge::start(reply_read, request_write).unwrap();
    let error = decode(
        &bridge,
        1,
        &[1.0],
        SpeechDecodeIntent::Final,
        Duration::ZERO,
        || false,
        || false,
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert_eq!(transport_reason(&error), WorkerReason::Deadline);
    drop(reply_write);
    assert!(bridge.join());
    assert!(matches!(
        decode_transport_error(&error, false, true),
        SttError::WorkerTimedOut
    ));
}

#[test]
fn startup_is_gated_and_can_be_cancelled_while_model_loads() {
    let (release, signal) = mpsc::channel();
    let engine = TestEngine {
        release_load: Some(signal),
        ..engine()
    };
    let loading = Arc::clone(&engine.loading);
    let (mut bridge, server) = start_serving(engine);
    assert!(!loading.load(Ordering::Acquire));
    let result = wait_ready(&bridge, Duration::from_secs(2), || {
        loading.load(Ordering::Acquire)
    });
    assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::Interrupted));
    release.send(()).unwrap();
    bridge.disconnect();
    server.join().unwrap().unwrap();
    assert!(bridge.join());
}

#[test]
fn cooperative_cancel_reuses_worker_without_a_stale_transcript() {
    assert_cooperative_cancel(SpeechDecodeIntent::Final);
}

#[test]
fn partial_and_final_share_the_worker_pcm_and_cancellation_contract() {
    assert_cooperative_cancel(SpeechDecodeIntent::Partial);
}

fn assert_cooperative_cancel(intent: SpeechDecodeIntent) {
    let engine = engine();
    let decoding = Arc::clone(&engine.decoding);
    let intents = Arc::clone(&engine.intents);
    let (mut bridge, server) = start_serving(engine);
    wait_ready(&bridge, Duration::from_secs(2), || false).unwrap();

    let result = decode(
        &bridge,
        1,
        &[1.0],
        intent,
        DECODE_TIMEOUT,
        || decoding.load(Ordering::Acquire),
        || false,
    );
    assert!(matches!(result, Ok(Err(SttError::Cancelled))));
    let mut samples = vec![0.0; 4096 + 7];
    samples[0] = 1.25;
    *samples.last_mut().unwrap() = -1.5;
    let result = decode(
        &bridge,
        2,
        &samples,
        SpeechDecodeIntent::Final,
        DECODE_TIMEOUT,
        || false,
        || false,
    )
    .unwrap()
    .unwrap();
    assert_eq!(result.text, "3fa00000:bfc00000");
    assert_eq!(result.token_count, samples.len());
    assert_eq!(
        intents.lock().as_slice(),
        &[intent, SpeechDecodeIntent::Final]
    );

    bridge.disconnect();
    server.join().unwrap().unwrap();
    assert!(bridge.join());
}

#[test]
fn the_shared_pipe_preserves_a_full_whisper_window() {
    let (mut bridge, server) = start_serving_with_limit(engine(), WHISPER_MAX_MODEL_SAMPLES);
    wait_ready(&bridge, Duration::from_secs(2), || false).unwrap();

    let mut samples = vec![0.0; WHISPER_MAX_MODEL_SAMPLES];
    samples[0] = 1.25;
    *samples.last_mut().unwrap() = -1.5;
    let result = decode(
        &bridge,
        1,
        &samples,
        SpeechDecodeIntent::Final,
        DECODE_TIMEOUT,
        || false,
        || false,
    )
    .unwrap()
    .unwrap();
    assert_eq!(result.text, "3fa00000:bfc00000");
    assert_eq!(result.token_count, WHISPER_MAX_MODEL_SAMPLES);

    bridge.disconnect();
    server.join().unwrap().unwrap();
    assert!(bridge.join());
}

#[test]
fn hung_inference_expires_when_worker_ignores_cancel() {
    let (release, signal) = mpsc::channel();
    let engine = TestEngine {
        release_decode: Some(signal),
        ..engine()
    };
    let decoding = Arc::clone(&engine.decoding);
    let (mut bridge, server) = start_serving(engine);
    wait_ready(&bridge, Duration::from_secs(2), || false).unwrap();
    let result = decode(
        &bridge,
        1,
        &[1.0],
        SpeechDecodeIntent::Final,
        DECODE_TIMEOUT,
        || decoding.load(Ordering::Acquire),
        || false,
    );
    assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::TimedOut));
    release.send(()).unwrap();
    bridge.disconnect();
    server.join().unwrap().unwrap();
    assert!(bridge.join());
}
