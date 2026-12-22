//! Authenticated session child. The command reader keeps each frame alive
//! through out-of-band revocations. Only the publisher writes observations.

use super::preparation::{self, PreparedMeeting};
use super::protocol::{receive_control, valid_question, Command, COMMAND_BYTES, OBSERVATION_BYTES};
use super::{CONNECT_GRACE, CONTROL_GRACE};
use crate::windows_app::session::automatic_child::ChildAutomatic;
use crate::windows_app::session::diagnostics::Recording;
use crate::windows_app::session::observation::{
    AnswerObservation, Observation, StatusObservation, TranscriptObservation,
};
use crate::windows_app::session::process;
use crate::windows_app::session::revocation::RevocationEvent;
use crate::windows_app::session::vision::{
    upload_remaining, VisualQuestion, VisualRequest, MAX_IMAGE_BYTES,
};
use anyhow::{anyhow, ensure, Context as _, Result};
use freely_core::AudioSource;
use freely_desktop::clock::now_ns as clock_ns;
use freely_desktop::session_wire::{read_frame, read_visual_image, write_frame};
use freely_desktop::windows_session::Meeting;
use freely_llm::ImageAdmission;
use std::ffi::OsString;
use std::os::windows::io::OwnedHandle;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::runtime::{Builder, Handle};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

pub(in crate::windows_app) fn run_child(args: impl Iterator<Item = OsString>) -> Result<()> {
    let runtime = Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let (pipe, owner, owner_pid) = process::connect_child(args).await?;
        let owner = Arc::new(owner);
        let (mut reader, mut writer) = tokio::io::split(pipe);
        let Some(Command::Start(request)) =
            timeout(CONNECT_GRACE, read_frame(&mut reader, COMMAND_BYTES)).await??
        else {
            return Err(anyhow!("Expected an explicit Windows meeting start."));
        };
        let Some(prepared) =
            preparation::start(request, &owner, owner_pid, &mut reader, &mut writer).await?
        else {
            // Preparation sent its typed failure receipt. No capture was admitted.
            return Ok(());
        };
        run_meeting(prepared, owner, reader, writer).await
    })
}

async fn run_meeting(
    prepared: PreparedMeeting,
    owner: Arc<OwnedHandle>,
    reader: impl AsyncRead + Unpin,
    writer: impl AsyncWrite + Unpin,
) -> Result<()> {
    let PreparedMeeting {
        meeting,
        has_answers,
        revocation,
    } = prepared;
    let (ending, ended) = oneshot::channel();
    let (receipt_tx, receipts) = mpsc::channel(1);
    let output = publish(&meeting, writer, ended, receipts);
    let commands = CommandReader {
        meeting: &meeting,
        owner: &owner,
        runtime: Handle::current(),
        has_answers,
        speech: revocation.as_deref(),
        revoked: false,
        screen: ScreenGrant::None,
        receipts: receipt_tx,
    }
    .run(reader);
    tokio::pin!(commands, output);

    let controls = tokio::select! {
        biased;
        result = &mut commands => result,
        result = &mut output => {
            meeting.clone().stop().await?;
            return result.and(Err(anyhow!("The Windows meeting output ended before its owner.")));
        }
    };
    let session_id = meeting.slices().session_status.borrow().session_id;
    meeting.clone().stop().await?;
    controls?;
    let final_status = StatusObservation::from(&*meeting.slices().session_status.borrow());
    let diagnostics = session_id.map(Recording::take).map(Box::new);
    ending
        .send(Observation::Ended {
            status: final_status,
            diagnostics,
        })
        .map_err(|_| anyhow!("The Windows meeting acknowledgment channel closed."))?;
    output.await
}

// Only one kind of screen permission can be active at a time.
enum ScreenGrant {
    None,
    Manual(Arc<RevocationEvent>),
    Automatic(ChildAutomatic),
}

impl ScreenGrant {
    fn automatic(&self) -> Option<&ChildAutomatic> {
        match self {
            Self::Automatic(scope) => Some(scope),
            _ => None,
        }
    }

    /// Whether an approved picture's permission still stands, and with it
    /// what the answers say about it.
    fn keeps_answers(&self) -> bool {
        matches!(self, Self::Manual(event) if !event.is_signalled())
    }

    async fn wait_for_revocation(&self) {
        match self {
            Self::None => std::future::pending().await,
            Self::Manual(event) => event.wait().await,
            Self::Automatic(scope) => scope.revocation().wait().await,
        }
    }

    async fn wait_for_abort_fault(&self) {
        match self.automatic() {
            Some(scope) => scope.wait_for_abort_fault().await,
            None => std::future::pending().await,
        }
    }
}

struct CommandReader<'a> {
    meeting: &'a Meeting,
    owner: &'a Arc<OwnedHandle>,
    runtime: Handle,
    has_answers: bool,
    speech: Option<&'a RevocationEvent>,
    revoked: bool,
    screen: ScreenGrant,
    receipts: mpsc::Sender<Observation>,
}

