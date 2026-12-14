//! Full-duplex panel side of the authenticated meeting pipe. Commands and
//! observations have independent loops so a busy feed cannot block End.

use super::protocol::{
    send_automatic_result, send_command, send_visual_question, Command, OBSERVATION_BYTES,
};
use super::supervisor::end_deadline;
use super::{Controls, OwnerState};
use crate::windows_app::session::automatic_owner::OwnerAutoResult;
use crate::windows_app::session::diagnostics::Recording;
use crate::windows_app::session::observation::{
    Observation, PreparationFailure, StatusObservation,
};
use crate::windows_app::session::process::SessionProcess;
use anyhow::{anyhow, ensure, Context as _, Result};
use freely_core::SessionPhase;
use freely_desktop::session_wire::read_frame;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
use uuid::Uuid;

pub(super) struct EndReceipt {
    pub(super) status: StatusObservation,
    pub(super) session_id: Option<Uuid>,
    pub(super) diagnostics: Option<Box<Recording>>,
}

pub(super) struct PanelPipe<'a> {
    process: &'a SessionProcess,
    state: &'a OwnerState,
    cloud: bool,
    end_sent: AtomicBool,
    end_requested: watch::Receiver<Option<Instant>>,
    revoke_requested: watch::Receiver<Option<Instant>>,
}

impl<'a> PanelPipe<'a> {
    pub(super) fn new(
        process: &'a SessionProcess,
        state: &'a OwnerState,
        cloud: bool,
        controls: &Controls,
    ) -> Self {
        Self {
            process,
            state,
            cloud,
            end_sent: AtomicBool::new(false),
            end_requested: controls.ending.clone(),
            revoke_requested: controls.revoking.clone(),
        }
    }

    pub(super) async fn exchange(
        self,
        reader: impl AsyncRead + Unpin,
        writer: impl AsyncWrite + Unpin,
        controls: Controls,
    ) -> Result<(Instant, EndReceipt)> {
        let (completed, results) = mpsc::channel(1);
        // Interrupting a partial read or write is safe only when closing the pipe.
        tokio::try_join!(
            self.send_controls(writer, controls, results),
            self.receive_observations(reader, completed),
        )
    }

    async fn send_controls(
        &self,
        mut writer: impl AsyncWrite + Unpin,
        controls: Controls,
        mut automatic_results: mpsc::Receiver<OwnerAutoResult>,
    ) -> Result<Instant> {
        let Controls {
            mut incoming,
            mut visual_incoming,
            mut automatic_incoming,
            mut stops,
            mut revoking,
            mut ending,
        } = controls;
        let OwnerState {
            automatic, visual, ..
        } = self.state;
        let process = self.process;
        loop {
            tokio::select! {
                biased;
                result = end_deadline(&mut ending) => {
                    let deadline = result?;
                    self.end_sent.store(true, Ordering::Release);
                    send_command(&mut writer, Command::End).await?;
                    return Ok(deadline);
                }
                changed = revoking.changed() => {
                    changed?;
                    let requested = revoking.borrow_and_update().is_some();
                    if requested {
                        send_command(&mut writer, Command::RevokeCloudSpeech).await?;
                    }
                }
                changed = stops.changed() => {
                    changed?;
                    let generation = *stops.borrow_and_update();
                    if let Some(generation) = generation {
                        send_command(&mut writer, Command::StopAnswer { generation }).await?;
                    }
                }
                command = incoming.recv() => {
                    let command = command.context("The Windows meeting owner closed.")?;
                    send_command(&mut writer, command).await?;
                }
                grant = automatic_incoming.recv() => {
                    let grant = grant.context("The Windows meeting owner closed.")?;
                    if let Some(grant) = automatic.duplicate_grant(grant, process)? {
                        send_command(&mut writer, Command::EnableAutomatic(grant)).await?;
                    }
                }
                pending = visual_incoming.recv() => {
                    let pending = pending.context("The Windows meeting owner closed.")?;
                    if pending.event.is_signalled() {
                        visual.accept_receipt(pending.request.id, false);
                    } else {
                        send_visual_question(&mut writer, process, pending).await?;
                    }
                }
                completed = automatic_results.recv() => {
                    let completed = completed.context("The Windows meeting owner closed.")?;
                    if let Some((result, png)) = automatic.encode_completed(completed, process).await? {
                        send_automatic_result(&mut writer, result, png).await?;
                    }
                }
            }
        }
    }

    async fn receive_observations(
        &self,
        mut reader: impl AsyncRead + Unpin,
        automatic_completed: mpsc::Sender<OwnerAutoResult>,
    ) -> Result<EndReceipt> {
        let OwnerState {
            slices,
            automatic,
            visual,
            diagnostics,
            ..
        } = self.state;
        let mut session_id = None;
        while let Some(observation) = read_frame(&mut reader, OBSERVATION_BYTES).await? {
            match observation {
                Observation::Status(status) => {
                    ensure!(
                        !status.cloud_speech_revoked()
                            || self.revoke_requested.borrow().is_some()
                            || self.end_requested.borrow().is_some(),
                        "The Windows session sent an unexpected speech revoke acknowledgment."
                    );
                    if let Some(id) = status.session_id() {
                        ensure!(
                            session_id.is_none_or(|expected| expected == id),
                            "The Windows meeting changed its session identity."
                        );
                        session_id = Some(id);
                    }
                    status.apply(slices)?;
                }
                Observation::Transcript(transcript) => transcript.apply(slices)?,
                Observation::Answer(answer) => answer.apply(slices)?,
                Observation::VisualQuestion { id, accepted } => visual.accept_receipt(id, accepted),
                Observation::AutomaticApproved { grant, accepted } => {
                    automatic.accept_receipt(grant, accepted);
                }
                Observation::AutomaticCaptureRequested(request) => {
                    automatic.accept_request(request, automatic_completed.clone())?;
                }
                Observation::PreparationFailed(
                    failure @ (PreparationFailure::SettingsChanged
                    | PreparationFailure::AnswerConnection),
                ) if !self.cloud => {
                    let status = slices.session_status.borrow();
                    ensure!(
                        status.phase == SessionPhase::Preparing
                            && status.session_id.is_none()
                            && !status.capture_started,
                        "Unexpected Windows meeting preparation failure."
                    );
                    return Err(failure.into());
                }
                Observation::Prepared | Observation::PreparationFailed(_) => {
                    return Err(anyhow!("Unexpected Windows meeting preparation receipt."));
                }
                Observation::Diagnostics {
                    request_id,
                    recording,
                } => {
                    if let Some(id) = session_id {
                        diagnostics.accept_reply(request_id, self.process.pid(), id, *recording);
                    }
                }
                Observation::Ended {
                    status,
                    diagnostics,
                } => {
                    ensure!(
                        self.end_sent.load(Ordering::Acquire) && status.is_ended(),
                        "The Windows meeting sent an unexpected end acknowledgment."
                    );
                    return Ok(EndReceipt {
                        status,
                        session_id,
                        diagnostics,
                    });
                }
            }
        }
        Err(anyhow!("The Windows meeting channel closed."))
    }
}
