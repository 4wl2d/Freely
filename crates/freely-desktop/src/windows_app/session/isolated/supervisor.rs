//! Panel-side Job ownership. A normal End requires both the child's receipt
//! and native process-tree exit. Every other path forces and confirms retirement
//! before releasing the workspace or allowing a new meeting to take its place.

use super::protocol::{read_preparation, send_command, Command, StartRequest};
use super::transport::PanelPipe;
use super::{
    Controls, OwnerState, PlanRetirementLate, SessionLaunchFailed, StartSettings, CONNECT_GRACE,
    END_GRACE,
};
use crate::windows_app::session::chatgpt_relay::{PlanListener, PlanOwner};
use crate::windows_app::session::cloud_consent::SpeechStart;
use crate::windows_app::session::grok::{GrokStartFailure, GrokWorkspace};
use crate::windows_app::session::observation::{
    mark_disconnected, PreparationFailure, StatusObservation,
};
use crate::windows_app::session::process::{self, SessionProcess};
use anyhow::{anyhow, ensure, Context as _, Result};
use freely_app::{AnswerSlice, AppStateSlices, SessionStatusSlice, TranscriptSlice};
use freely_core::SessionPhase;
use std::time::Duration;
use tokio::io::AsyncRead;
use tokio::net::windows::named_pipe::NamedPipeServer;
use tokio::sync::watch;
use tokio::time::{sleep, sleep_until, timeout, timeout_at, Instant};
use uuid::Uuid;

// DesktopGrokBuild bounds the native catalog probe to 20 seconds.
const GROK_PREPARE_GRACE: Duration = Duration::from_secs(25);
const FORCED_REAP_GRACE: Duration = Duration::from_secs(2);
const REAP_RETRY: Duration = Duration::from_millis(100);

enum SessionCompletion {
    CancelledBeforeStart(Instant),
    RevokedBeforeStart,
    Ended(StatusObservation),
}

pub(super) async fn supervise(
    start: StartSettings,
    workspace: Option<GrokWorkspace>,
    mut plan: Option<PlanOwner>,
    controls: Controls,
    state: &OwnerState,
) -> Result<()> {
    let slices = &state.slices;
    if controls.ending.borrow().is_some() {
        slices
            .session_status
            .send_replace(SessionStatusSlice::default());
        return workspace
            .map_or(Ok(()), GrokWorkspace::remove)
            .map_err(Into::into);
    }
    if controls.revoking.borrow().is_some() {
        publish_revoked(slices);
        return workspace
            .map_or(Ok(()), GrokWorkspace::remove)
            .map_err(Into::into);
    }
    let (pipe, process) = match process::start() {
        Ok(owned) => owned,
        Err(error) => {
            // The panel recognizes a failed launch by an idle status with
            // no session ID. Publish it atomically with withdrawn permission.
            let result = publish_completion(
                slices,
                Err(error.context(SessionLaunchFailed)),
                matches!(start.speech, SpeechStart::ConfirmedCloud { .. }),
            );
            if let Some(workspace) = workspace {
                workspace.remove()?;
            }
            return result;
        }
    };
    let mut watchdog = controls.ending.clone();
    let ending = controls.ending.clone();
    let mut ending_during_revoke = controls.ending.clone();
    let mut revoke_watchdog = controls.revoking.clone();
    let mut revoked = slices.subscribe_session_status();
    let completion = tokio::select! {
        result = run_owned(
            &process,
            pipe,
            start,
            controls,
            state,
            workspace.as_ref().map(GrokWorkspace::id),
            plan.as_mut(),
        ) => result,
        result = enforce_end_deadline(&mut watchdog) => result,
        result = async {
            let deadline = end_deadline(&mut revoke_watchdog).await?;
            wait_for_revocation_or_end(deadline, &mut revoked, &mut ending_during_revoke).await?;
            std::future::pending::<Result<SessionCompletion>>().await
        } => result,
    };

    state.automatic.revoke();
    if let Some(plan) = &plan {
        plan.admission().close();
    }
    if completion
        .as_ref()
        .is_err_and(|error| !error.is::<PreparationFailure>())
    {
        mark_disconnected(slices);
    }
    if !matches!(&completion, Ok(SessionCompletion::Ended(_))) {
        force_and_confirm_retirement(&process).await;
    }
    let plan_cleanup = if let Some(plan) = plan.as_mut() {
        let deadline = ending
            .borrow()
            .unwrap_or_else(|| Instant::now() + END_GRACE);
        plan.retire(deadline).await
    } else {
        Ok(true)
    };
    let completion = reconcile_plan(completion, plan_cleanup, slices);
    // A verified Job retirement is a prerequisite for removing this directory.
    let cleanup = workspace.map_or(Ok(()), GrokWorkspace::remove);
    let revoked = revoke_watchdog.borrow().is_some();
    let result = publish_completion(slices, completion, revoked);
    cleanup.map_err(Into::into).and(result)
}

