use super::super::panel_process::{handle, owned};
use super::process::SessionProcess;
use anyhow::{ensure, Context, Result};
use std::os::windows::io::OwnedHandle;
use std::time::Duration;
use tokio::time::sleep;
use windows::Win32::Foundation::{DuplicateHandle, DUPLICATE_HANDLE_OPTIONS, HANDLE, WAIT_TIMEOUT};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, SetEvent, WaitForSingleObject, SYNCHRONIZATION_SYNCHRONIZE,
};

const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// One unnamed event for this meeting. A child receives wait-only access.
pub(super) struct RevocationEvent(OwnedHandle);

impl RevocationEvent {
    pub(super) fn new() -> Result<Self> {
        // A null security-attributes pointer makes this manual-reset event
        // non-inheritable. The initial state records that no revoke has arrived.
        let event = unsafe { CreateEventW(None, true, false, None) }
            .context("creating the Windows speech revocation event")?;
        Ok(Self(owned(event)))
    }

    pub(super) fn signal(&self) -> Result<()> {
        unsafe { SetEvent(handle(&self.0)) }.context("signalling Windows speech revocation")
    }

    pub(super) fn is_signalled(&self) -> bool {
        // Only a confirmed non-signalled wait allows audio through.
        unsafe { WaitForSingleObject(handle(&self.0), 0) != WAIT_TIMEOUT }
    }

    pub(super) async fn wait(&self) {
        while !self.is_signalled() {
            sleep(POLL_INTERVAL).await;
        }
    }

    /// The caller has authenticated this exact child over the session pipe.
    pub(super) fn duplicate_for_child(&self, child: &SessionProcess) -> Result<u64> {
        self.duplicate_into(child.process_handle())
    }

    fn duplicate_into(&self, process: HANDLE) -> Result<u64> {
        let mut remote = HANDLE::default();
        unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                handle(&self.0),
                process,
                &mut remote,
                SYNCHRONIZATION_SYNCHRONIZE.0,
                false,
                DUPLICATE_HANDLE_OPTIONS::default(),
            )
        }
        .context("duplicating the Windows speech revocation event")?;
        // This number belongs to the target handle table. Do not close it here.
        Ok(remote.0.addr() as u64)
    }

    /// # Safety
    ///
    /// The authenticated owner must have duplicated this event into the
    /// current process. The new handle may be taken exactly once.
    pub(super) unsafe fn from_child_handle(value: u64) -> Result<Self> {
        let address = usize::try_from(value).context("invalid Windows speech revocation handle")?;
        let event = HANDLE(std::ptr::without_provenance_mut(address));
        ensure!(
            !event.is_invalid(),
            "invalid Windows speech revocation handle"
        );
        Ok(Self(owned(event)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{GetHandleInformation, HANDLE_FLAG_INHERIT};
    use windows::Win32::System::Threading::ResetEvent;

    #[tokio::test]
    async fn subscriber_cannot_clear_revocation_and_new_events_are_independent() {
        let active = RevocationEvent::new().unwrap();
        let next_meeting = RevocationEvent::new().unwrap();
        let duplicate = active
            .duplicate_into(unsafe { GetCurrentProcess() })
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
}