impl CommandReader<'_> {
    fn revoke_screen(&mut self) {
        if !matches!(self.screen, ScreenGrant::None) {
            self.screen = ScreenGrant::None;
            self.meeting.revoke_screen(&self.runtime);
        }
    }

    fn revoke_speech(&mut self) {
        if !self.revoked {
            self.revoked = true;
            self.meeting.revoke_cloud_speech(&self.runtime);
        }
    }

    async fn next(&mut self, reader: &mut (impl AsyncRead + Unpin)) -> Result<Command> {
        let frame = receive_control(reader, self.speech);
        tokio::pin!(frame);
        // Dropping and recreating a partially read frame on revocation
        // would consume bytes from the middle of the next command.
        loop {
            tokio::select! {
                biased;
                () = wait_for_revocation(self.speech), if !self.revoked => self.revoke_speech(),
                () = self.screen.wait_for_revocation() => self.revoke_screen(),
                () = self.screen.wait_for_abort_fault() => {
                    return Err(anyhow!("The Windows automatic capture abort could not be signalled."));
                }
                command = &mut frame => return command?.context("The Windows meeting owner closed."),
            }
        }
    }

    async fn run(mut self, mut reader: impl AsyncRead + Unpin) -> Result<()> {
        loop {
            let command = self.next(&mut reader).await?;
            let meeting = self.meeting;
            match command {
                Command::TogglePause {
                    was_paused,
                    requested_at,
                    interruption_revision,
                } => {
                    if !was_paused {
                        self.revoke_screen();
                    }
                    meeting.pause_or_resume(
                        &self.runtime,
                        was_paused,
                        requested_at,
                        interruption_revision,
                    );
                }
                Command::ToggleSource {
                    source,
                    was_paused,
                    requested_at,
                    interruption_revision,
                } => {
                    meeting.pause_or_resume_source(
                        source,
                        was_paused,
                        requested_at,
                        interruption_revision,
                        &self.runtime,
                    );
                }
                Command::ResumeMicrophone(revision) => {
                    meeting.resume_failed_source(AudioSource::LocalUser, revision, &self.runtime);
                }
                Command::ResumeSystemAudio(revision) => {
                    meeting.resume_failed_source(AudioSource::SystemAudio, revision, &self.runtime);
                }
                Command::RevokeCloudSpeech if self.speech.is_some() => self.revoke_speech(),
                Command::QuickAction { action } if self.has_answers => {
                    meeting.quick_action(action, &self.runtime);
                }
                Command::Ask { question } if self.has_answers && valid_question(&question) => {
                    meeting.ask_question(&question, &self.runtime);
                }
                Command::StopAnswer { generation } if self.has_answers => {
                    meeting.stop_answer(generation, &self.runtime);
                }
                Command::RetryAnswer { generation } if self.has_answers => {
                    meeting.retry_text_answer(generation, &self.runtime);
                }
                Command::EditAnswer { generation, edit } if self.has_answers => {
                    meeting.edit_answer(generation, edit, &self.runtime);
                }
                Command::ReviewScreen if self.has_answers => {
                    if self.screen.keeps_answers() {
                        meeting.review_screen(&self.runtime);
                    } else {
                        self.revoke_screen();
                    }
                }
                Command::VisualQuestion(request) if self.has_answers => {
                    let id = request.id;
                    if !self.screen.keeps_answers() {
                        self.revoke_screen();
                    }
                    let approved = receive_visual_question(
                        meeting,
                        self.owner,
                        &mut reader,
                        request,
                        &self.runtime,
                    )
                    .await?;
                    let accepted = approved.is_some();
                    match approved {
                        // Withdrawing this permission withdraws the last one
                        // as well, so only this one is watched.
                        Some(event) => self.screen = ScreenGrant::Manual(event),
                        None => self.revoke_screen(),
                    }
                    self.receipts
                        .send(Observation::VisualQuestion { id, accepted })
                        .await?;
                }
                Command::EnableAutomatic(grant) if self.has_answers => {
                    let id = grant.grant;
                    self.revoke_screen();
                    let automatic =
                        ChildAutomatic::install(meeting, self.owner, grant, &self.runtime)?;
                    self.receipts
                        .send(Observation::AutomaticApproved {
                            grant: id,
                            accepted: automatic.is_some(),
                        })
                        .await?;
                    // The common writer observes approval before new requests.
                    if let Some(mut automatic) = automatic {
                        automatic.activate_forwarding(self.receipts.clone());
                        self.screen = ScreenGrant::Automatic(automatic);
                    }
                }
                Command::AutomaticResult(result) if self.has_answers => {
                    ChildAutomatic::receive_result(self.screen.automatic(), &mut reader, result)
                        .await?;
                }
                Command::ReadDiagnostics {
                    request_id,
                    session_id,
                } => {
                    if meeting.slices().session_status.borrow().session_id == Some(session_id) {
                        let recording = Recording::take(session_id);
                        // A busy observation writer must not delay End for diagnostics.
                        let _ = self.receipts.try_send(Observation::Diagnostics {
                            request_id,
                            recording: Box::new(recording),
                        });
                    }
                }
                Command::End => return Ok(()),
                _ => {
                    return Err(anyhow!(
                        "The Windows meeting owner closed or sent an invalid command."
                    ))
                }
            }
        }
    }
}

