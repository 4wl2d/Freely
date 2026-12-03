use freely_stt::{
    SingleModelWorker, SpeechDecodeIntent, SpeechEngine, SpeechHypothesis, SttError, SttSource,
};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

const TEST_TIMEOUT: Duration = Duration::from_secs(2);

struct BlockingDecoder {
    started: mpsc::Sender<(f32, SpeechDecodeIntent)>,
    proceed: Mutex<mpsc::Receiver<()>>,
    loaded: AtomicBool,
}

impl SpeechEngine for BlockingDecoder {
    fn ensure_loaded(&self) -> Result<(), SttError> {
        self.loaded.store(true, Ordering::Release);
        Ok(())
    }

    fn unload(&self) {
        self.loaded.store(false, Ordering::Release);
    }

    fn is_loaded(&self) -> bool {
        self.loaded.load(Ordering::Acquire)
    }

    fn backend_name(&self) -> &'static str {
        "fixture"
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
        _: &AtomicBool,
        intent: SpeechDecodeIntent,
    ) -> Result<SpeechHypothesis, SttError> {
        let id = samples[0];
        self.started.send((id, intent)).unwrap();
        self.proceed
            .lock()
            .recv_timeout(TEST_TIMEOUT)
            .map_err(|_| SttError::Cancelled)?;
        Ok(SpeechHypothesis {
            text: id.to_string(),
            confidence: None,
            token_count: 1,
            processing_ms: 0.0,
        })
    }
}

#[test]
fn replacing_a_source_rejects_its_late_decode_without_disturbing_the_other_source() {
    let (started, starts) = mpsc::channel();
    let (release, proceed) = mpsc::channel();
    let engine = Arc::new(BlockingDecoder {
        started,
        proceed: Mutex::new(proceed),
        loaded: AtomicBool::new(false),
    });
    let worker = SingleModelWorker::new(engine.clone());

    let old = worker.submit_shared_with_intent(
        SttSource::LocalUser,
        1,
        Arc::new(vec![1.0]),
        SpeechDecodeIntent::Partial,
    );
    assert_eq!(
        starts.recv_timeout(TEST_TIMEOUT).unwrap(),
        (1.0, SpeechDecodeIntent::Partial)
    );
    let other = worker.submit(SttSource::SystemAudio, 1, vec![2.0]);
    let superseded = worker.submit_shared_with_intent(
        SttSource::LocalUser,
        2,
        Arc::new(vec![3.0]),
        SpeechDecodeIntent::Partial,
    );
    let current = worker.submit_shared_with_intent(
        SttSource::LocalUser,
        2,
        Arc::new(vec![4.0]),
        SpeechDecodeIntent::Partial,
    );
    assert!(matches!(superseded.recv(), Err(SttError::Cancelled)));
    worker.retire_source(SttSource::LocalUser, 1);
    let stale = worker.submit(SttSource::LocalUser, 1, vec![5.0]);
    assert!(matches!(stale.recv(), Err(SttError::Cancelled)));

    release.send(()).unwrap();
    assert!(matches!(old.recv(), Err(SttError::Cancelled)));
    assert_eq!(
        starts.recv_timeout(TEST_TIMEOUT).unwrap(),
        (2.0, SpeechDecodeIntent::Final)
    );
    release.send(()).unwrap();
    assert_eq!(other.recv().unwrap().text, "2");
    assert_eq!(
        starts.recv_timeout(TEST_TIMEOUT).unwrap(),
        (4.0, SpeechDecodeIntent::Partial)
    );
    release.send(()).unwrap();
    assert_eq!(current.recv().unwrap().text, "4");

    worker.retire_source(SttSource::LocalUser, 2);
    let stopped = worker.submit(SttSource::LocalUser, 2, vec![6.0]);
    assert!(matches!(stopped.recv(), Err(SttError::Cancelled)));
    worker.unload_sync();
    assert!(!engine.is_loaded());
    assert!(matches!(starts.try_recv(), Err(mpsc::TryRecvError::Empty)));
}

#[test]
fn a_waiting_final_runs_before_partials_and_survives_a_new_partial() {
    let (started, starts) = mpsc::channel();
    let (release, proceed) = mpsc::channel();
    let worker = SingleModelWorker::new(Arc::new(BlockingDecoder {
        started,
        proceed: Mutex::new(proceed),
        loaded: AtomicBool::new(false),
    }));
    let submit = |source, sample, intent| {
        worker.submit_shared_with_intent(source, 1, Arc::new(vec![sample]), intent)
    };
    let active = submit(SttSource::LocalUser, 1.0, SpeechDecodeIntent::Partial);
    assert_eq!(starts.recv_timeout(TEST_TIMEOUT).unwrap().0, 1.0);
    let remote = submit(SttSource::SystemAudio, 2.0, SpeechDecodeIntent::Partial);
    let final_local = submit(SttSource::LocalUser, 3.0, SpeechDecodeIntent::Final);
    let newer = submit(SttSource::LocalUser, 4.0, SpeechDecodeIntent::Partial);

    assert!(matches!(newer.recv(), Err(SttError::Cancelled)));
    release.send(()).unwrap();
    assert_eq!(active.recv().unwrap().text, "1");
    assert_eq!(
        starts.recv_timeout(TEST_TIMEOUT).unwrap(),
        (3.0, SpeechDecodeIntent::Final)
    );
    release.send(()).unwrap();
    assert_eq!(final_local.recv().unwrap().text, "3");
    assert_eq!(
        starts.recv_timeout(TEST_TIMEOUT).unwrap(),
        (2.0, SpeechDecodeIntent::Partial)
    );
    release.send(()).unwrap();
    assert_eq!(remote.recv().unwrap().text, "2");
}

struct BlockingLoader {
    loading: mpsc::Sender<()>,
    observed_cancel: AtomicBool,
}

impl SpeechEngine for BlockingLoader {
    fn ensure_loaded(&self) -> Result<(), SttError> {
        Err(SttError::LoadFailed("cancellable load was bypassed".into()))
    }

    fn ensure_loaded_with_cancel(&self, cancel: &AtomicBool) -> Result<(), SttError> {
        self.loading.send(()).unwrap();
        let deadline = Instant::now() + TEST_TIMEOUT;
        while Instant::now() < deadline {
            if cancel.load(Ordering::Acquire) {
                self.observed_cancel.store(true, Ordering::Release);
                return Err(SttError::Cancelled);
            }
            std::thread::yield_now();
        }
        Err(SttError::LoadFailed("fixture timed out".into()))
    }

    fn unload(&self) {}

    fn is_loaded(&self) -> bool {
        false
    }

    fn backend_name(&self) -> &'static str {
        "fixture"
    }

    fn transcribe(&self, _: &[f32], _: &AtomicBool) -> Result<SpeechHypothesis, SttError> {
        panic!("cancelled load must never start transcription");
    }
}

#[test]
fn unload_cancels_loading_before_waiting_for_the_worker() {
    let (loading, started) = mpsc::channel();
    let engine = Arc::new(BlockingLoader {
        loading,
        observed_cancel: AtomicBool::new(false),
    });
    let worker = SingleModelWorker::new(engine.clone());
    let job = worker.submit(SttSource::SystemAudio, 1, vec![0.0]);
    started.recv_timeout(TEST_TIMEOUT).unwrap();
    worker.unload_sync();
    assert!(engine.observed_cancel.load(Ordering::Acquire));
    assert!(matches!(job.recv(), Err(SttError::Cancelled)));
}