fn reconcile_plan(
    completion: Result<SessionCompletion>,
    plan_cleanup: Result<bool>,
    slices: &AppStateSlices,
) -> Result<SessionCompletion> {
    match (completion, plan_cleanup) {
        (Ok(_), Ok(false)) => {
            mark_disconnected(slices);
            Err(PlanRetirementLate.into())
        }
        (Ok(_), Err(_)) => {
            mark_disconnected(slices);
            Err(anyhow!(
                "The ChatGPT plan transport did not retire cleanly."
            ))
        }
        (completion, _) => completion,
    }
}

fn publish_completion(
    slices: &AppStateSlices,
    completion: Result<SessionCompletion>,
    revoked: bool,
) -> Result<()> {
    match completion {
        Ok(SessionCompletion::Ended(status)) => status
            .apply(slices)
            .inspect_err(|_| mark_disconnected(slices))
            .map(|()| {
                slices.transcript.send_replace(TranscriptSlice::default());
                slices.answer.send_replace(AnswerSlice::default());
            })
            .map_err(Into::into),
        Ok(SessionCompletion::CancelledBeforeStart(deadline)) => {
            slices
                .session_status
                .send_replace(SessionStatusSlice::default());
            if Instant::now() <= deadline {
                Ok(())
            } else {
                Err(anyhow!("The Windows session did not retire in time."))
            }
        }
        Ok(SessionCompletion::RevokedBeforeStart) => {
            publish_revoked(slices);
            Ok(())
        }
        Err(error) if error.is::<PreparationFailure>() || error.is::<SessionLaunchFailed>() => {
            slices.session_status.send_replace(SessionStatusSlice {
                cloud_speech_revoked: revoked,
                error: Some(error.to_string()),
                ..SessionStatusSlice::default()
            });
            Err(error)
        }
        Err(error) => {
            if revoked {
                // A failed process is already disconnected. Keep its terminal
                // phase and error instead of presenting a resumable pause.
                slices
                    .session_status
                    .send_modify(|status| status.cloud_speech_revoked = true);
            }
            Err(error)
        }
    }
}

fn publish_revoked(slices: &AppStateSlices) {
    slices.session_status.send_modify(|status| {
        status.phase = SessionPhase::Paused;
        status.preparation_stage = None;
        status.cloud_speech_revoked = true;
    });
}

pub(super) async fn end_deadline(ending: &mut watch::Receiver<Option<Instant>>) -> Result<Instant> {
    (*ending.wait_for(Option::is_some).await?).context("The Windows meeting owner closed.")
}

async fn enforce_end_deadline(
    ending: &mut watch::Receiver<Option<Instant>>,
) -> Result<SessionCompletion> {
    let mut deadline = end_deadline(ending).await?;
    loop {
        tokio::select! {
            biased;
            _ = sleep_until(deadline) => break,
            // A failed native revoke can shorten an End already in progress.
            // If the panel drops its sender, keep the last confirmed deadline.
            Ok(()) = ending.changed() => {
                if let Some(next) = *ending.borrow_and_update() {
                    deadline = deadline.min(next);
                }
            }
        }
    }
    Err(anyhow!(
        "The Windows meeting did not stop before its deadline."
    ))
}

async fn wait_for_revocation_or_end(
    deadline: Instant,
    status: &mut watch::Receiver<SessionStatusSlice>,
    ending: &mut watch::Receiver<Option<Instant>>,
) -> Result<()> {
    let receipt = tokio::select! {
        biased;
        end = end_deadline(ending) => {
            end?;
            return Ok(());
        }
        receipt = timeout_at(deadline, status.wait_for(|status| status.cloud_speech_revoked)) => {
            receipt
        }
    };
    // End uses the same signalled event and owns the deadline for the session
    // acknowledgment and Job retirement. It may supersede a standalone receipt.
    if ending.borrow().is_none() {
        receipt.context("Cloud speech did not stop before its deadline.")??;
    }
    Ok(())
}

