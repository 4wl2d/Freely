//! Admission and scheduling under one lock. Only one window waits per source.
//! A pending final survives later partials from the same epoch, and the two
//! sources alternate whenever their pending jobs have equal priority.

use super::WorkerStats;
use crate::{SpeechDecodeIntent, SpeechEngine, SpeechHypothesis, SttError, SttSource};
use crossbeam_channel::Sender;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    Running,
    Unloading,
    Shutdown,
    Disconnected,
}

pub(super) struct QueuedJob {
    pub(super) epoch: u64,
    pub(super) samples: Arc<Vec<f32>>,
    pub(super) intent: SpeechDecodeIntent,
    pub(super) cancel: Arc<AtomicBool>,
    pub(super) reply: Sender<Result<SpeechHypothesis, SttError>>,
}

impl QueuedJob {
    pub(super) fn decode(&self, engine: &dyn SpeechEngine) -> Result<SpeechHypothesis, SttError> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(SttError::Cancelled);
        }
        engine.ensure_loaded_with_cancel(&self.cancel)?;
        if self.cancel.load(Ordering::Acquire) {
            return Err(SttError::Cancelled);
        }
        engine.transcribe_with_intent(&self.samples, &self.cancel, self.intent)
    }

    fn complete(self, result: Result<SpeechHypothesis, SttError>) {
        // The source can reclaim the same window allocation as soon as it wakes up.
        drop(self.samples);
        let _ = self.reply.try_send(result);
    }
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

pub(super) struct QueueState {
    local: SourceQueue,
    remote: SourceQueue,
    active: Option<ActiveJob>,
    last_served: SttSource,
    pub(super) phase: Phase,
    pub(super) stats: WorkerStats,
}

impl Default for QueueState {
    fn default() -> Self {
        Self {
            local: SourceQueue::default(),
            remote: SourceQueue::default(),
            active: None,
            last_served: SttSource::SystemAudio,
            phase: Phase::Running,
            stats: WorkerStats::default(),
        }
    }
}

impl QueueState {
    fn source(&mut self, source: SttSource) -> &mut SourceQueue {
        match source {
            SttSource::LocalUser => &mut self.local,
            SttSource::SystemAudio => &mut self.remote,
        }
    }

    pub(super) fn cancel_source(&mut self, source: SttSource) {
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
        job.complete(Err(SttError::Cancelled));
        self.stats.cancelled_count += 1;
    }

    pub(super) fn cancel_all(&mut self) {
        self.cancel_source(SttSource::LocalUser);
        self.cancel_source(SttSource::SystemAudio);
    }

    pub(super) fn retire(&mut self, source: SttSource, epoch: u64) {
        let queue = self.source(source);
        if epoch >= queue.epoch {
            queue.epoch = epoch;
            queue.retired = true;
            self.cancel_source(source);
        }
    }

    pub(super) fn enqueue(&mut self, source: SttSource, job: QueuedJob) {
        match self.phase {
            Phase::Disconnected => return job.complete(Err(SttError::WorkerDisconnected)),
            Phase::Unloading | Phase::Shutdown => return self.cancel_pending(job),
            Phase::Running => {}
        }
        let queue = self.source(source);
        if job.epoch < queue.epoch || (job.epoch == queue.epoch && queue.retired) {
            return self.cancel_pending(job);
        }
        if job.epoch > queue.epoch {
            queue.epoch = job.epoch;
            queue.retired = false;
            self.cancel_source(source);
        }
        let pending = &mut self.source(source).pending;
        let preserve_final = job.intent == SpeechDecodeIntent::Partial
            && pending.as_ref().is_some_and(|prior| {
                prior.intent == SpeechDecodeIntent::Final && !prior.cancel.load(Ordering::Acquire)
            });
        if preserve_final {
            self.cancel_pending(job);
        } else if let Some(previous) = pending.replace(job) {
            self.cancel_pending(previous);
        }
    }

    pub(super) fn take_next(&mut self) -> Option<(SttSource, QueuedJob)> {
        use SpeechDecodeIntent::{Final, Partial};
        let source = match (
            self.local.pending.as_ref().map(|job| job.intent),
            self.remote.pending.as_ref().map(|job| job.intent),
        ) {
            (Some(Final), Some(Partial)) | (Some(_), None) => SttSource::LocalUser,
            (Some(Partial), Some(Final)) | (None, Some(_)) => SttSource::SystemAudio,
            (Some(_), Some(_)) => match self.last_served {
                SttSource::LocalUser => SttSource::SystemAudio,
                SttSource::SystemAudio => SttSource::LocalUser,
            },
            (None, None) => return None,
        };
        let job = self.source(source).pending.take()?;
        self.last_served = source;
        self.active = Some(ActiveJob {
            source,
            cancel: Arc::clone(&job.cancel),
        });
        Some((source, job))
    }

    pub(super) fn finish(
        &mut self,
        source: SttSource,
        job: QueuedJob,
        mut result: Result<SpeechHypothesis, SttError>,
    ) {
        self.active = None;
        // Publication and retirement serialize on the same queue lock.
        if job.cancel.load(Ordering::Acquire) || self.source(source).epoch != job.epoch {
            result = Err(SttError::Cancelled);
        }
        match result {
            Err(SttError::Cancelled) => self.stats.cancelled_count += 1,
            Ok(_) => match source {
                SttSource::LocalUser => self.stats.completed_local += 1,
                SttSource::SystemAudio => self.stats.completed_remote += 1,
            },
            _ => {}
        }
        job.complete(result);
    }

    pub(super) fn disconnect(&mut self) {
        self.phase = Phase::Disconnected;
        self.active = None;
        for queue in [&mut self.local, &mut self.remote] {
            if let Some(job) = queue.pending.take() {
                job.complete(Err(SttError::WorkerDisconnected));
            }
        }
    }
}
