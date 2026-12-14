use crate::{LlmError, LlmEvent, LlmEventStream, UploadAdmission, XaiError};
use parking_lot::Mutex;
use std::{collections::HashMap, future::Future, sync::Arc};
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
};
use uuid::Uuid;

const MAX_RUNNING: usize = 2;
const STREAM_CAPACITY: usize = 256;

#[derive(Clone, Default)]
pub(crate) struct RequestJobs(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    epoch: u64,
    jobs: HashMap<Uuid, Job>,
    teardown: Option<watch::Receiver<bool>>,
}

struct Job {
    cancel: watch::Sender<bool>,
    handle: JoinHandle<()>,
}

struct Registration {
    jobs: RequestJobs,
    id: Uuid,
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.jobs.0.lock().jobs.remove(&self.id);
    }
}

impl RequestJobs {
    pub(crate) fn admission_epoch(&self) -> Result<u64, LlmError> {
        let state = self.0.lock();
        state.check_capacity()?;
        Ok(state.epoch)
    }

    pub(crate) fn spawn<F, Run>(&self, epoch: u64, run: F) -> Result<LlmEventStream, LlmError>
    where
        F: FnOnce(RequestOutput) -> Run + Send + 'static,
        Run: Future<Output = Result<(), LlmError>> + Send,
    {
        self.spawn_with_failure(epoch, run, RequestOutput::report_failure)
    }

    pub(crate) fn spawn_with_failure<F, Run, Report>(
        &self,
        epoch: u64,
        run: F,
        report: Report,
    ) -> Result<LlmEventStream, LlmError>
    where
        F: FnOnce(RequestOutput) -> Run + Send + 'static,
        Run: Future<Output = Result<(), LlmError>> + Send,
        Report: FnOnce(&RequestOutput, LlmError) + Send + 'static,
    {
        let mut state = self.0.lock();
        if state.epoch != epoch {
            return Err(LlmError::Cancelled);
        }
        state.check_capacity()?;

        let id = Uuid::new_v4();
        let (cancel, cancellation) = watch::channel(false);
        let (tx, rx) = mpsc::channel(STREAM_CAPACITY + 1);
        let output = RequestOutput { tx, cancellation };
        let registration = Registration {
            jobs: self.clone(),
            id,
        };
        let handle = tokio::spawn(async move {
            let _registration = registration;
            let result = run(output.clone()).await;
            if let Err(error) = result {
                report(&output, error);
            }
        });
        // The same lock guards admission and removal, including jobs which return immediately.
        state.jobs.insert(id, Job { cancel, handle });
        Ok(rx)
    }

    pub(crate) async fn cancel_all(&self) {
        let mut completion = {
            let mut state = self.0.lock();
            if let Some(completion) = &state.teardown {
                completion.clone()
            } else {
                state.epoch = state.epoch.wrapping_add(1);
                if state.jobs.is_empty() {
                    return;
                }
                let jobs = std::mem::take(&mut state.jobs);
                for job in jobs.values() {
                    job.cancel.send_replace(true);
                }
                let (done, completion) = watch::channel(false);
                state.teardown = Some(completion.clone());
                let jobs_state = self.clone();
                // Cleanup retains ownership even if a caller drops the cancel_all future.
                tokio::spawn(async move {
                    for job in jobs.into_values() {
                        let _ = job.handle.await;
                    }
                    jobs_state.0.lock().teardown = None;
                    done.send_replace(true);
                });
                completion
            }
        };
        let _ = completion.wait_for(|done| *done).await;
    }
}

