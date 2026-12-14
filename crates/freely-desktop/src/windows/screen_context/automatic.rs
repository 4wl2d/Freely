//! One outstanding automatic capture for an approved screen source.

use super::limits::{CAPTURE_WAIT, MAX_PNG_BYTES, MAX_PNG_EDGE, PREVIEW_LIFETIME};
use freely_app::{CapturedVisualFrame, ScreenCapture, ScreenCaptureRequest};
use freely_core::{GenerationIdentity, ScreenContextMode, SessionEpoch, VisualSnapshotId};
use freely_llm::ImageAdmission;
use parking_lot::Mutex;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{sleep, timeout};

const CAPTURE_WAIT_NS: u64 = CAPTURE_WAIT.as_nanos() as u64;
const UPLOAD_AGE_NS: u64 = PREVIEW_LIFETIME.as_nanos() as u64;
const CANCEL_POLL: Duration = Duration::from_millis(20);
const STALE: &str = "The automatic screen capture expired or its permission changed.";
const BUSY: &str = "An automatic screen capture is already waiting.";
const UNAVAILABLE: &str = "Automatic screen capture is unavailable.";

/// A parent-issued credit for one capture. Its cancellation callback signals
/// only the generation's child-abort event. Scope revocation stays parent-owned.
#[derive(Clone)]
pub struct AutomaticCaptureCredit {
    id: u64,
    state: Arc<CreditState>,
}

struct CreditState {
    cancelled: AtomicBool,
    admitted: ImageAdmission,
    signal_abort: Arc<dyn Fn() + Send + Sync>,
}

impl AutomaticCaptureCredit {
    pub fn new(
        id: u64,
        admitted: ImageAdmission,
        signal_abort: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self {
            id,
            state: Arc::new(CreditState {
                cancelled: AtomicBool::new(false),
                admitted,
                signal_abort,
            }),
        }
    }

    fn admitted(&self) -> bool {
        !self.state.cancelled.load(Ordering::Acquire) && (self.state.admitted)()
    }

    fn cancel(&self) {
        if !self.state.cancelled.swap(true, Ordering::AcqRel) {
            (self.state.signal_abort)();
        }
    }
}

/// A request and its reply must agree on every field. Times are system QPC
/// nanoseconds, shared with the panel. The scope and credit IDs are single-use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AutomaticCaptureRequest {
    pub grant: VisualSnapshotId,
    pub credit: u64,
    pub identity: GenerationIdentity,
    pub consent_revision: u64,
    pub requested_at: u64,
    pub deadline: u64,
}

type Clock = Arc<dyn Fn() -> Option<u64> + Send + Sync>;
type CaptureReply = Result<ScreenCapture, &'static str>;

struct Scope {
    grant: VisualSnapshotId,
    session_epoch: SessionEpoch,
    admitted: ImageAdmission,
    closed: AtomicBool,
    clock: Clock,
}

impl Scope {
    fn is_available(&self) -> bool {
        !self.closed.load(Ordering::Acquire) && (self.admitted)()
    }
}

struct Pending {
    request: AutomaticCaptureRequest,
    credit: AutomaticCaptureCredit,
    reply: oneshot::Sender<CaptureReply>,
}

struct State {
    requests: Option<mpsc::Sender<AutomaticCaptureRequest>>,
    ready: Option<AutomaticCaptureCredit>,
    issued: Option<AutomaticCaptureRequest>,
    pending: Option<Pending>,
}

/// Owns request correlation independently of the process control reader.
/// The generator waits on a private oneshot while that reader handles Stop,
/// revoke, End, and the receipt for the exact request.
pub struct OwnedAutomaticCapture {
    scope: Arc<Scope>,
    state: Mutex<State>,
}

impl OwnedAutomaticCapture {
    pub fn new(
        grant: VisualSnapshotId,
        session_epoch: SessionEpoch,
        available: ImageAdmission,
        credit: AutomaticCaptureCredit,
    ) -> (Arc<Self>, mpsc::Receiver<AutomaticCaptureRequest>) {
        Self::with_clock(
            grant,
            session_epoch,
            available,
            credit,
            Arc::new(crate::clock::now_ns),
        )
    }