async fn receive_visual_question(
    meeting: &Meeting,
    owner: &Arc<OwnedHandle>,
    reader: &mut (impl AsyncRead + Unpin),
    request: VisualQuestion,
    runtime: &Handle,
) -> Result<Option<Arc<RevocationEvent>>> {
    // The owner duplicated two distinct handles. Never take ownership of
    // the same native handle twice, even if the frame is already stale.
    ensure!(
        request.revoke_handle != request.stop_upload_handle,
        "Invalid Windows visual cancellation handles."
    );
    let event = Arc::new(unsafe { RevocationEvent::from_child_handle(request.revoke_handle) }?);
    let stop_upload = unsafe { RevocationEvent::from_child_handle(request.stop_upload_handle) }?;
    let (action, png) = timeout(CONTROL_GRACE, async {
        let action = read_frame::<VisualRequest>(reader, COMMAND_BYTES)
            .await?
            .context("Missing Windows visual request.")?;
        let png = read_visual_image(reader, request.image_bytes, MAX_IMAGE_BYTES).await?;
        Ok::<_, anyhow::Error>((action, png))
    })
    .await??;
    if matches!(&action, VisualRequest::Question(question) if !valid_question(question))
        || event.is_signalled()
        || stop_upload.is_signalled()
    {
        return Ok(None);
    }
    let expires_at = request.expires_at;
    let checked_at = std::time::Instant::now();
    let Some(remaining) = request.remaining() else {
        return Ok(None);
    };
    let Some(frame) = request.into_preview(png) else {
        return Ok(None);
    };
    let Some(remaining) = remaining.checked_sub(checked_at.elapsed()) else {
        return Ok(None);
    };
    let available = event.admission_while_owned(owner);
    let upload: ImageAdmission = Arc::new(move || {
        !stop_upload.is_signalled() && upload_remaining(expires_at, clock_ns()).is_some()
    });
    let result = match action {
        VisualRequest::Question(question) => meeting
            .submit_owned_screen_question(frame, remaining, available, upload, &question, runtime),
        VisualRequest::Retry(generation) => meeting
            .submit_owned_screen_retry(frame, remaining, available, upload, generation, runtime),
    };
    Ok(result.is_ok().then_some(event))
}

async fn wait_for_revocation(revocation: Option<&RevocationEvent>) {
    match revocation {
        Some(event) => event.wait().await,
        None => std::future::pending().await,
    }
}

async fn publish(
    meeting: &Meeting,
    mut writer: impl AsyncWrite + Unpin,
    mut ended: oneshot::Receiver<Observation>,
    mut receipts: mpsc::Receiver<Observation>,
) -> Result<()> {
    let mut status = meeting.slices().subscribe_session_status();
    let mut transcript = meeting.slices().subscribe_transcript();
    let mut answer = meeting.slices().subscribe_answer();
    let initial = Observation::Status(StatusObservation::from(&*status.borrow_and_update()));
    write_frame(&mut writer, &initial, OBSERVATION_BYTES).await?;
    // Catch a native source update that arrived before subscriptions were installed.
    let initial = Observation::Transcript(TranscriptObservation::from(
        &*transcript.borrow_and_update(),
    ));
    write_frame(&mut writer, &initial, OBSERVATION_BYTES).await?;
    let initial = Observation::Answer(AnswerObservation::from(&*answer.borrow_and_update()));
    write_frame(&mut writer, &initial, OBSERVATION_BYTES).await?;
    loop {
        let observation = tokio::select! {
            biased;
            final_status = &mut ended => {
                write_frame(&mut writer, &final_status?, OBSERVATION_BYTES).await?;
                return Ok(());
            }
            Some(receipt) = receipts.recv() => receipt,
            ordinary = async {
                // A busy answer stream should still leave room for source and transcript updates.
                tokio::select! {
                    changed = answer.changed() => {
                        changed?;
                        Ok::<_, anyhow::Error>(Observation::Answer(AnswerObservation::from(
                            &*answer.borrow_and_update(),
                        )))
                    }
                    changed = status.changed() => {
                        changed?;
                        Ok(Observation::Status(StatusObservation::from(&*status.borrow_and_update())))
                    }
                    changed = transcript.changed() => {
                        changed?;
                        Ok(Observation::Transcript(TranscriptObservation::from(&*transcript.borrow_and_update())))
                    }
                }
            } => ordinary?,
        };
        write_frame(&mut writer, &observation, OBSERVATION_BYTES).await?;
    }
}
