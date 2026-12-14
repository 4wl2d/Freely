mod desktop;

use crate::clock::now_ns as clock_ns;
use anyhow::{ensure, Context as _, Result};
use freely_app::SessionCoordinator;
use freely_core::ScreenContextMode;
use parking_lot::Mutex;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::runtime::Handle;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use windows::Win32::Foundation::{ERROR_SUCCESS, HANDLE};
use windows::Win32::System::Power::{
    PowerRegisterSuspendResumeNotification, DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DEVICE_NOTIFY_CALLBACK, PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND,
};

const SUSPENDED: u64 = 1;

static EVENTS: PowerEvents = PowerEvents {
    state: AtomicU64::new(0),
    changed: Notify::const_new(),
};
static REGISTRATION: Mutex<Option<usize>> = Mutex::new(None);

struct Descriptor(DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS);

// The descriptor is immutable and its Context is always null. Windows only
// reads the descriptor and the callback never receives a Rust allocation.
unsafe impl Sync for Descriptor {}

static DESCRIPTOR: Descriptor = Descriptor(DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
    Callback: Some(on_power_event),
    Context: std::ptr::null_mut(),
});

/// Start watching before a separate meeting process prepares its providers.
pub struct CaptureAdmission {
    initial: u64,
    desktop: desktop::Watch,
}

impl CaptureAdmission {
    pub fn check(&self) -> Result<()> {
        ensure!(
            self.initial & SUSPENDED == 0
                && self.desktop.running()
                && desktop::active()?
                && self.initial == EVENTS.snapshot(),
            "Unlock Windows and start the meeting again."
        );
        Ok(())
    }
}

pub(super) fn prepare() -> Result<CaptureAdmission> {
    clock_ns().context("Could not read the Windows meeting clock.")?;
    {
        let mut registered = REGISTRATION.lock();
        if registered.is_none() {
            let mut registration = std::ptr::null_mut();
            // The registration and callback descriptor live for this process.
            // Per-meeting Rust observers have no pointer in the native callback.
            let result = unsafe {
                PowerRegisterSuspendResumeNotification(
                    DEVICE_NOTIFY_CALLBACK,
                    HANDLE(std::ptr::addr_of!(DESCRIPTOR.0).cast_mut().cast()),
                    &mut registration,
                )
            };
            result
                .ok()
                .context("Could not register for Windows sleep notifications.")?;
            ensure!(
                !registration.is_null(),
                "Windows did not return its sleep notification registration."
            );
            *registered = Some(registration as usize);
        }
    }
    let admission = CaptureAdmission {
        initial: EVENTS.snapshot(),
        desktop: desktop::Watch::start()?,
    };
    admission.check()?;
    Ok(admission)
}

unsafe extern "system" fn on_power_event(_: *const c_void, event: u32, _: *const c_void) -> u32 {
    match event {
        PBT_APMSUSPEND => EVENTS.record(true, clock_ns()),
        // The mandatory automatic wake can precede a separate user-wake event.
        // Only the automatic event establishes the wake barrier.
        PBT_APMRESUMEAUTOMATIC => EVENTS.record(false, clock_ns()),
        _ => {}
    }
    ERROR_SUCCESS.0
}

struct PowerEvents {
    state: AtomicU64,
    changed: Notify,
}

impl PowerEvents {
    fn snapshot(&self) -> u64 {
        self.state.load(Ordering::Acquire)
    }

    // Session changes invalidate pending actions even if a lock and unlock
    // coalesce. They must never clear the independent system sleep flag.
    fn session_changed(&self) {
        let _ = self
            .state
            .try_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                Some(state.saturating_add(2))
            });
        self.changed.notify_waiters();
    }

    fn record(&self, suspended: bool, stamp: Option<u64>) {
        let _ = self
            .state
            .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                if current == u64::MAX {
                    return None;
                }
                if stamp.is_some_and(|stamp| stamp < current >> 1) {
                    return None;
                }
                Some(
                    stamp
                        .and_then(|stamp| stamp.max((current >> 1) + 1).checked_mul(2))
                        .map_or(u64::MAX, |stamp| stamp | u64::from(suspended)),
                )
            });
        self.changed.notify_waiters();
    }

    async fn changed_after(&self, current: u64) -> u64 {
        loop {
            let wait = self.changed.notified();
            tokio::pin!(wait);
            wait.as_mut().enable();
            let observed = self.snapshot();
            if observed != current {
                return observed;
            }
            wait.await;
        }
    }
}

