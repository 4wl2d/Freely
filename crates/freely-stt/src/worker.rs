//! One local engine serves both sources. Scheduling lives in `queue`; the
//! thread below owns decode and unload calls for the lifetime of the worker.

mod queue;

use self::queue::{Phase, QueueState, QueuedJob};
use crate::{SpeechDecodeIntent, SpeechEngine, SpeechHypothesis, SttError, SttSource};
use crossbeam_channel::{bounded, Receiver, RecvTimeoutError};
use parking_lot::{Condvar, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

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
        self.receiver
            .recv()
            .unwrap_or(Err(SttError::WorkerDisconnected))
    }

    /// Forward cooperative cancellation while keeping ownership of the samples
    /// until the worker acknowledges that it has finished with them.
    pub fn recv_with_cancel(self, cancel: &AtomicBool) -> Result<SpeechHypothesis, SttError> {
        loop {
            let result = self.receiver.recv_timeout(Duration::from_millis(5));
            if cancel.load(Ordering::Acquire) {
                if matches!(result, Err(RecvTimeoutError::Timeout)) {
                    self.cancel();
                    let _ = self.recv();
                }
                return Err(SttError::Cancelled);
            }
            match result {
                Ok(hypothesis) => return hypothesis,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return Err(SttError::WorkerDisconnected),
            }
        }
    }
}

/// Sources share the model, but each has its own epoch and cancellation fence.
/// Unloading permits later reuse. Shutdown closes admission permanently.
pub struct SingleModelWorker {
    engine: Arc<dyn SpeechEngine>,
    shared: Arc<WorkerQueue>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Default)]
struct WorkerQueue {
    state: Mutex<QueueState>,
    changed: Condvar,
}

impl SingleModelWorker {
    /// Construct a worker for fixtures that require an available native thread.
    ///
    /// # Panics
    /// Panics if the operating system refuses the thread. Desktop session
    /// startup uses [`Self::try_new`] to report this failure to the caller.
    pub fn new(engine: Arc<dyn SpeechEngine>) -> Self {
        Self::try_new(engine).expect("spawn freely-stt-worker")
    }

    /// Start the serialized worker before bringing up the capture sources.
    pub fn try_new(engine: Arc<dyn SpeechEngine>) -> Result<Self, SttError> {
        let shared = Arc::new(WorkerQueue::default());
        let worker = WorkerThread {
            engine: engine.clone(),
            shared: shared.clone(),
        };
        let handle = thread::Builder::new()
            .name("freely-stt-worker".to_string())
            .spawn(move || worker.run())?;

        Ok(Self {
            engine,
            shared,
            thread: Mutex::new(Some(handle)),
        })
    }

    pub fn engine(&self) -> &Arc<dyn SpeechEngine> {
        &self.engine
    }

    pub fn stats(&self) -> WorkerStats {
        self.shared.state.lock().stats
    }

    /// Submit a final transcription window for this source. An unstarted
    /// pending job for the same epoch is superseded immediately.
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

        self.shared.state.lock().enqueue(source, job);
        self.shared.changed.notify_one();
        WorkerRequestHandle {
            receiver: rx,
            cancel,
        }
    }

    pub fn cancel_source(&self, source: SttSource) {
        self.shared.state.lock().cancel_source(source);
    }

    /// Stops this source generation and rejects any late submissions from it.
    pub fn retire_source(&self, source: SttSource, epoch: u64) {
        self.shared.state.lock().retire(source, epoch);
    }

    pub fn cancel_all(&self) {
        self.shared.state.lock().cancel_all();
    }

    /// Cancels all pending/active jobs and unloads the underlying model synchronously once idle.
    pub fn unload_sync(&self) {
        let mut state = self.shared.state.lock();
        if state.phase == Phase::Running {
            state.cancel_all();
            state.phase = Phase::Unloading;
            self.shared.changed.notify_all();
        }
        while state.phase == Phase::Unloading {
            self.shared.changed.wait(&mut state);
        }
        if state.phase == Phase::Shutdown {
            drop(state);
            self.shutdown();
        }
    }

    pub fn shutdown(&self) {
        {
            let mut state = self.shared.state.lock();
            state.phase = Phase::Shutdown;
            state.cancel_all();
            self.shared.changed.notify_all();
        }
        // Keep concurrent shutdowns waiting until the thread has joined.
        let mut thread = self.thread.lock();
        if let Some(handle) = thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for SingleModelWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct WorkerThread {
    engine: Arc<dyn SpeechEngine>,
    shared: Arc<WorkerQueue>,
}

impl WorkerThread {
    fn run(self) {
        let mut state = self.shared.state.lock();
        loop {
            match state.phase {
                Phase::Running => {
                    if let Some((source, job)) = state.take_next() {
                        drop(state);
                        let result = job.decode(self.engine.as_ref());
                        state = self.shared.state.lock();
                        state.finish(source, job, result);
                    } else {
                        self.shared.changed.wait(&mut state);
                    }
                }
                Phase::Shutdown | Phase::Unloading => {
                    // Native unload can block on process teardown. Keep admission
                    // closed, but let callers observe the phase and cancel work.
                    drop(state);
                    self.engine.unload();
                    state = self.shared.state.lock();
                    if state.phase == Phase::Shutdown {
                        return;
                    }
                    state.phase = Phase::Running;
                    self.shared.changed.notify_all();
                }
                Phase::Disconnected => return,
            }
        }
    }
}

impl Drop for WorkerThread {
    fn drop(&mut self) {
        if thread::panicking() {
            // If a backend unwinds, no other thread can consume these requests
            // or acknowledge an unload. Wake every waiter and reject new work.
            self.shared.state.lock().disconnect();
            self.shared.changed.notify_all();
        }
    }
}
