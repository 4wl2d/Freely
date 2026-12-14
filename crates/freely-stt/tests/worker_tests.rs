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

struct ControlledWorker {
    worker: SingleModelWorker,
    starts: mpsc::Receiver<(f32, SpeechDecodeIntent)>,
    release: mpsc::Sender<()>,
}

fn controlled_worker() -> ControlledWorker {
    let (started, starts) = mpsc::channel();
    let (release, proceed) = mpsc::channel();
    let engine = Arc::new(BlockingDecoder {
        started,
        proceed: Mutex::new(proceed),
        loaded: AtomicBool::new(false),
    });
    ControlledWorker {
        worker: SingleModelWorker::new(engine),
        starts,
        release,
    }
}

#[test]
fn replacing_a_source_rejects_its_late_decode_without_disturbing_the_other_source() {
    let ControlledWorker {
        worker,
        starts,
        release,
    } = controlled_worker();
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
    assert!(!worker.engine().is_loaded());
    assert!(matches!(starts.try_recv(), Err(mpsc::TryRecvError::Empty)));
}

#[test]
fn a_waiting_final_runs_before_partials_and_survives_a_new_partial() {
    let ControlledWorker {
        worker,
        starts,
        release,
    } = controlled_worker();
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

#[test]
fn a_cancelled_pending_final_does_not_suppress_the_next_partial() {
    let ControlledWorker {
        worker,
        starts,
        release,
    } = controlled_worker();
    let active = worker.submit(SttSource::LocalUser, 1, vec![1.0]);
    assert_eq!(starts.recv_timeout(TEST_TIMEOUT).unwrap().0, 1.0);

    let abandoned = worker.submit(SttSource::SystemAudio, 1, vec![2.0]);
    abandoned.cancel();
    let fresh = worker.submit_shared_with_intent(
        SttSource::SystemAudio,
        1,
        Arc::new(vec![3.0]),
        SpeechDecodeIntent::Partial,
    );
    release.send(()).unwrap();
    assert_eq!(active.recv().unwrap().text, "1");
    assert!(matches!(abandoned.recv(), Err(SttError::Cancelled)));
    release.send(()).unwrap();
    assert_eq!(fresh.recv().unwrap().text, "3");
    assert_eq!(worker.stats().cancelled_count, 1);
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
fn external_cancellation_waits_for_the_worker_to_release_the_window() {
    let (loading, started) = mpsc::channel();
    let engine = Arc::new(BlockingLoader {
        loading,
        observed_cancel: AtomicBool::new(false),
    });
    let worker = SingleModelWorker::try_new(engine.clone()).unwrap();
    let mut samples = Arc::new(vec![0.0]);
    let job = worker.submit_shared(SttSource::SystemAudio, 1, samples.clone());
    started.recv_timeout(TEST_TIMEOUT).unwrap();
    assert!(matches!(
        job.recv_with_cancel(&AtomicBool::new(true)),
        Err(SttError::Cancelled)
    ));
    assert!(engine.observed_cancel.load(Ordering::Acquire));
    assert!(Arc::get_mut(&mut samples).is_some());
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

/// Pause native teardown while another thread submits a late request.
struct BlockingUnload {
    started: mpsc::Sender<()>,
    proceed: Mutex<mpsc::Receiver<()>>,
}

impl SpeechEngine for BlockingUnload {
    fn ensure_loaded(&self) -> Result<(), SttError> {
        Ok(())
    }

    fn unload(&self) {
        if self.started.send(()).is_ok() {
            let _ = self.proceed.lock().recv_timeout(TEST_TIMEOUT);
        }
    }

    fn is_loaded(&self) -> bool {
        false
    }

    fn backend_name(&self) -> &'static str {
        "fixture"
    }

    fn transcribe(&self, _: &[f32], _: &AtomicBool) -> Result<SpeechHypothesis, SttError> {
        Err(SttError::NotLoaded)
    }
}

#[test]
fn unload_rejects_late_work_without_holding_the_queue_lock() {
    let (started, unloading) = mpsc::channel();
    let (release, proceed) = mpsc::channel();
    let worker = Arc::new(SingleModelWorker::new(Arc::new(BlockingUnload {
        started,
        proceed: Mutex::new(proceed),
    })));
    let unloading_worker = worker.clone();
    let teardown = std::thread::spawn(move || unloading_worker.unload_sync());
    unloading.recv_timeout(TEST_TIMEOUT).unwrap();

    let (reply, received) = mpsc::channel();
    let submitting_worker = worker.clone();
    let submission = std::thread::spawn(move || {
        let late = submitting_worker.submit(SttSource::LocalUser, 1, vec![0.0]);
        reply.send(late.recv()).unwrap();
    });
    let result = received.recv_timeout(TEST_TIMEOUT / 2);
    drop(unloading);
    release.send(()).unwrap();
    teardown.join().unwrap();
    submission.join().unwrap();
    assert!(matches!(result, Ok(Err(SttError::Cancelled))), "{result:?}");
    assert_eq!(worker.stats().cancelled_count, 1);
}

#[test]
fn a_lost_worker_thread_never_leaves_new_requests_waiting_forever() {
    let ControlledWorker { worker, starts, .. } = controlled_worker();
    // Losing this fixture channel panics the decoder after it picks up work.
    drop(starts);
    let first = worker.submit(SttSource::LocalUser, 1, vec![0.0]);
    assert!(matches!(first.recv(), Err(SttError::WorkerDisconnected)));
    let next = worker.submit(SttSource::SystemAudio, 1, vec![0.0]);
    let result = next.receiver.recv_timeout(TEST_TIMEOUT);
    assert!(
        matches!(result, Ok(Err(SttError::WorkerDisconnected))),
        "{result:?}"
    );
    worker.unload_sync();
}
