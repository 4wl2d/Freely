//! Bounded, ordered commands for one authenticated session. Images follow
//! their metadata immediately. Cancellation mid-frame retires the whole pipe.

use super::{CONNECT_GRACE, CONTROL_GRACE};
use crate::windows_app::session::automatic_wire::{AutomaticGrant, AutomaticResult};
use crate::windows_app::session::cloud_consent::SpeechStart;
use crate::windows_app::session::observation::{Observation, PreparationFailure};
use crate::windows_app::session::process::SessionProcess;
use crate::windows_app::session::revocation::RevocationEvent;
use crate::windows_app::session::vision::{PendingVisual, VisualQuestion, MAX_IMAGE_BYTES};
use crate::windows_app::session::wire_types::WireQuickAction;
use crate::windows_app::text_field::valid_meeting_context;
use anyhow::{anyhow, ensure, Result};
use freely_app::QuickAction;
use freely_core::{AudioSource, GenerationId};
use freely_desktop::session_wire::{read_frame, write_frame, write_visual_image};
use freely_desktop::windows_session::MeetingContext;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::timeout;
use uuid::Uuid;

const QUESTION_BYTES: usize = crate::windows_app::text_field::MAX_QUESTION_BYTES;
// A JSON string can encode an accepted question byte as two escaped bytes.
pub(super) const COMMAND_BYTES: usize = 2 * QUESTION_BYTES + 512;
// The retained transcript is 2 MiB of text plus 2,000 segment records.
// JSON may encode one text byte as as many as six bytes.
pub(super) const OBSERVATION_BYTES: usize = 16 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StartRequest {
    pub(super) revision: [u8; 32],
    pub(super) speech: SpeechStart,
    pub(super) transcription_only: bool,
    pub(super) revoke_handle: Option<u64>,
    pub(super) context: MeetingContext,
    pub(super) grok_workspace: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) plan_nonce: Option<String>,
}

impl StartRequest {
    pub(super) fn uses_cloud(&self) -> bool {
        matches!(self.speech, SpeechStart::ConfirmedCloud { .. })
    }