    fn with_clock(
        grant: VisualSnapshotId,
        session_epoch: SessionEpoch,
        admitted: ImageAdmission,
        credit: AutomaticCaptureCredit,
        clock: Clock,
    ) -> (Arc<Self>, mpsc::Receiver<AutomaticCaptureRequest>) {
        let (requests, receiver) = mpsc::channel(1);
        let capture = Self {
            scope: Arc::new(Scope {
                grant,
                session_epoch,
                admitted,
                closed: AtomicBool::new(false),
                clock,
            }),
            state: Mutex::new(State {
                requests: Some(requests),
                ready: Some(credit),
                issued: None,
                pending: None,
            }),
        };
        (Arc::new(capture), receiver)
    }

    pub fn grant(&self) -> VisualSnapshotId {
        self.scope.grant
    }

    pub fn is_available(&self) -> bool {
        self.scope.is_available()
    }

    pub async fn capture(&self, request: ScreenCaptureRequest) -> Result<ScreenCapture, String> {
        let (mut waiter, mut reply) = self.begin(request)?;
        let result = timeout(CAPTURE_WAIT, async {
            loop {
                if !self.is_available() || !waiter.credit.admitted() {
                    return Err(STALE);
                }
                tokio::select! {
                    biased;
                    result = &mut reply => return result.map_err(|_| STALE)?,
                    _ = sleep(CANCEL_POLL) => {}
                }
            }
        })
        .await
        .map_err(|_| STALE)??;
        if !self.is_available() || !waiter.credit.admitted() {
            return Err(STALE.into());
        }
        waiter.completed = true;
        Ok(result)
    }

