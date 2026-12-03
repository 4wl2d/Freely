use crate::{SpeechDecodeIntent, SpeechEngine, SpeechHypothesis, SttError, SttSource};
use crossbeam_channel::{bounded, Receiver, Sender};
use parking_lot::{Condvar, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

struct QueuedJob {
    epoch: u64,
    samples: Arc<Vec<f32>>,
    intent: SpeechDecodeIntent,
    cancel: Arc<AtomicBool>,
    reply: Sender<Result<SpeechHypothesis, SttError>>,
}

#[derive(Default)]
struct SourceQueue {
    pending: Option<QueuedJob>,
    epoch: u64,
    retired: bool,
}

struct ActiveJob {
    source: SttSource,
    cancel: Arc<AtomicBool>,
}

struct QueueState {
    local: SourceQueue,
    remote: SourceQueue,
    active: Option<ActiveJob>,
    last_served: SttSource,
    unload_requested: bool,
    shutdown: bool,
    completed_local: u64,
    completed_remote: u64,
    cancelled_count: u64,
}

impl QueueState {
    fn source(&mut self, source: SttSource) -> &mut SourceQueue {
        match source {
            SttSource::LocalUser => &mut self.local,
            SttSource::SystemAudio => &mut self.remote,
        }
    }

    fn cancel_source(&mut self, source: SttSource) {
        if let Some(pending) = self.source(source).pending.take() {
            self.cancel_pending(pending);
        }
        if let Some(active) = &self.active {
            if active.source == source {
                active.cancel.store(true, Ordering::Release);
            }
        }
    }

    fn cancel_pending(&mut self, job: QueuedJob) {
        job.cancel.store(true, Ordering::Release);
        drop(job.samples);
        let _ = job.reply.try_send(Err(SttError::Cancelled));
        self.cancelled_count += 1;
    }

    fn cancel_all(&mut self) {
        self.cancel_source(SttSource::LocalUser);
        self.cancel_source(SttSource::SystemAudio);
    }
}

#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct WorkerStats {
    pub completed_local: u64,
    pub completed_remote: u64,
    pub cancelled_count: u64,
}

pub struct WorkerRequestHandle {
    pub receiver: Receiver<Result<SpeechHypothesis, SttError>>,
    cancel: Arc<AtomicBool>,
}

impl WorkerRequestHandle {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    pub fn recv(self) -> Result<SpeechHypothesis, SttError> {
        self.receiver.recv().unwrap_or(Err(SttError::Cancelled))
    }
}