async fn force_and_confirm_retirement(process: &SessionProcess) {
    // Retain the exact process and Job after terminating them. Both signal
    // only after the kernel has had time to finish pending I/O and reap workers.
    loop {
        let _ = process.request_termination();
        if matches!(
            timeout(FORCED_REAP_GRACE, process.wait_for_retirement()).await,
            Ok(Ok(_))
        ) {
            return;
        }
        // Failure to query the Job also prevents a subsequent Start. Keep the
        // handles and retry rather than releasing the profile to a new owner.
        sleep(REAP_RETRY).await;
    }
}

async fn run_owned(
    process: &SessionProcess,
    mut pipe: NamedPipeServer,
    start: StartSettings,
    mut controls: Controls,
    state: &OwnerState,
    grok_workspace: Option<Uuid>,
    mut plan: Option<&mut PlanOwner>,
) -> Result<SessionCompletion> {
    let Controls {
        ending, revoking, ..
    } = &mut controls;
    tokio::select! {
        biased;
        deadline = end_deadline(ending) => {
            return Ok(SessionCompletion::CancelledBeforeStart(deadline?));
        }
        deadline = end_deadline(revoking) => {
            deadline?;
            return Ok(SessionCompletion::RevokedBeforeStart);
        }
        authenticated = timeout(CONNECT_GRACE, process.authenticate(&mut pipe)) => authenticated??,
    }
    let (mut reader, mut writer) = tokio::io::split(pipe);
    let revoke_handle = state
        .revocation_event
        .as_ref()
        .map(|event| event.duplicate_for_child(process))
        .transpose()?;
    let listener = plan
        .is_some()
        .then(PlanListener::bind)
        .transpose()
        .map_err(|_| PreparationFailure::AnswerConnection)?;
    let uses_plan = listener.is_some();
    let admission = start.admission;
    admission.check()?;
    let request = StartRequest {
        revision: start.revision,
        speech: start.speech,
        transcription_only: start.transcription_only,
        revoke_handle,
        context: start.context,
        grok_workspace,
        plan_nonce: listener
            .as_ref()
            .map(|listener| listener.nonce().to_owned()),
    };
    let cloud = request.uses_cloud();
    if request.needs_explicit_begin() {
        let grace = if grok_workspace.is_some() {
            GROK_PREPARE_GRACE
        } else {
            CONNECT_GRACE
        };
        let prepare = async {
            send_command(&mut writer, Command::Start(request)).await?;
            if let (Some(plan), Some(listener)) = (plan.as_deref_mut(), listener) {
                return read_preparation_with_plan(&mut reader, plan.prepare(listener, process))
                    .await;
            }
            read_preparation(&mut reader).await
        };
        tokio::select! {
            biased;
            deadline = end_deadline(ending) => {
                return Ok(SessionCompletion::CancelledBeforeStart(deadline?));
            }
            deadline = end_deadline(revoking) => {
                deadline?;
                return Ok(SessionCompletion::RevokedBeforeStart);
            }
            prepared = timeout(grace, prepare) => match prepared {
                Ok(receipt) => receipt?,
                Err(_) if grok_workspace.is_some() => {
                    return Err(PreparationFailure::GrokBuild(GrokStartFailure::Unavailable).into());
                }
                Err(_) if uses_plan => return Err(PreparationFailure::AnswerConnection.into()),
                Err(error) => return Err(error.into()),
            },
        }
        // Check again before sending the first capture-admission command.
        if revoking.borrow().is_some() {
            return Ok(SessionCompletion::RevokedBeforeStart);
        }
        if let Some(deadline) = *ending.borrow() {
            return Ok(SessionCompletion::CancelledBeforeStart(deadline));
        }
        tokio::select! {
            biased;
            deadline = end_deadline(ending) => {
                deadline?;
                // A partial write cannot be reused and may have reached the
                // child. Require forced retirement instead of a clean End.
                return Err(anyhow!("The Windows meeting admission was cancelled."));
            }
            deadline = end_deadline(revoking) => {
                deadline?;
                return Err(anyhow!("Cloud audio admission was revoked."));
            }
            admitted = async {
                admission.check()?;
                if let Some(plan) = &plan {
                    if !plan.begin()? {
                        return Ok(false);
                    }
                }
                send_command(&mut writer, Command::BeginPreparedSession).await?;
                Ok::<bool, anyhow::Error>(true)
            } => {
                if !admitted? {
                    if let Some(deadline) = *ending.borrow() {
                        return Ok(SessionCompletion::CancelledBeforeStart(deadline));
                    }
                    return Err(PreparationFailure::AnswerConnection.into());
                }
            },
        }
    } else {
        send_command(&mut writer, Command::Start(request)).await?;
    }
    // The session process keeps its own watch until End.
    drop(admission);
    let (deadline, receipt) = PanelPipe::new(process, state, cloud, &controls)
        .exchange(&mut reader, &mut writer, controls)
        .await?;
    let code = process.wait_for_retirement().await?;
    ensure!(code == 0, "The Windows session exited with status {code}.");
    ensure!(
        Instant::now() <= deadline,
        "The Windows session did not retire in time."
    );
    if let (Some(session_id), Some(recording)) = (receipt.session_id, receipt.diagnostics) {
        state
            .diagnostics
            .retain_after_child_end(process.pid(), session_id, *recording);
    }
    Ok(SessionCompletion::Ended(receipt.status))
}

