use super::super::panel_process::{handle, owned};
use super::process::SessionProcess;
use anyhow::{ensure, Context, Result};
use std::os::windows::io::OwnedHandle;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::sleep;
use tokio::time::Instant;
use windows::Win32::Foundation::{DuplicateHandle, DUPLICATE_HANDLE_OPTIONS, HANDLE, WAIT_TIMEOUT};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE,
    SYNCHRONIZATION_ACCESS_RIGHTS, SYNCHRONIZATION_SYNCHRONIZE,
};

const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// One unnamed cancellation event. A child receives wait-only access.
pub(super) struct RevocationEvent(OwnedHandle);

impl RevocationEvent {
    pub(super) fn new() -> Result<Self> {
        // A null security-attributes pointer makes this manual-reset event
        // non-inheritable. The initial state records that no revoke has arrived.
        let event = unsafe { CreateEventW(None, true, false, None) }
            .context("creating a Windows session cancellation event")?;
        Ok(Self(owned(event)))
    }

    pub(super) fn signal(&self) -> Result<()> {
        unsafe { SetEvent(handle(&self.0)) }.context("signalling Windows session cancellation")
    }

    pub(super) fn signal_or_end(&self, end: &watch::Sender<Option<Instant>>) {
        if self.signal().is_err() {
            // Losing a native cancellation fence requires immediate Job retirement.
            end.send_replace(Some(Instant::now()));
        }
    }

    /// Audio and image uploads require a live owner and a current grant.
    /// A failed native wait revokes permission just like a signalled event.
    pub(super) fn admission_while_owned(
        self: &Arc<Self>,
        owner: &Arc<OwnedHandle>,
    ) -> Arc<dyn Fn() -> bool + Send + Sync> {
        let event = Arc::clone(self);
        let owner = Arc::clone(owner);
        Arc::new(move || {
            !event.is_signalled()
                && unsafe { WaitForSingleObject(handle(&owner), 0) } == WAIT_TIMEOUT
        })
    }

    pub(super) fn is_signalled(&self) -> bool {
        unsafe { WaitForSingleObject(handle(&self.0), 0) != WAIT_TIMEOUT }
    }

    pub(super) async fn wait(&self) {
        while !self.is_signalled() {
            sleep(POLL_INTERVAL).await;
        }
    }

    /// The caller has authenticated this exact child over the session pipe.
    pub(super) fn duplicate_for_child(&self, child: &SessionProcess) -> Result<u64> {
        self.duplicate_into(child.process_handle(), SYNCHRONIZATION_SYNCHRONIZE)
    }

    /// Give this authenticated child permission to abort its own capture only.
    /// Use a separate event from the panel's wait-only Stop or consent revoke.
    pub(super) fn duplicate_signal_only_for_child(&self, child: &SessionProcess) -> Result<u64> {
        self.duplicate_into(child.process_handle(), EVENT_MODIFY_STATE)
    }

    fn duplicate_into(
        &self,
        process: HANDLE,
        access: SYNCHRONIZATION_ACCESS_RIGHTS,
    ) -> Result<u64> {
        let mut remote = HANDLE::default();
        unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                handle(&self.0),
                process,
                &mut remote,
                access.0,
                false,
                DUPLICATE_HANDLE_OPTIONS::default(),
            )
        }
        .context("duplicating the Windows cancellation event")?;
        // This number belongs to the target handle table. Do not close it here.
        Ok(remote.0.addr() as u64)
    }

    /// # Safety
    ///
    /// The authenticated owner must have duplicated this event into the
    /// current process. The new handle may be taken exactly once.
    pub(super) unsafe fn from_child_handle(value: u64) -> Result<Self> {
        Ok(Self(unsafe { take_child_handle(value) }?))
    }
}

/// A separate event that the child can set to abort its own capture.
pub(super) struct ChildAbortEvent(OwnedHandle);