/// Serialized single-model dual-source worker.
///
/// Shares one immutable `SpeechEngine` across `LocalUser` and `SystemAudio`,
/// alternating fairly between pending sources, superseding stale windows
/// per source, and exposing immediate cooperative cancellation and explicit `unload()`.
pub struct SingleModelWorker {
    engine: Arc<dyn SpeechEngine>,
    shared: Arc<(Mutex<QueueState>, Condvar)>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl SingleModelWorker {
    pub fn new(engine: Arc<dyn SpeechEngine>) -> Self {
        let shared = Arc::new((
            Mutex::new(QueueState {
                local: SourceQueue::default(),
                remote: SourceQueue::default(),
                active: None,
                last_served: SttSource::SystemAudio,
                unload_requested: false,
                shutdown: false,
                completed_local: 0,
                completed_remote: 0,
                cancelled_count: 0,
            }),
            Condvar::new(),
        ));

        let worker_engine = Arc::clone(&engine);
        let worker_shared = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("freely-stt-worker".to_string())
            .spawn(move || Self::worker_loop(worker_engine, worker_shared))
            .expect("spawn freely-stt-worker");

        Self {
            engine,
            shared,
            thread: Mutex::new(Some(handle)),
        }
    }

    pub fn engine(&self) -> &Arc<dyn SpeechEngine> {
        &self.engine
    }

    pub fn stats(&self) -> WorkerStats {
        let state = self.shared.0.lock();
        WorkerStats {
            completed_local: state.completed_local,
            completed_remote: state.completed_remote,
            cancelled_count: state.cancelled_count,
        }
    }

    /// Submit a transcription window for `source`. Any unstarted pending job for the
    /// same source is superseded immediately and receives `Err(SttError::Cancelled)`.
    pub fn submit(&self, source: SttSource, epoch: u64, samples: Vec<f32>) -> WorkerRequestHandle {
        self.submit_shared(source, epoch, Arc::new(samples))
    }

    /// Release the worker's reference before returning the result so the caller can
    /// reuse the window's allocation.
    pub fn submit_shared(
        &self,
        source: SttSource,
        epoch: u64,
        samples: Arc<Vec<f32>>,
    ) -> WorkerRequestHandle {
        self.submit_shared_with_intent(source, epoch, samples, SpeechDecodeIntent::Final)
    }

    pub fn submit_shared_with_intent(
        &self,
        source: SttSource,
        epoch: u64,
        samples: Arc<Vec<f32>>,
        intent: SpeechDecodeIntent,
    ) -> WorkerRequestHandle {
        let (tx, rx) = bounded(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let job = QueuedJob {
            epoch,
            samples,
            intent,
            cancel: Arc::clone(&cancel),
            reply: tx,
        };

        let (lock, cv) = &*self.shared;
        {
            let mut state = lock.lock();
            let blocked = state.shutdown || state.unload_requested;
            let queue = state.source(source);
            if blocked || epoch < queue.epoch || (epoch == queue.epoch && queue.retired) {
                state.cancel_pending(job);
                return WorkerRequestHandle {
                    receiver: rx,
                    cancel,
                };
            }
            if epoch > queue.epoch {
                queue.epoch = epoch;
                queue.retired = false;
                state.cancel_source(source);
            }
            let pending = &mut state.source(source).pending;
            let preserve_final = intent == SpeechDecodeIntent::Partial
                && pending
                    .as_ref()
                    .is_some_and(|previous| previous.intent == SpeechDecodeIntent::Final);
            if preserve_final {
                state.cancel_pending(job);
            } else if let Some(previous) = pending.replace(job) {
                state.cancel_pending(previous);
            }
            cv.notify_one();
        }

        WorkerRequestHandle {
            receiver: rx,
            cancel,
        }
    }

    pub fn cancel_source(&self, source: SttSource) {
        self.shared.0.lock().cancel_source(source);
    }

    /// Stops this source generation and rejects any late submissions from it.
    pub fn retire_source(&self, source: SttSource, epoch: u64) {
        let mut state = self.shared.0.lock();
        let queue = state.source(source);
        if epoch >= queue.epoch {
            queue.epoch = epoch;
            queue.retired = true;
            state.cancel_source(source);
        }
    }

    pub fn cancel_all(&self) {
        self.shared.0.lock().cancel_all();
    }

    /// Cancels all pending/active jobs and unloads the underlying model synchronously once idle.
    pub fn unload_sync(&self) {
        let (lock, cv) = &*self.shared;
        let mut state = lock.lock();
        if state.shutdown {
            drop(state);
            self.shutdown();
            return;
        }
        state.cancel_all();
        state.unload_requested = true;
        cv.notify_one();
        while state.unload_requested {
            cv.wait(&mut state);
        }
    }

    pub fn shutdown(&self) {
        let (lock, cv) = &*self.shared;
        {
            let mut state = lock.lock();
            state.shutdown = true;
            state.cancel_all();
            cv.notify_all();
        }
        let mut thread = self.thread.lock();
        if let Some(handle) = thread.take() {
            let _ = handle.join();
        }
    }

    fn worker_loop(engine: Arc<dyn SpeechEngine>, shared: Arc<(Mutex<QueueState>, Condvar)>) {
        let (lock, cv) = &*shared;
        loop {
            let (source, job) = {
                let mut state = lock.lock();
                loop {
                    if state.shutdown || state.unload_requested {
                        engine.unload();
                        state.unload_requested = false;
                        cv.notify_all();
                    }
                    if state.shutdown {
                        return;
                    }
                    // Finish waiting utterances first, alternating sources within a priority.
                    let pick = match (
                        state.local.pending.as_ref().map(|job| job.intent),
                        state.remote.pending.as_ref().map(|job| job.intent),
                    ) {
                        (Some(SpeechDecodeIntent::Final), Some(SpeechDecodeIntent::Partial)) => {
                            Some(SttSource::LocalUser)
                        }
                        (Some(SpeechDecodeIntent::Partial), Some(SpeechDecodeIntent::Final)) => {
                            Some(SttSource::SystemAudio)
                        }
                        (Some(_), Some(_)) => {
                            if state.last_served == SttSource::LocalUser {
                                Some(SttSource::SystemAudio)
                            } else {
                                Some(SttSource::LocalUser)
                            }
                        }
                        (Some(_), None) => Some(SttSource::LocalUser),
                        (None, Some(_)) => Some(SttSource::SystemAudio),
                        (None, None) => None,
                    };
                    if let Some(src) = pick {
                        let job = state.source(src).pending.take().unwrap();
                        state.last_served = src;
                        state.active = Some(ActiveJob {
                            source: src,
                            cancel: Arc::clone(&job.cancel),
                        });
                        break (src, job);
                    }
                    cv.wait(&mut state);
                }
            };

            let result = if job.cancel.load(Ordering::Acquire) {
                Err(SttError::Cancelled)
            } else {
                match engine.ensure_loaded_with_cancel(&job.cancel) {
                    Ok(()) if !job.cancel.load(Ordering::Acquire) => {
                        engine.transcribe_with_intent(&job.samples, &job.cancel, job.intent)
                    }
                    Ok(()) => Err(SttError::Cancelled),
                    Err(e) => Err(e),
                }
            };

            drop(job.samples);
            let mut state = lock.lock();
            state.active = None;
            let result =
                if job.cancel.load(Ordering::Acquire) || state.source(source).epoch != job.epoch {
                    Err(SttError::Cancelled)
                } else {
                    result
                };
            if matches!(result, Err(SttError::Cancelled)) {
                state.cancelled_count += 1;
            } else if result.is_ok() {
                match source {
                    SttSource::LocalUser => state.completed_local += 1,
                    SttSource::SystemAudio => state.completed_remote += 1,
                }
            }
            let _ = job.reply.try_send(result);
        }
    }
}

impl Drop for SingleModelWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}
