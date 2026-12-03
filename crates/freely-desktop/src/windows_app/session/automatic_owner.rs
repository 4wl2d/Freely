//! Owns automatic picker grants, credits, and WGC workers in the panel process.

use super::automatic_wire::{
    AutomaticDemand, AutomaticFrame, AutomaticGrant, AutomaticResult, WireCredit,
};
use super::process::SessionProcess;
use super::revocation::RevocationEvent;
use anyhow::{ensure, Result};
use freely_app::CapturedVisualFrame;
use freely_core::{GenerationId, VisualSnapshotId};
use freely_desktop::scene_trace::clock_ns;
use freely_desktop::windows_screen_context::{
    automatic::AutomaticCaptureRequest, ReviewedAutomaticScope, ScreenContextError,
};
use freely_llm::ImageAdmission;
use freely_platform_win::screen_capture::{ScreenCaptureError, ScreenSourceClosedSubscription};
use parking_lot::Mutex;
use std::collections::HashSet;
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot, watch, Mutex as AsyncMutex};
use tokio::task::JoinHandle;
use tokio::time::{timeout_at, Instant};
use uuid::Uuid;

const MAX_PENDING_STOPS: usize = 64;
const MAX_REQUEST_NS: u64 = 3_000_000_000;

struct Grant {
    session: Uuid,
    scope: ReviewedAutomaticScope,
    expires_at: u64,
    revoke: Arc<RevocationEvent>,
    end: watch::Sender<Option<Instant>>,
    _closed: ScreenSourceClosedSubscription,
}

impl Grant {
    fn id(&self) -> VisualSnapshotId {
        self.scope.id()
    }

    fn is_available(&self) -> bool {
        !self.revoke.is_signalled() && self.scope.is_available()
    }

    fn review_is_current(&self) -> bool {
        self.is_available() && clock_ns().is_some_and(|now| now < self.expires_at)
    }

    fn revoke(&self) {
        signal_or_end(&self.revoke, &self.end);
    }

    fn on_source_failure(&self, error: &ScreenContextError) {
        if matches!(
            error,
            ScreenContextError::Native(
                ScreenCaptureError::SourceUnavailable
                    | ScreenCaptureError::SourceResized
                    | ScreenCaptureError::InvalidCrop
                    | ScreenCaptureError::AccessDenied
            )
        ) {
            self.revoke();
        }
    }
}

struct Credit {
    serial: u64,
    stop: RevocationEvent,
    abort: RevocationEvent,
}

impl Credit {
    fn new(serial: u64) -> Result<Self> {
        Ok(Self {
            serial,
            stop: RevocationEvent::new()?,
            abort: RevocationEvent::new()?,
        })
    }

    fn duplicate(&self, process: &SessionProcess) -> Result<WireCredit> {
        Ok(WireCredit {
            serial: self.serial,
            stop: self.stop.duplicate_for_child(process)?,
            abort: self.abort.duplicate_signal_only_for_child(process)?,
        })
    }

    fn admitted(&self) -> bool {
        !self.stop.is_signalled() && !self.abort.is_signalled()
    }
}

struct Active {
    grant: Arc<Grant>,
    ready: Option<Arc<Credit>>,
    uploading: Option<(GenerationId, Arc<Credit>)>,
    stopped: PendingStops,
    receipt: Option<oneshot::Sender<bool>>,
    issued: bool,
    accepted: bool,
}

#[derive(Default)]
struct State {
    active: Option<Active>,
    worker: Option<Arc<Worker>>,
}

struct Worker {
    grant: Arc<Grant>,
    request: AutomaticCaptureRequest,
    credit: Arc<Credit>,
    join: AsyncMutex<Join>,
}

enum Join {
    Registering,
    Running(JoinHandle<()>),
    Finished(bool),
}

impl Worker {
    async fn join(&self) -> Result<()> {
        confirm_join(&self.join).await
    }
}

async fn confirm_join(join: &AsyncMutex<Join>) -> Result<()> {
    let mut join = join.lock().await;
    let confirmed = match &mut *join {
        Join::Running(task) => {
            // Poll by reference so an external timeout leaves the exact
            // worker owned and joinable by a later drain.
            let confirmed = task.await.is_ok();
            *join = Join::Finished(confirmed);
            confirmed
        }
        Join::Finished(confirmed) => *confirmed,
        Join::Registering => false,
    };
    ensure!(
        confirmed,
        "The automatic screen worker exit was not confirmed."
    );
    Ok(())
}