struct Progress {
    applied: AtomicU64,
    ready_after: AtomicU64,
}

impl Progress {
    fn ready(&self, observed: u64) -> bool {
        observed & SUSPENDED == 0 && self.applied.load(Ordering::Acquire) == observed
    }

    fn resume_allowed(&self, observed: u64, requested_at: u64) -> bool {
        self.ready(observed) && requested_at > self.ready_after.load(Ordering::Acquire)
    }
}

pub(super) struct Observer {
    progress: Arc<Progress>,
    task: JoinHandle<()>,
    desktop: Mutex<Option<desktop::Watch>>,
}

impl Observer {
    pub(super) fn start(
        admission: CaptureAdmission,
        coordinator: Arc<SessionCoordinator>,
        runtime: &Handle,
    ) -> Self {
        let CaptureAdmission { initial, desktop } = admission;
        let progress = Arc::new(Progress {
            applied: AtomicU64::new(initial),
            ready_after: AtomicU64::new(initial >> 1),
        });
        let completed = Arc::clone(&progress);
        let task = runtime.spawn(async move {
            let mut current = initial;
            loop {
                current = EVENTS.changed_after(current).await;
                coordinator.set_screen_mode(ScreenContextMode::Off);
                coordinator.select_screen(None);
                coordinator.pause_for_system_event().await;
                let ready_after = clock_ns().map_or(u64::MAX, |stamp| stamp.max(current >> 1));
                completed.ready_after.store(ready_after, Ordering::Release);
                completed.applied.store(current, Ordering::Release);
            }
        });
        Self {
            progress,
            task,
            desktop: Mutex::new(Some(desktop)),
        }
    }

    pub(super) fn ready(&self) -> bool {
        self.desktop
            .lock()
            .as_ref()
            .is_some_and(desktop::Watch::running)
            && self.progress.ready(EVENTS.snapshot())
    }

    pub(super) fn resume_allowed(&self, requested_at: u64) -> bool {
        self.ready()
            && desktop::active().unwrap_or(false)
            && self
                .progress
                .resume_allowed(EVENTS.snapshot(), requested_at)
    }

    pub(super) fn stop(&self) {
        self.task.abort();
        drop(self.desktop.lock().take());
    }
}

impl Drop for Observer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sleep_and_wake_preserve_an_unprocessed_interruption() {
        let events = PowerEvents {
            state: AtomicU64::new(0),
            changed: Notify::new(),
        };
        events.record(true, Some(100));
        let asleep = events.changed_after(0).await;
        assert_eq!(asleep, 201);
        events.record(false, Some(90));
        assert_eq!(events.snapshot(), asleep);
        events.record(false, Some(120));
        assert_eq!(events.changed_after(asleep).await, 240);
        // A reader first scheduled after wake still observes the interruption.
        assert_eq!(events.changed_after(0).await, 240);
    }

    #[test]
    fn session_changes_invalidate_actions_without_unlocking_a_sleeping_machine() {
        let events = PowerEvents {
            state: AtomicU64::new(0),
            changed: Notify::new(),
        };
        let progress = Progress {
            applied: AtomicU64::new(0),
            ready_after: AtomicU64::new(0),
        };
        events.session_changed();
        events.session_changed();
        assert!(!progress.resume_allowed(events.snapshot(), 1_000));
        events.record(true, Some(100));
        events.session_changed();
        progress.applied.store(events.snapshot(), Ordering::Release);
        assert!(!progress.ready(events.snapshot()));
        events.record(false, Some(200));
        assert!(!progress.ready(events.snapshot()));
        progress.applied.store(events.snapshot(), Ordering::Release);
        assert!(progress.ready(events.snapshot()));
    }

    #[test]
    fn resume_requires_a_live_wake_and_a_click_after_the_pause_settled() {
        let progress = Progress {
            applied: AtomicU64::new(200),
            ready_after: AtomicU64::new(110),
        };
        assert!(!progress.resume_allowed(201, 130));
        assert!(!progress.resume_allowed(240, 130));
        assert!(!progress.resume_allowed(200, 110));
        assert!(!progress.resume_allowed(200, 99));
        assert!(progress.resume_allowed(200, 111));
    }
}