    fn begin(
        &self,
        capture: ScreenCaptureRequest,
    ) -> Result<(CaptureWaiter<'_>, oneshot::Receiver<CaptureReply>), String> {
        if capture.mode != ScreenContextMode::Automatic
            || capture.identity.session_epoch != self.scope.session_epoch
        {
            return Err(STALE.into());
        }
        let requested_at = (self.scope.clock)().ok_or(STALE)?;
        let deadline = requested_at.checked_add(CAPTURE_WAIT_NS).ok_or(STALE)?;
        let mut state = self.state.lock();
        if !self.is_available() {
            return Err(STALE.into());
        }
        if state.pending.is_some() {
            return Err(BUSY.into());
        }
        if state
            .issued
            .is_some_and(|previous| previous.identity == capture.identity)
        {
            return Err(STALE.into());
        }
        let credit = state.ready.take().ok_or(UNAVAILABLE)?;
        if !credit.admitted() {
            drop(state);
            credit.cancel();
            return Err(STALE.into());
        }
        let request = AutomaticCaptureRequest {
            grant: self.scope.grant,
            credit: credit.id,
            identity: capture.identity,
            consent_revision: capture.consent_revision,
            requested_at,
            deadline,
        };
        let (reply, received) = oneshot::channel();
        match state
            .requests
            .as_ref()
            .ok_or(UNAVAILABLE)?
            .try_send(request)
        {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                // No request reached the other end. Retain the unissued credit.
                state.ready = Some(credit);
                return Err(BUSY.into());
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                drop(state);
                credit.cancel();
                self.close();
                return Err(UNAVAILABLE.into());
            }
        }
        state.issued = Some(request);
        state.pending = Some(Pending {
            request,
            credit: credit.clone(),
            reply,
        });
        Ok((
            CaptureWaiter {
                capture: self,
                request,
                credit,
                completed: false,
            },
            received,
        ))
    }

    /// Install a replacement only after the exact previous credit was issued.
    /// Late or unrelated control frames cannot replace an unspent credit.
    pub fn install_credit(
        &self,
        previous: AutomaticCaptureRequest,
        credit: AutomaticCaptureCredit,
    ) -> bool {
        let mut state = self.state.lock();
        if !self.is_available()
            || state.issued != Some(previous)
            || state.ready.is_some()
            || previous.credit.checked_add(1) != Some(credit.id)
            || !credit.admitted()
        {
            return false;
        }
        state.ready = Some(credit);
        true
    }

    /// Accept a frame only for the exact outstanding request. Native
    /// geometry and PNG format are checked in the authenticated frame reader.
    pub fn fulfill(
        &self,
        request: AutomaticCaptureRequest,
        captured_at: u64,
        frame: CapturedVisualFrame,
    ) -> bool {
        let Some(pending) = self.take_pending(request) else {
            return false;
        };
        let validated = (self.scope.clock)().is_some_and(|now| {
            (request.requested_at..request.deadline).contains(&captured_at)
                && captured_at <= now
                && now < request.deadline
        });
        let upload_end = captured_at.checked_add(UPLOAD_AGE_NS);
        if !validated
            || !self.is_available()
            || !pending.credit.admitted()
            || frame.png.is_empty()
            || frame.png.len() > MAX_PNG_BYTES
            || !(1..=MAX_PNG_EDGE as usize).contains(&frame.width)
            || !(1..=MAX_PNG_EDGE as usize).contains(&frame.height)
            || upload_end.is_none()
        {
            pending.credit.cancel();
            let _ = pending.reply.send(Err(STALE));
            return false;
        }
        let scope = Arc::clone(&self.scope);
        let credit = pending.credit.clone();
        let upload_end = upload_end.expect("validated frame upload deadline");
        let upload_admission = Arc::new(move || {
            scope.is_available()
                && credit.admitted()
                && (scope.clock)().is_some_and(|now| now < upload_end)
        });
        let delivered = pending
            .reply
            .send(Ok(ScreenCapture {
                frame,
                upload_admission: Some(upload_admission),
            }))
            .is_ok();
        if !delivered {
            pending.credit.cancel();
        }
        delivered
    }

    pub fn reject(&self, request: AutomaticCaptureRequest) -> bool {
        let Some(pending) = self.take_pending(request) else {
            return false;
        };
        pending.credit.cancel();
        let _ = pending.reply.send(Err(STALE));
        true
    }

    fn take_pending(&self, request: AutomaticCaptureRequest) -> Option<Pending> {
        let mut state = self.state.lock();
        if state.pending.as_ref()?.request != request {
            return None;
        }
        state.pending.take()
    }

    /// Revoke synchronously before End or replacing the scope. The adapter
    /// releases the active capture independently of the pipe reader.
    pub fn close(&self) {
        if self.scope.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        let (ready, pending, requests) = {
            let mut state = self.state.lock();
            (
                state.ready.take(),
                state.pending.take(),
                state.requests.take(),
            )
        };
        if let Some(credit) = ready {
            credit.cancel();
        }
        if let Some(pending) = pending {
            pending.credit.cancel();
            let _ = pending.reply.send(Err(STALE));
        }
        drop(requests);
    }
}

impl Drop for OwnedAutomaticCapture {
    fn drop(&mut self) {
        self.close();
    }
}

struct CaptureWaiter<'a> {
    capture: &'a OwnedAutomaticCapture,
    request: AutomaticCaptureRequest,
    credit: AutomaticCaptureCredit,
    completed: bool,
}