#[derive(Default)]
struct PendingStops(HashSet<GenerationId>);

impl PendingStops {
    fn remember(&mut self, generation: GenerationId) -> bool {
        if self.0.contains(&generation) {
            return true;
        }
        if self.0.len() == MAX_PENDING_STOPS {
            return false;
        }
        self.0.insert(generation);
        true
    }

    fn consume(&mut self, generation: GenerationId) -> bool {
        self.0.remove(&generation)
    }
}

pub(super) struct OwnerAutoResult {
    request: AutomaticCaptureRequest,
    frame: Option<(u64, CapturedVisualFrame)>,
}

#[derive(Default)]
pub(super) struct AutoOwner(Mutex<State>);

impl Drop for AutoOwner {
    fn drop(&mut self) {
        retire_active(self.0.get_mut());
    }
}

impl AutoOwner {
    pub(super) fn is_active(&self) -> bool {
        self.0
            .lock()
            .active
            .as_ref()
            .is_some_and(|active| active.accepted && active.grant.is_available())
    }

    pub(super) fn prepare(
        &self,
        scope: ReviewedAutomaticScope,
        session: Uuid,
        end: &watch::Sender<Option<Instant>>,
    ) -> std::result::Result<(VisualSnapshotId, oneshot::Receiver<bool>), ScreenContextError> {
        let now = clock_ns().ok_or(ScreenContextError::Stale)?;
        let remaining = scope.review_remaining().ok_or(ScreenContextError::Stale)?;
        let ttl = u64::try_from(remaining.as_nanos()).map_err(|_| ScreenContextError::Stale)?;
        let expires_at = now.checked_add(ttl).ok_or(ScreenContextError::Stale)?;
        if session.is_nil() || !scope.is_available() || end.borrow().is_some() {
            return Err(ScreenContextError::Stale);
        }
        let revoke = Arc::new(RevocationEvent::new().map_err(|_| ScreenContextError::Stale)?);
        let closed = scope.subscribe_closed({
            let revoke = Arc::clone(&revoke);
            let end = end.clone();
            move || signal_or_end(&revoke, &end)
        })?;
        let grant = Arc::new(Grant {
            session,
            scope,
            expires_at,
            revoke,
            end: end.clone(),
            _closed: closed,
        });
        let id = grant.id();
        let ready = Credit::new(1).map_err(|_| ScreenContextError::Stale)?;
        let (receipt, received) = oneshot::channel();
        let mut state = self.0.lock();
        if state.active.is_some() || state.worker.is_some() || !grant.review_is_current() {
            return Err(ScreenContextError::Stale);
        }
        state.active = Some(Active {
            grant,
            ready: Some(Arc::new(ready)),
            uploading: None,
            stopped: PendingStops::default(),
            receipt: Some(receipt),
            issued: false,
            accepted: false,
        });
        Ok((id, received))
    }

    pub(super) fn duplicate_grant(
        &self,
        id: VisualSnapshotId,
        process: &SessionProcess,
    ) -> Result<Option<AutomaticGrant>> {
        let mut state = self.0.lock();
        let Some(active) = state
            .active
            .as_mut()
            .filter(|active| active.grant.id() == id)
        else {
            return Ok(None);
        };
        if active.issued {
            return Ok(None);
        }
        if !active.grant.review_is_current() {
            retire_active(&mut state);
            return Ok(None);
        }
        let grant = &active.grant;
        let source = VisualSnapshotId::from_uuid(grant.scope.selection().source_id.parse()?);
        let extent = grant.scope.extent();
        let credit = active.ready.as_ref().expect("initial credit is unissued");
        let wire = AutomaticGrant {
            session: grant.session,
            grant: id,
            source,
            crop: grant.scope.selection().display_crop,
            extent: [extent.width, extent.height],
            recipient: grant.scope.recipient().clone(),
            expires_at: grant.expires_at,
            revoke: grant.revoke.duplicate_for_child(process)?,
            credit: credit.duplicate(process)?,
        };
        active.issued = true;
        Ok(Some(wire))
    }

    pub(super) fn accept_receipt(&self, id: VisualSnapshotId, accepted: bool) {
        let mut state = self.0.lock();
        let Some(active) = state
            .active
            .as_mut()
            .filter(|active| active.grant.id() == id)
        else {
            return;
        };
        if active.receipt.is_none() {
            return;
        }
        if !active.issued || !accepted || !active.grant.review_is_current() {
            retire_active(&mut state);
            return;
        }
        if let Some(receipt) = active.receipt.take() {
            active.accepted = receipt.send(true).is_ok();
            if !active.accepted {
                retire_active(&mut state);
            }
        }
    }

