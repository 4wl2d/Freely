//! Admission and source lifetime are independent. Closing global admission
//! blocks new workers during display sharing. A closed picker item stays
//! unavailable even after global admission reopens.

use super::ScreenCaptureError;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::Instant;

const CAPTURES_BLOCKED: usize = 1 << (usize::BITS - 1);
const WORKER_COUNT_MASK: usize = CAPTURES_BLOCKED - 1;
pub(super) static CAPTURE_ADMISSION: CaptureAdmission = CaptureAdmission::new();

/// Whether all capture workers have released their
/// native resources. Close admission before relying on this snapshot for readiness.
pub fn screen_captures_drained() -> bool {
    CAPTURE_ADMISSION.is_drained()
}

/// Prevent new capture workers from starting during display sharing without
/// releasing any existing worker's reservation.
pub fn set_screen_captures_blocked(blocked: bool) {
    CAPTURE_ADMISSION.set_blocked(blocked);
}

// Count and admission share a word so a reservation cannot race past a closed gate.
pub(super) struct CaptureAdmission {
    state: AtomicUsize,
}

impl CaptureAdmission {
    const fn new() -> Self {
        Self {
            state: AtomicUsize::new(0),
        }
    }

    fn is_drained(&self) -> bool {
        self.state.load(Ordering::Acquire) & WORKER_COUNT_MASK == 0
    }

    fn set_blocked(&self, blocked: bool) {
        if blocked {
            self.state.fetch_or(CAPTURES_BLOCKED, Ordering::AcqRel);
        } else {
            self.state.fetch_and(WORKER_COUNT_MASK, Ordering::AcqRel);
        }
    }

    pub(super) fn reserve(&'static self) -> Result<WorkerLease, ScreenCaptureError> {
        self.state
            .try_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                if state < WORKER_COUNT_MASK {
                    Some(state + 1)
                } else {
                    None
                }
            })
            .map_err(|_| ScreenCaptureError::Suspended)?;
        Ok(WorkerLease(self))
    }
}