impl State {
    fn check_capacity(&self) -> Result<(), LlmError> {
        if self.teardown.is_some() {
            return Err(LlmError::Cancelled);
        }
        if self.jobs.len() >= MAX_RUNNING {
            return Err(XaiError::LocalRateLimited.into());
        }
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct RequestOutput {
    tx: mpsc::Sender<Result<LlmEvent, LlmError>>,
    cancellation: watch::Receiver<bool>,
}

impl RequestOutput {
    /// Text adapters share one deadline for credential lookup, connection and
    /// delivery. Prefer cancellation if the network becomes ready at the same time.
    pub(crate) async fn run_http(
        &self,
        detailed: bool,
        timed_out: LlmError,
        request: impl Future<Output = Result<(), LlmError>>,
    ) -> Result<(), LlmError> {
        let deadline = std::time::Duration::from_secs(if detailed { 120 } else { 60 });
        tokio::select! {
            biased;
            _ = self.cancelled() => Err(LlmError::Cancelled),
            outcome = tokio::time::timeout(deadline, request) => outcome.unwrap_or(Err(timed_out)),
        }
    }

    /// A transport can poll the body independently, even after receiving an
    /// early reply. The body must neither keep the event queue open nor outlive
    /// this job's right to upload.
    pub(crate) fn guard_upload(&self, admission: UploadAdmission) -> UploadAdmission {
        let events = self.tx.downgrade();
        let cancellation = self.cancellation.clone();
        Arc::new(move || {
            admission()
                && !*cancellation.borrow()
                && events.upgrade().is_some_and(|sender| !sender.is_closed())
        })
    }

    pub(crate) fn report_failure(&self, error: LlmError) {
        // One slot is reserved for a terminal error, including overflow.
        let _ = self.tx.try_send(Err(error));
    }

    pub(crate) fn check_cancelled(&self) -> Result<(), LlmError> {
        if *self.cancellation.borrow() || self.tx.is_closed() {
            return Err(LlmError::Cancelled);
        }
        Ok(())
    }

    pub(crate) async fn cancelled(&self) {
        let mut cancellation = self.cancellation.clone();
        tokio::select! {
            _ = cancellation.wait_for(|cancelled| *cancelled) => (),
            _ = self.tx.closed() => (),
        }
    }

    pub(crate) fn emit(&self, event: LlmEvent) -> Result<(), LlmError> {
        self.check_cancelled()?;
        if self.tx.capacity() <= 1 {
            return Err(XaiError::OutputBufferOverflow.into());
        }
        self.tx.try_send(Ok(event)).map_err(|error| match error {
            mpsc::error::TrySendError::Full(_) => XaiError::OutputBufferOverflow.into(),
            mpsc::error::TrySendError::Closed(_) => LlmError::Cancelled,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::oneshot;

    #[tokio::test]
    async fn detached_upload_cannot_continue_after_its_request_finishes() {
        let jobs = RequestJobs::default();
        let (send, retained) = oneshot::channel();
        let mut events = jobs
            .spawn(jobs.admission_epoch().unwrap(), move |output| async move {
                let permit = output.guard_upload(Arc::new(|| true));
                assert!(permit());
                assert!(send.send(permit).is_ok());
                output.emit(LlmEvent::Completed)
            })
            .unwrap();

        let permit = retained.await.unwrap();
        assert_eq!(events.recv().await, Some(Ok(LlmEvent::Completed)));
        jobs.cancel_all().await;
        assert!(!permit());
        assert_eq!(
            events.try_recv(),
            Err(mpsc::error::TryRecvError::Disconnected)
        );
    }

    #[tokio::test]
    async fn closing_the_event_consumer_stops_uploads_even_before_the_job_unwinds() {
        let jobs = RequestJobs::default();
        let (send, retained) = oneshot::channel();
        let (release, released) = oneshot::channel();
        let events = jobs
            .spawn(jobs.admission_epoch().unwrap(), move |output| async move {
                let permit = output.guard_upload(Arc::new(|| true));
                assert!(send.send(permit).is_ok());
                released.await.unwrap();
                output.check_cancelled()
            })
            .unwrap();
        let permit = retained.await.unwrap();
        assert!(permit());
        drop(events);
        assert!(!permit());
        release.send(()).unwrap();
        jobs.cancel_all().await;
    }
}