    pub(super) fn stop(&self, generation: GenerationId) {
        let mut state = self.0.lock();
        let worker = state.worker.clone();
        let Some(active) = state.active.as_mut() else {
            return;
        };
        let end = &active.grant.end;
        if let Some(worker) = worker.filter(|worker| {
            Arc::ptr_eq(&worker.grant, &active.grant)
                && worker.request.identity.generation_id == generation
        }) {
            signal_or_end(&worker.credit.stop, end);
        } else if let Some((_, credit)) = active
            .uploading
            .as_ref()
            .filter(|(uploading, _)| *uploading == generation)
        {
            signal_or_end(&credit.stop, end);
        } else if !active.stopped.remember(generation) {
            // The child could still send a demand for any unknown Stop.
            // Revoke the grant rather than forgetting a cancellation.
            retire_active(&mut state);
        }
    }

    pub(super) fn revoke(&self) {
        retire_active(&mut self.0.lock());
    }

    pub(super) fn accept_request(
        &self,
        request: AutomaticDemand,
        completions: mpsc::Sender<OwnerAutoResult>,
    ) -> Result<()> {
        let request = request.0;
        let mut state = self.0.lock();
        if state.worker.is_some() {
            return Ok(());
        }
        let Some(active) = state.active.as_mut().filter(|active| {
            active.accepted && active.grant.id() == request.grant && active.grant.is_available()
        }) else {
            return Ok(());
        };
        let Some(credit) = active
            .ready
            .take_if(|credit| credit.serial == request.credit)
        else {
            return Ok(());
        };
        if let Some((_, uploading)) = active.uploading.take() {
            signal_or_end(&uploading.stop, &active.grant.end);
        }
        if active.stopped.consume(request.identity.generation_id) {
            signal_or_end(&credit.stop, &active.grant.end);
        }
        let worker = Arc::new(Worker {
            request,
            grant: Arc::clone(&active.grant),
            credit,
            join: AsyncMutex::new(Join::Registering),
        });
        // Admission and Stop use this lock. Publish the exact worker before
        // spawning so Stop cannot miss an about-to-start native capture.
        state.worker = Some(Arc::clone(&worker));
        let mut join = worker.join.try_lock().expect("new worker has no joiner");
        let task = tokio::spawn(produce(Arc::clone(&worker), completions));
        *join = Join::Running(task);
        Ok(())
    }

    pub(super) async fn encode_completed(
        &self,
        output: OwnerAutoResult,
        process: &SessionProcess,
    ) -> Result<Option<(AutomaticResult, Option<Vec<u8>>)>> {
        let worker = {
            let state = self.0.lock();
            state
                .worker
                .as_ref()
                .filter(|worker| worker.request == output.request)
                .cloned()
        };
        let Some(worker) = worker else {
            return Ok(None);
        };
        worker.join().await?;
        let mut state = self.0.lock();
        if !remove_worker(&mut state, &worker) {
            return Ok(None);
        }
        let Some(active) = state.active.as_mut().filter(|active| {
            Arc::ptr_eq(&active.grant, &worker.grant) && active.grant.is_available()
        }) else {
            return Ok(None);
        };
        let serial = worker
            .credit
            .serial
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("Automatic screen credit serial exhausted."))?;
        let next = Arc::new(Credit::new(serial)?);
        let next_wire = next.duplicate(process)?;
        active.ready = Some(next);
        let (frame, bytes) = if let Some((captured_at, frame)) = output
            .frame
            .filter(|_| worker.credit.admitted() && request_is_current(output.request))
        {
            active.uploading = Some((
                output.request.identity.generation_id,
                Arc::clone(&worker.credit),
            ));
            (
                Some(AutomaticFrame {
                    captured_at,
                    image_bytes: frame.png.len(),
                    width: u32::try_from(frame.width)?,
                    height: u32::try_from(frame.height)?,
                }),
                Some(frame.png),
            )
        } else {
            (None, None)
        };
        Ok(Some((
            AutomaticResult {
                request: AutomaticDemand(output.request),
                frame,
                next: Some(next_wire),
            },
            bytes,
        )))
    }

    pub(super) async fn drain(&self, deadline: Instant) -> Result<bool> {
        let worker = {
            let mut state = self.0.lock();
            retire_active(&mut state);
            state.worker.clone()
        };
        let Some(worker) = worker else {
            return Ok(true);
        };
        let on_time = drain_until_confirmed(&worker.join, deadline).await?;
        remove_worker(&mut self.0.lock(), &worker);
        Ok(on_time)
    }
}