impl Drop for CaptureWaiter<'_> {
    fn drop(&mut self) {
        if !self.completed {
            drop(self.capture.take_pending(self.request));
            self.credit.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_core::QuestionId;
    use std::sync::atomic::{AtomicU64, AtomicUsize};

    fn credit(id: u64) -> (AutomaticCaptureCredit, Arc<AtomicUsize>) {
        let cancelled = Arc::new(AtomicUsize::new(0));
        let callback = Arc::clone(&cancelled);
        (
            AutomaticCaptureCredit::new(
                id,
                Arc::new(|| true),
                Arc::new(move || {
                    callback.fetch_add(1, Ordering::SeqCst);
                }),
            ),
            cancelled,
        )
    }

    fn request() -> ScreenCaptureRequest {
        ScreenCaptureRequest {
            identity: GenerationIdentity::new(SessionEpoch::new(1), QuestionId::new(), 1),
            manual: false,
            mode: ScreenContextMode::Automatic,
            consent_revision: 42,
        }
    }

    fn frame() -> CapturedVisualFrame {
        CapturedVisualFrame {
            png: vec![1, 2, 3],
            width: 2,
            height: 2,
            selection_revision: 0,
        }
    }

    fn broker(
        tick: &Arc<AtomicU64>,
        first: AutomaticCaptureCredit,
    ) -> (
        Arc<OwnedAutomaticCapture>,
        mpsc::Receiver<AutomaticCaptureRequest>,
    ) {
        let tick = Arc::clone(tick);
        OwnedAutomaticCapture::with_clock(
            VisualSnapshotId::new(),
            SessionEpoch::new(1),
            Arc::new(|| true),
            first,
            Arc::new(move || Some(tick.load(Ordering::SeqCst))),
        )
    }

    #[tokio::test]
    async fn only_the_exact_request_receives_the_frame_and_its_upload_deadline() {
        let tick = Arc::new(AtomicU64::new(100));
        let (first, aborted) = credit(1);
        let (capture, mut requests) = broker(&tick, first);
        let request = request();
        assert!(capture
            .capture(ScreenCaptureRequest {
                mode: ScreenContextMode::Manual,
                ..request
            })
            .await
            .is_err());
        assert!(requests.try_recv().is_err());

        let mut waiting = Box::pin(capture.capture(request));
        let issued = tokio::select! {
            request = requests.recv() => request.unwrap(),
            _ = &mut waiting => panic!("expected an outstanding capture"),
        };
        assert_eq!(issued.grant, capture.grant());
        assert_eq!(issued.identity, request.identity);
        assert_eq!(issued.consent_revision, request.consent_revision);
        assert!(capture.capture(request).await.is_err());
        let foreign = AutomaticCaptureRequest {
            grant: VisualSnapshotId::new(),
            ..issued
        };
        assert!(!capture.fulfill(foreign, 100, frame()));
        let foreign_generation = AutomaticCaptureRequest {
            identity: GenerationIdentity::new(SessionEpoch::new(1), QuestionId::new(), 1),
            ..issued
        };
        assert!(!capture.fulfill(foreign_generation, 100, frame()));
        assert!(capture.fulfill(issued, 100, frame()));
        assert!(!capture.fulfill(issued, 100, frame()));
        let captured = waiting.await.unwrap();
        assert_eq!(captured.frame.png, [1, 2, 3]);
        let permit = captured.upload_admission.unwrap();
        assert!(permit());
        tick.store(100 + UPLOAD_AGE_NS, Ordering::SeqCst);
        assert!(!permit());
        assert_eq!(aborted.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn dropping_a_generation_cancels_only_its_credit_and_rejects_a_late_frame() {
        let tick = Arc::new(AtomicU64::new(100));
        let (first, aborted) = credit(1);
        let (capture, mut requests) = broker(&tick, first);
        let mut waiting = Box::pin(capture.capture(request()));
        let first_request = tokio::select! {
            request = requests.recv() => request.unwrap(),
            _ = &mut waiting => panic!("expected an outstanding capture"),
        };
        drop(waiting);
        assert_eq!(aborted.load(Ordering::SeqCst), 1);
        assert!(!capture.fulfill(first_request, 100, frame()));
        assert!(!capture.install_credit(first_request, credit(1).0));
        assert!(!capture.install_credit(first_request, credit(3).0));

        let (next, next_aborted) = credit(2);
        assert!(capture.install_credit(first_request, next));
        assert!(!capture.install_credit(first_request, credit(2).0));
        assert!(capture
            .capture(ScreenCaptureRequest {
                identity: first_request.identity,
                ..request()
            })
            .await
            .is_err());
        let mut second = Box::pin(capture.capture(request()));
        let second_request = tokio::select! {
            request = requests.recv() => request.unwrap(),
            _ = &mut second => panic!("expected a fresh capture"),
        };
        assert_eq!(second_request.credit, 2);
        assert!(!capture.reject(first_request));
        assert_eq!(next_aborted.load(Ordering::SeqCst), 0);
        assert!(capture.fulfill(second_request, 100, frame()));
        let response = second.await.unwrap();
        let upload = response.upload_admission.unwrap();
        assert!(upload());
        capture.close();
        assert!(!upload());
    }

    #[tokio::test]
    async fn closing_the_scope_aborts_outstanding_and_unused_native_credits() {
        let tick = Arc::new(AtomicU64::new(100));
        let (first, first_aborted) = credit(1);
        let (capture, mut requests) = broker(&tick, first);
        let mut waiting = Box::pin(capture.capture(request()));
        let issued = tokio::select! {
            request = requests.recv() => request.unwrap(),
            _ = &mut waiting => panic!("expected an outstanding capture"),
        };
        let (unused, unused_aborted) = credit(2);
        assert!(capture.install_credit(issued, unused));
        capture.close();
        assert!(waiting.await.is_err());
        capture.close();
        assert_eq!(first_aborted.load(Ordering::SeqCst), 1);
        assert_eq!(unused_aborted.load(Ordering::SeqCst), 1);
        assert!(requests.recv().await.is_none());
        assert!(capture.capture(request()).await.is_err());
        assert!(!capture.fulfill(issued, 100, frame()));
    }

    #[tokio::test]
    async fn a_matched_reply_cannot_extend_its_capture_deadline() {
        let tick = Arc::new(AtomicU64::new(100));
        let (credit, aborted) = credit(1);
        let (capture, mut requests) = broker(&tick, credit);
        let mut waiting = Box::pin(capture.capture(request()));
        let issued = tokio::select! {
            request = requests.recv() => request.unwrap(),
            _ = &mut waiting => panic!("expected an outstanding capture"),
        };
        tick.store(issued.deadline, Ordering::SeqCst);
        assert!(!capture.fulfill(issued, issued.deadline - 1, frame()));
        assert!(waiting.await.is_err());
        assert_eq!(aborted.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn revocation_between_receipt_and_collection_cancels_the_granted_frame() {
        let tick = Arc::new(AtomicU64::new(100));
        let (first, aborted) = credit(1);
        let (capture, mut requests) = broker(&tick, first);
        let mut waiting = Box::pin(capture.capture(request()));
        let issued = tokio::select! {
            request = requests.recv() => request.unwrap(),
            _ = &mut waiting => panic!("expected an outstanding capture"),
        };
        assert!(capture.fulfill(issued, 100, frame()));
        capture.close();
        assert!(waiting.await.is_err());
        assert_eq!(aborted.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn rejected_pixels_do_not_consume_the_next_capture_credit() {
        let tick = Arc::new(AtomicU64::new(100));
        let (first, aborted) = credit(1);
        let (capture, mut requests) = broker(&tick, first);
        let mut waiting = Box::pin(capture.capture(request()));
        let issued = tokio::select! {
            request = requests.recv() => request.unwrap(),
            _ = &mut waiting => panic!("expected an outstanding capture"),
        };
        let (next, unused) = credit(2);
        assert!(capture.install_credit(issued, next));
        let too_wide = CapturedVisualFrame {
            width: MAX_PNG_EDGE as usize + 1,
            ..frame()
        };
        assert!(!capture.fulfill(issued, 100, too_wide));
        assert!(waiting.await.is_err());
        assert_eq!(aborted.load(Ordering::SeqCst), 1);
        assert_eq!(unused.load(Ordering::SeqCst), 0);

        let mut replacement = Box::pin(capture.capture(request()));
        let next_request = tokio::select! {
            request = requests.recv() => request.unwrap(),
            _ = &mut replacement => panic!("expected a fresh capture"),
        };
        assert_eq!(next_request.credit, 2);
        assert!(capture.fulfill(next_request, 100, frame()));
        assert!(replacement.await.is_ok());
    }
}
