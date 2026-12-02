use super::automatic_wire::{AutomaticDemand, AutomaticGrant, AutomaticResult, WireCredit};
use super::observation::Observation;
use super::revocation::{ChildAbortEvent, RevocationEvent};
use super::vision::{upload_remaining, MAX_IMAGE_BYTES};
use super::wire::read_visual_image;
use anyhow::{ensure, Result};
use freely_core::SessionId;
use freely_desktop::scene_trace::clock_ns;
use freely_desktop::windows_screen_context::automatic::{
    AutomaticCaptureCredit, AutomaticCaptureRequest, OwnedAutomaticCapture,
};
use freely_desktop::windows_session::Meeting;
use std::os::windows::io::OwnedHandle;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncRead;
use tokio::runtime::Handle;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use windows::Win32::Foundation::WAIT_TIMEOUT;
use windows::Win32::System::Threading::WaitForSingleObject;

const IMAGE_READ_GRACE: Duration = Duration::from_millis(500);

pub(super) struct ChildAutomatic {
    broker: Arc<OwnedAutomaticCapture>,
    revoke: Arc<RevocationEvent>,
    revoke_handle: u64,
    extent: [u32; 2],
    crop: Option<[i32; 4]>,
    runtime: Handle,
    requests: Option<mpsc::Receiver<AutomaticCaptureRequest>>,
    forwarding: Option<JoinHandle<()>>,
    abort_fault: watch::Sender<bool>,
}

impl ChildAutomatic {
    pub(super) fn install(
        meeting: &Meeting,
        owner: &Arc<OwnedHandle>,
        grant: AutomaticGrant,
        runtime: &Handle,
    ) -> Result<Option<Self>> {
        ensure!(
            grant.revoke != grant.credit.stop
                && grant.revoke != grant.credit.abort
                && grant.credit.stop != grant.credit.abort,
            "Invalid Windows automatic screen event handles."
        );
        // Decode the handles from the authenticated owner even when the
        // grant is obsolete. Each distinct child table entry has one owner.
        let revoke = Arc::new(unsafe { RevocationEvent::from_child_handle(grant.revoke) }?);
        let first_credit = grant.credit.serial == 1;
        let selection = grant.selection();
        let (abort_fault, _) = watch::channel(false);
        let credit = decode_credit(grant.credit, Some(abort_fault.clone()))?;
        if !first_credit
            || revoke.is_signalled()
            || upload_remaining(grant.expires_at, clock_ns()).is_none()
        {
            return Ok(None);
        }
        let session = SessionId::from_uuid(grant.session);
        let Some(epoch) = meeting.owned_automatic_epoch(session) else {
            return Ok(None);
        };
        let Some(selection) = selection else {
            return Ok(None);
        };
        let available = Arc::new({
            let revoke = Arc::clone(&revoke);
            let owner = Arc::clone(owner);
            move || {
                !revoke.is_signalled()
                    && unsafe {
                        WaitForSingleObject(super::super::panel_process::handle(&owner), 0)
                    } == WAIT_TIMEOUT
            }
        });
        let (broker, requests) = OwnedAutomaticCapture::new(grant.grant, epoch, available, credit);
        if meeting
            .enable_owned_automatic(
                session,
                epoch,
                &grant.recipient,
                selection,
                &broker,
                runtime,
            )
            .is_err()
        {
            broker.close();
            return Ok(None);
        }
        // A lock wait during installation cannot extend the panel's approval.
        // No demand has been forwarded to the owner yet.
        if upload_remaining(grant.expires_at, clock_ns()).is_none() {
            meeting.revoke_screen(runtime);
            broker.close();
            return Ok(None);
        }
        Ok(Some(Self {
            broker,
            revoke,
            revoke_handle: grant.revoke,
            extent: grant.extent,
            crop: grant.crop,
            runtime: runtime.clone(),
            requests: Some(requests),
            forwarding: None,
            abort_fault,
        }))
    }

    /// Called after the accepted observation is already queued to the common writer.
    pub(super) fn activate_forwarding(&mut self, output: mpsc::Sender<Observation>) {
        let Some(mut requests) = self.requests.take() else {
            return;
        };
        let broker = Arc::clone(&self.broker);
        self.forwarding = Some(self.runtime.spawn(async move {
            while let Some(request) = requests.recv().await {
                let Ok(slot) = output.reserve().await else {
                    break;
                };
                if !broker.is_available() {
                    break;
                }
                slot.send(Observation::AutomaticCaptureRequested(AutomaticDemand(
                    request,
                )));
            }
            broker.close();
        }));
    }