async fn read_preparation_with_plan(
    reader: &mut (impl AsyncRead + Unpin),
    relay: impl std::future::Future<Output = Result<()>>,
) -> Result<()> {
    let receipt = read_preparation(reader);
    tokio::pin!(receipt, relay);
    // The child can reject an old settings revision before it opens the plan pipe.
    let (prepared, connected) = tokio::select! {
        biased;
        prepared = &mut receipt => {
            if prepared.as_ref().is_err_and(|error| error.is::<PreparationFailure>()) {
                return prepared;
            }
            (prepared, relay.await)
        }
        connected = &mut relay => (receipt.await, connected),
    };
    match prepared {
        Err(error) if error.is::<PreparationFailure>() => Err(error),
        prepared => connected
            .map_err(|_| PreparationFailure::AnswerConnection.into())
            .and(prepared),
    }
}

#[cfg(test)]
mod tests {
    use super::super::protocol::{send_preparation_failure, COMMAND_BYTES};
    use super::super::CONTROL_GRACE;
    use super::*;

    #[test]
    fn a_cloud_launch_failure_is_idle_and_cannot_be_mistaken_for_a_pause() {
        let slices = AppStateSlices::new();
        slices.session_status.send_replace(SessionStatusSlice {
            phase: SessionPhase::Preparing,
            preparation_stage: Some("Preparing".into()),
            ..SessionStatusSlice::default()
        });
        let failed = anyhow!("private launch details").context(SessionLaunchFailed);
        assert!(publish_completion(&slices, Err(failed), true).is_err());
        let status = slices.session_status.borrow();
        assert_eq!(status.phase, SessionPhase::Idle);
        assert!(status.cloud_speech_revoked);
        assert!(!status.capture_started);
        assert!(status.session_id.is_none());
        assert!(status.preparation_stage.is_none());
        assert_eq!(status.error, Some(SessionLaunchFailed.to_string()));
    }

    #[tokio::test]
    async fn a_failed_revoke_shortens_an_existing_end_deadline() {
        let (end, mut ending) = watch::channel(Some(Instant::now() + Duration::from_secs(60)));
        let watchdog = enforce_end_deadline(&mut ending);
        tokio::pin!(watchdog);
        tokio::select! {
            biased;
            _ = &mut watchdog => panic!("the original deadline is still in the future"),
            _ = std::future::ready(()) => {}
        }
        end.send_replace(Some(Instant::now()));
        assert!(timeout(Duration::from_secs(2), watchdog)
            .await
            .unwrap()
            .is_err());
    }

    #[tokio::test]
    async fn end_supersedes_a_revocation_deadline_without_a_standalone_receipt() {
        let (end, mut ending) = watch::channel(None);
        let (_publish, mut status) = watch::channel(SessionStatusSlice::default());
        let expired = Instant::now() - Duration::from_secs(1);
        assert!(
            wait_for_revocation_or_end(expired, &mut status, &mut ending)
                .await
                .is_err()
        );

        end.send_replace(Some(Instant::now() + END_GRACE));
        assert!(
            wait_for_revocation_or_end(expired, &mut status, &mut ending)
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn a_stale_settings_receipt_does_not_wait_for_the_unopened_plan_relay() {
        let (mut child, mut owner) = tokio::io::duplex(COMMAND_BYTES + 16);
        send_preparation_failure(&mut child, PreparationFailure::SettingsChanged)
            .await
            .unwrap();
        let error = timeout(
            CONTROL_GRACE,
            read_preparation_with_plan(&mut owner, std::future::pending()),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(
            error.downcast_ref::<PreparationFailure>(),
            Some(&PreparationFailure::SettingsChanged)
        );
    }
}