pub(super) struct WorkerLease(&'static CaptureAdmission);

impl Drop for WorkerLease {
    fn drop(&mut self) {
        self.0.state.fetch_sub(1, Ordering::AcqRel);
    }
}

type SourceClosedCallback = dyn Fn() + Send + Sync;

/// Keeps a close notification registered with the picker item while retained.
/// A callback already in flight may complete after this handle is dropped.
#[must_use = "dropping the subscription detaches the close callback"]
pub struct ScreenSourceClosedSubscription {
    _callback: Arc<SourceClosedCallback>,
}

#[derive(Default)]
pub(super) struct SourceClosure {
    closed: AtomicBool,
    subscribers: Mutex<Vec<Weak<SourceClosedCallback>>>,
}

impl SourceClosure {
    pub(super) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    pub(super) fn subscribe(
        &self,
        callback: impl Fn() + Send + Sync + 'static,
    ) -> Result<ScreenSourceClosedSubscription, ScreenCaptureError> {
        let mut subscribers = self.subscribers.lock();
        if self.is_closed() {
            drop(subscribers);
            callback();
            return Err(ScreenCaptureError::SourceUnavailable);
        }
        let callback: Arc<SourceClosedCallback> = Arc::new(callback);
        subscribers.retain(|subscriber| subscriber.strong_count() != 0);
        subscribers.push(Arc::downgrade(&callback));
        Ok(ScreenSourceClosedSubscription {
            _callback: callback,
        })
    }

    pub(super) fn close(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        let subscribers = std::mem::take(&mut *self.subscribers.lock());
        for subscriber in subscribers.into_iter().filter_map(|weak| weak.upgrade()) {
            subscriber();
        }
    }
}

pub(super) fn check_capture(
    closed: &SourceClosure,
    cancel: &AtomicBool,
    deadline: Instant,
    admitted: &impl Fn() -> bool,
) -> Result<(), ScreenCaptureError> {
    if cancel.load(Ordering::Acquire) || !admitted() {
        return Err(ScreenCaptureError::Cancelled);
    }
    if closed.is_closed() {
        return Err(ScreenCaptureError::SourceUnavailable);
    }
    if Instant::now() >= deadline {
        return Err(ScreenCaptureError::TimedOut);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn worker_rechecks_admission_without_waiter_cancellation() {
        let closed = SourceClosure::default();
        let cancelled = AtomicBool::new(false);
        let current = AtomicBool::new(true);
        let admitted = || current.load(Ordering::Acquire);
        let deadline = Instant::now() + Duration::from_secs(30);
        assert_eq!(
            check_capture(&closed, &cancelled, deadline, &admitted),
            Ok(())
        );
        current.store(false, Ordering::Release);
        assert_eq!(
            check_capture(&closed, &cancelled, deadline, &admitted),
            Err(ScreenCaptureError::Cancelled)
        );
        assert!(!cancelled.load(Ordering::Acquire));
    }

    #[test]
    fn picker_close_retires_active_subscriptions_once_and_fails_closed_for_a_late_subscriber() {
        let closure = SourceClosure::default();
        let close_count = Arc::new(AtomicUsize::new(0));
        let active_count = close_count.clone();
        let _subscription = closure
            .subscribe(move || {
                active_count.fetch_add(1, Ordering::Relaxed);
            })
            .unwrap();
        let detached = closure.subscribe(|| panic!("detached callback")).unwrap();
        drop(detached);

        closure.close();
        closure.close();
        assert_eq!(close_count.load(Ordering::Relaxed), 1);

        let late_count = close_count.clone();
        assert!(matches!(
            closure.subscribe(move || {
                late_count.fetch_add(1, Ordering::Relaxed);
            }),
            Err(ScreenCaptureError::SourceUnavailable)
        ));
        assert_eq!(close_count.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn closing_admission_keeps_running_and_queued_workers_counted() {
        static ADMISSION: CaptureAdmission = CaptureAdmission::new();
        let running = ADMISSION.reserve().unwrap();
        let queued = ADMISSION.reserve().unwrap();
        let launch = move || drop(queued);

        ADMISSION.set_blocked(true);
        assert!(matches!(
            ADMISSION.reserve(),
            Err(ScreenCaptureError::Suspended)
        ));
        assert!(!ADMISSION.is_drained());

        // A failed submission drops the closure while an earlier worker can still run.
        drop(launch);
        assert!(!ADMISSION.is_drained());
        drop(running);
        assert!(ADMISSION.is_drained());
        assert!(matches!(
            ADMISSION.reserve(),
            Err(ScreenCaptureError::Suspended)
        ));

        ADMISSION.set_blocked(false);
        let reopened = ADMISSION.reserve().unwrap();
        assert!(!ADMISSION.is_drained());
        drop(reopened);
        assert!(ADMISSION.is_drained());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn dropping_a_blocking_waiter_keeps_the_lease_through_resource_cleanup() {
        use std::sync::mpsc;
        const TIMEOUT: Duration = Duration::from_secs(10);
        static ADMISSION: CaptureAdmission = CaptureAdmission::new();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let (started, running) = mpsc::channel();
        let (release, finish) = mpsc::channel();
        let (cleaned, cleanup) = mpsc::channel();
        struct Cleanup(mpsc::Sender<bool>);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = self.0.send(!ADMISSION.is_drained());
            }
        }

        let lease = ADMISSION.reserve().unwrap();
        let job = runtime.spawn_blocking(move || {
            let _lease = lease;
            let _resources = Cleanup(cleaned);
            started.send(()).unwrap();
            finish.recv_timeout(TIMEOUT).unwrap();
        });
        running.recv_timeout(TIMEOUT).unwrap();

        ADMISSION.set_blocked(true);
        drop(job);
        assert!(!ADMISSION.is_drained());

        release.send(()).unwrap();
        assert!(cleanup.recv_timeout(TIMEOUT).unwrap());
        runtime.shutdown_timeout(TIMEOUT);
        assert!(ADMISSION.is_drained());
    }
}