    pub(super) fn revocation(&self) -> &RevocationEvent {
        &self.revoke
    }

    pub(super) async fn wait_for_abort_fault(&self) {
        let mut fault = self.abort_fault.subscribe();
        let _ = fault.wait_for(|failed| *failed).await;
    }

    pub(super) async fn receive_result(
        active: Option<&Self>,
        reader: &mut (impl AsyncRead + Unpin),
        result: AutomaticResult,
    ) -> Result<()> {
        let AutomaticResult {
            request: AutomaticDemand(request),
            frame,
            next,
        } = result;
        if let (Some(active), Some(next)) = (active, &next) {
            ensure!(
                active.revoke_handle != next.stop && active.revoke_handle != next.abort,
                "Invalid Windows automatic screen replacement handles."
            );
        }
        let next = next
            .map(|credit| decode_credit(credit, active.map(|scope| scope.abort_fault.clone())))
            .transpose()?;
        // Even an obsolete grant may have a binary frame in transit. Complete
        // that bounded read or retire the pipe if its framing cannot be trusted.
        let png = match &frame {
            Some(frame) => Some(
                timeout(
                    IMAGE_READ_GRACE,
                    read_visual_image(reader, frame.image_bytes, MAX_IMAGE_BYTES),
                )
                .await??,
            ),
            None => None,
        };
        let Some(active) = active.filter(|active| {
            active.broker.grant() == request.grant && active.broker.is_available()
        }) else {
            return Ok(());
        };
        if let Some(next) = next {
            // A canceled request can return the next credit for this same
            // grant. The broker checks every field of the issued demand.
            let _ = active.broker.install_credit(request, next);
        }
        if let Some((frame, png)) = frame.zip(png) {
            let captured_at = frame.captured_at;
            if let Some(capture) = frame.into_capture(png, active.extent, active.crop) {
                let _ = active.broker.fulfill(request, captured_at, capture);
                return Ok(());
            }
        }
        let _ = active.broker.reject(request);
        Ok(())
    }
}

impl Drop for ChildAutomatic {
    fn drop(&mut self) {
        self.broker.close();
        if let Some(forwarding) = self.forwarding.take() {
            forwarding.abort();
        }
    }
}

fn decode_credit(
    wire: WireCredit,
    fault: Option<watch::Sender<bool>>,
) -> Result<AutomaticCaptureCredit> {
    ensure!(
        wire.stop != wire.abort,
        "Invalid Windows automatic screen credit handles."
    );
    // The owner duplicates wait-only Stop and signal-only Abort capabilities
    // into this exact authenticated child. Take each counterpart once.
    let stop = unsafe { RevocationEvent::from_child_handle(wire.stop) }?;
    let abort = unsafe { ChildAbortEvent::from_child_handle(wire.abort) }?;
    Ok(AutomaticCaptureCredit::new(
        wire.serial,
        Arc::new(move || !stop.is_signalled()),
        Arc::new(move || {
            if abort.signal().is_err() {
                if let Some(fault) = &fault {
                    fault.send_replace(true);
                }
            }
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::super::automatic_wire::AutomaticFrame;
    use super::super::wire::{read_frame, write_frame, write_visual_image};
    use super::*;
    use freely_core::{GenerationIdentity, QuestionId, SessionEpoch, VisualSnapshotId};

    #[tokio::test]
    async fn an_old_automatic_grant_drains_its_image_without_consuming_the_next_control() {
        let obsolete = AutomaticResult {
            request: AutomaticDemand(AutomaticCaptureRequest {
                grant: VisualSnapshotId::new(),
                credit: 1,
                identity: GenerationIdentity::new(SessionEpoch::new(1), QuestionId::new(), 1),
                consent_revision: 1,
                requested_at: 10,
                deadline: 20,
            }),
            frame: Some(AutomaticFrame {
                captured_at: 15,
                image_bytes: 3,
                width: 1,
                height: 1,
            }),
            next: None,
        };
        let (mut reader, mut writer) = tokio::io::duplex(64);
        write_visual_image(&mut writer, b"old", MAX_IMAGE_BYTES)
            .await
            .unwrap();
        write_frame(&mut writer, &7_u8, 32).await.unwrap();
        ChildAutomatic::receive_result(None, &mut reader, obsolete)
            .await
            .unwrap();
        assert_eq!(read_frame::<u8>(&mut reader, 32).await.unwrap(), Some(7));
    }
}