async fn drain_until_confirmed(join: &AsyncMutex<Join>, deadline: Instant) -> Result<bool> {
    match timeout_at(deadline, confirm_join(join)).await {
        Ok(result) => {
            result?;
            Ok(Instant::now() <= deadline)
        }
        Err(_) => {
            // Keep the exact native producer owned while reporting a late
            // End. Cancellation of this timed wait did not detach its task.
            confirm_join(join).await?;
            Ok(false)
        }
    }
}

fn remove_worker(state: &mut State, worker: &Arc<Worker>) -> bool {
    if state
        .worker
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, worker))
    {
        state.worker = None;
        true
    } else {
        false
    }
}

fn retire_active(state: &mut State) {
    if let Some(mut active) = state.active.take() {
        active.grant.revoke();
        if let Some(receipt) = active.receipt.take() {
            let _ = receipt.send(false);
        }
    }
}

fn signal_or_end(event: &RevocationEvent, end: &watch::Sender<Option<Instant>>) {
    if event.signal().is_err() {
        end.send_replace(Some(Instant::now()));
    }
}

fn request_is_current(request: AutomaticCaptureRequest) -> bool {
    request.consent_revision != 0
        && request
            .deadline
            .checked_sub(request.requested_at)
            .is_some_and(|window| window != 0 && window <= MAX_REQUEST_NS)
        && clock_ns().is_some_and(|now| (request.requested_at..request.deadline).contains(&now))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stops_are_retained_until_the_exact_demand_consumes_them() {
        let mut stopped = PendingStops::default();
        let first = GenerationId::new();
        assert!(stopped.remember(first));
        for _ in 1..MAX_PENDING_STOPS {
            assert!(stopped.remember(GenerationId::new()));
        }
        assert!(stopped.remember(first));
        assert!(!stopped.remember(GenerationId::new()));
        assert!(!stopped.consume(GenerationId::new()));
        assert!(stopped.consume(first));
        assert!(!stopped.consume(first));
        assert!(stopped.remember(GenerationId::new()));
    }

    #[tokio::test]
    async fn cancelling_a_drain_does_not_detach_the_worker() {
        let (finish, finished) = oneshot::channel::<()>();
        let join = AsyncMutex::new(Join::Running(tokio::spawn(async move {
            finished.await.unwrap();
        })));
        {
            let drain = confirm_join(&join);
            tokio::pin!(drain);
            tokio::select! {
                biased;
                _ = &mut drain => panic!("worker is still held"),
                _ = std::future::ready(()) => {}
            }
            assert!(join.try_lock().is_err());
        }
        assert!(matches!(*join.lock().await, Join::Running(_)));
        finish.send(()).unwrap();
        confirm_join(&join).await.unwrap();
        confirm_join(&join).await.unwrap();
    }

    #[tokio::test]
    async fn a_late_end_keeps_waiting_for_the_exact_worker() {
        let (finish, finished) = oneshot::channel::<()>();
        let join = AsyncMutex::new(Join::Running(tokio::spawn(async move {
            finished.await.unwrap();
        })));
        let drain =
            drain_until_confirmed(&join, Instant::now() - std::time::Duration::from_millis(1));
        tokio::pin!(drain);
        tokio::select! {
            biased;
            _ = &mut drain => panic!("End cannot acknowledge a worker still in progress"),
            _ = std::future::ready(()) => {}
        }
        finish.send(()).unwrap();
        assert!(!drain.await.unwrap());
        assert!(matches!(*join.lock().await, Join::Finished(true)));
    }
}

async fn produce(worker: Arc<Worker>, completions: mpsc::Sender<OwnerAutoResult>) {
    let admitted: ImageAdmission = Arc::new({
        let worker = Arc::clone(&worker);
        move || {
            worker.grant.is_available()
                && worker.credit.admitted()
                && request_is_current(worker.request)
        }
    });
    let frame = if admitted() {
        match worker.grant.scope.capture(admitted).await {
            Ok(capture) => Some(capture),
            Err(error) => {
                worker.grant.on_source_failure(&error);
                None
            }
        }
    } else {
        None
    };
    if completions
        .try_send(OwnerAutoResult {
            request: worker.request,
            frame,
        })
        .is_err()
    {
        worker.grant.revoke();
    }
}