impl ChildAbortEvent {
    /// # Safety
    ///
    /// The authenticated owner must have duplicated this capture's abort event
    /// into the current process with EVENT_MODIFY_STATE. Take it exactly once.
    pub(super) unsafe fn from_child_handle(value: u64) -> Result<Self> {
        Ok(Self(unsafe { take_child_handle(value) }?))
    }

    pub(super) fn signal(&self) -> Result<()> {
        unsafe { SetEvent(handle(&self.0)) }
            .context("signalling Windows visual capture cancellation")
    }
}

/// The authenticated owner supplied a newly owned handle in this process.
unsafe fn take_child_handle(value: u64) -> Result<OwnedHandle> {
    let address = usize::try_from(value).context("invalid Windows cancellation event handle")?;
    let event = HANDLE(std::ptr::without_provenance_mut(address));
    ensure!(
        !event.is_invalid(),
        "invalid Windows cancellation event handle"
    );
    Ok(owned(event))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{
        GetHandleInformation, GetLastError, ERROR_ACCESS_DENIED, HANDLE_FLAG_INHERIT, WAIT_FAILED,
    };
    use windows::Win32::System::Threading::ResetEvent;

    #[test]
    fn owner_exit_and_consent_revocation_each_close_uploads() {
        for owner_exits in [false, true] {
            let grant = Arc::new(RevocationEvent::new().unwrap());
            // A manual-reset event models the process handle's permanent
            // transition from unsignalled (alive) to signalled (exited).
            let RevocationEvent(handle_owner) = RevocationEvent::new().unwrap();
            let owner = Arc::new(handle_owner);
            let permitted = grant.admission_while_owned(&owner);
            assert!(permitted());
            if owner_exits {
                unsafe { SetEvent(handle(&owner)) }.unwrap();
            } else {
                grant.signal().unwrap();
            }
            assert!(!permitted());
        }
    }

    #[tokio::test]
    async fn subscriber_cannot_clear_revocation_and_new_events_are_independent() {
        let active = RevocationEvent::new().unwrap();
        let next_meeting = RevocationEvent::new().unwrap();
        let duplicate = active
            .duplicate_into(unsafe { GetCurrentProcess() }, SYNCHRONIZATION_SYNCHRONIZE)
            .unwrap();
        // The test duplicates a real wait-only handle into its own process.
        let subscriber = unsafe { RevocationEvent::from_child_handle(duplicate) }.unwrap();
        let mut flags = u32::MAX;
        unsafe { GetHandleInformation(handle(&subscriber.0), &mut flags) }.unwrap();
        assert_eq!(flags & HANDLE_FLAG_INHERIT.0, 0);

        assert!(!subscriber.is_signalled());
        assert!(subscriber.signal().is_err());
        active.signal().unwrap();
        tokio::time::timeout(Duration::from_secs(1), subscriber.wait())
            .await
            .unwrap();
        assert!(unsafe { ResetEvent(handle(&subscriber.0)) }.is_err());
        assert!(subscriber.is_signalled());
        assert!(active.is_signalled());
        drop(active);
        assert!(subscriber.is_signalled());
        assert!(!next_meeting.is_signalled());
    }

    #[test]
    fn child_abort_duplicate_can_set_its_event_but_cannot_wait() {
        let abort = RevocationEvent::new().unwrap();
        let stop = RevocationEvent::new().unwrap();
        let duplicate = abort
            .duplicate_into(unsafe { GetCurrentProcess() }, EVENT_MODIFY_STATE)
            .unwrap();
        let child = unsafe { ChildAbortEvent::from_child_handle(duplicate) }.unwrap();
        let (wait, error) = unsafe {
            let wait = WaitForSingleObject(handle(&child.0), 0);
            (wait, GetLastError())
        };
        assert_eq!(wait, WAIT_FAILED);
        assert_eq!(error, ERROR_ACCESS_DENIED);
        assert!(!abort.is_signalled());
        child.signal().unwrap();
        assert!(abort.is_signalled());
        assert!(!stop.is_signalled());
    }
}