    /// These connections resolve credentials or a plan before admitting audio.
    /// Both endpoints must agree about the extra Prepared/Begin round trip.
    pub(super) fn needs_explicit_begin(&self) -> bool {
        self.uses_cloud() || self.grok_workspace.is_some() || self.plan_nonce.is_some()
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Command {
    Start(StartRequest),
    BeginPreparedSession,
    RevokeCloudSpeech,
    TogglePause {
        was_paused: bool,
        requested_at: Option<u64>,
        interruption_revision: u64,
    },
    ToggleSource {
        source: AudioSource,
        was_paused: bool,
        requested_at: Option<u64>,
        interruption_revision: u64,
    },
    ResumeMicrophone(u64),
    ResumeSystemAudio(u64),
    QuickAction {
        #[serde(with = "WireQuickAction")]
        action: QuickAction,
    },
    Ask {
        question: String,
    },
    StopAnswer {
        generation: GenerationId,
    },
    RetryAnswer {
        generation: GenerationId,
    },
    EditAnswer {
        generation: GenerationId,
        edit: freely_app::AnswerEdit,
    },
    ReviewScreen,
    VisualQuestion(VisualQuestion),
    EnableAutomatic(AutomaticGrant),
    AutomaticResult(AutomaticResult),
    ReadDiagnostics {
        request_id: Uuid,
        session_id: Uuid,
    },
    End,
}

pub(super) fn valid_question(question: &str) -> bool {
    !question.trim().is_empty()
        && question.len() <= QUESTION_BYTES
        && question
            .chars()
            .all(|character| !character.is_control() || character == '\n')
}

pub(super) fn validate_context(context: &MeetingContext) -> Result<()> {
    ensure!(
        valid_meeting_context(&context.notes, &context.pinned_facts),
        "The temporary Windows meeting context is invalid."
    );
    Ok(())
}

pub(super) async fn send_command(
    writer: &mut (impl AsyncWrite + Unpin),
    command: Command,
) -> Result<()> {
    timeout(CONTROL_GRACE, write_frame(writer, &command, COMMAND_BYTES)).await??;
    Ok(())
}

pub(super) async fn send_visual_question(
    writer: &mut (impl AsyncWrite + Unpin),
    process: &SessionProcess,
    pending: PendingVisual,
) -> Result<()> {
    let PendingVisual {
        mut request,
        action,
        png,
        event,
        stop_upload,
    } = pending;
    request.revoke_handle = event.duplicate_for_child(process)?;
    request.stop_upload_handle = stop_upload.duplicate_for_child(process)?;
    timeout(CONTROL_GRACE, async {
        write_frame(writer, &Command::VisualQuestion(request), COMMAND_BYTES).await?;
        write_frame(writer, &action, COMMAND_BYTES).await?;
        write_visual_image(writer, &png, MAX_IMAGE_BYTES).await
    })
    .await??;
    Ok(())
}

pub(super) async fn send_automatic_result(
    writer: &mut (impl AsyncWrite + Unpin),
    result: AutomaticResult,
    png: Option<Vec<u8>>,
) -> Result<()> {
    ensure!(
        result.frame.as_ref().map(|frame| frame.image_bytes) == png.as_ref().map(Vec::len),
        "Invalid Windows automatic capture reply."
    );
    timeout(CONTROL_GRACE, async {
        write_frame(writer, &Command::AutomaticResult(result), COMMAND_BYTES).await?;
        if let Some(png) = png {
            write_visual_image(writer, &png, MAX_IMAGE_BYTES).await?;
        }
        Ok::<_, std::io::Error>(())
    })
    .await??;
    Ok(())
}

pub(super) async fn read_preparation(reader: &mut (impl AsyncRead + Unpin)) -> Result<()> {
    match read_frame(reader, COMMAND_BYTES).await? {
        Some(Observation::Prepared) => Ok(()),
        Some(Observation::PreparationFailed(error)) => Err(error.into()),
        _ => Err(anyhow!(
            "The Windows session did not prepare the selected connections."
        )),
    }
}

pub(super) async fn await_admission(
    reader: &mut (impl AsyncRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
    event: Option<&RevocationEvent>,
) -> Result<()> {
    ensure!(
        !event.is_some_and(RevocationEvent::is_signalled),
        "Cloud audio admission was revoked."
    );
    timeout(
        CONTROL_GRACE,
        write_frame(writer, &Observation::Prepared, COMMAND_BYTES),
    )
    .await??;
    ensure!(
        matches!(
            timeout(CONNECT_GRACE, read_frame(reader, COMMAND_BYTES)).await??,
            Some(Command::BeginPreparedSession)
        ) && !event.is_some_and(RevocationEvent::is_signalled),
        "The Windows owner did not start the prepared meeting."
    );
    Ok(())
}

pub(super) async fn send_preparation_failure(
    writer: &mut (impl AsyncWrite + Unpin),
    failure: PreparationFailure,
) -> Result<()> {
    timeout(
        CONTROL_GRACE,
        write_frame(
            writer,
            &Observation::PreparationFailed(failure),
            COMMAND_BYTES,
        ),
    )
    .await??;
    Ok(())
}

pub(super) async fn receive_control(
    reader: &mut (impl AsyncRead + Unpin),
    revocation: Option<&RevocationEvent>,
) -> Result<Option<Command>> {
    let command = read_frame(reader, COMMAND_BYTES).await?;
    if matches!(
        command,
        Some(
            Command::TogglePause { .. }
                | Command::ToggleSource { .. }
                | Command::ResumeMicrophone(_)
                | Command::ResumeSystemAudio(_)
        )
    ) && revocation.is_some_and(RevocationEvent::is_signalled)
    {
        return Ok(Some(Command::RevokeCloudSpeech));
    }
    Ok(command)
}

#[cfg(test)]
mod tests;
