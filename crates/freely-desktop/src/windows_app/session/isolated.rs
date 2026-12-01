use super::observation::{
    mark_disconnected, Observation, StatusObservation, TranscriptObservation,
};
use super::process;
use super::wire::{read_frame, write_frame};
use crate::windows_app::capture::NativeCapture;
use anyhow::{anyhow, ensure, Context as _, Result};
use freely_app::{AppStateSlices, SessionStatusSlice, TranscriptSlice};
use freely_core::SessionPhase;
use freely_desktop::windows_session::{Meeting, MeetingAnswers, MeetingContext};
use freely_platform_win::OrtProcessEngine;
use freely_storage::{
    DesktopLocalSpeechModel, DesktopSettings, DesktopSettingsStore, SystemAudioScope,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::windows::named_pipe::NamedPipeServer;
use tokio::runtime::{Builder, Handle};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{sleep, sleep_until, timeout, Instant};

pub(in crate::windows_app) use super::process::CHILD_FLAG;

const COMMAND_BYTES: usize = 512;
// The retained transcript is 2 MiB of text plus 2,000 segment records.
// JSON may encode one text byte as as many as six bytes.
const OBSERVATION_BYTES: usize = 16 * 1024 * 1024;
const CONNECT_GRACE: Duration = Duration::from_secs(5);
const CONTROL_GRACE: Duration = Duration::from_millis(500);
const END_GRACE: Duration = Duration::from_secs(2);
const FORCED_REAP_GRACE: Duration = Duration::from_secs(2);
const REAP_RETRY: Duration = Duration::from_millis(100);

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Start { revision: [u8; 32] },
    TogglePause,
    End,
}

fn application_scope(settings: &DesktopSettings) -> Option<&str> {
    let audio = &settings.preferences.audio;
    (settings.cloud_speech.is_none()
        && settings.local_answer.is_none()
        && settings.api_answer.is_none()
        && settings.custom_answer.is_none()
        && settings.chatgpt_answer.is_none()
        && settings.grok_build_answer.is_none()
        && settings.local_speech == DesktopLocalSpeechModel::Parakeet
        && audio.system_audio_enabled
        && audio.system_scope == SystemAudioScope::Application)
        .then_some(audio.application_bundle_id.as_deref())
        .flatten()
}

pub(in crate::windows_app) fn requested() -> bool {
    std::env::var_os("FREELY_SEPARATE_LOCAL_SESSION").is_some_and(|value| value == "1")
}

pub(in crate::windows_app) fn eligible(
    settings: &DesktopSettings,
    context: &MeetingContext,
) -> bool {
    application_scope(settings).is_some()
        && context.notes.is_empty()
        && context.pinned_facts.is_empty()
}

pub(super) struct IsolatedMeeting {
    slices: Arc<AppStateSlices>,
    pause: mpsc::Sender<()>,
    end: watch::Sender<Option<Instant>>,
    owner: Mutex<Option<JoinHandle<Result<()>>>>,
}

#[derive(Debug, thiserror::Error)]
#[error("The previous Windows meeting's process exit could not be confirmed.")]
pub(in crate::windows_app) struct UnconfirmedRetirement;

impl IsolatedMeeting {
    pub(super) fn start(revision: [u8; 32], runtime: &Handle) -> Self {
        let slices = Arc::new(AppStateSlices::new());
        slices.session_status.send_replace(SessionStatusSlice {
            phase: SessionPhase::Preparing,
            ..SessionStatusSlice::default()
        });
        let (pause, pauses) = mpsc::channel(1);
        let (end, ending) = watch::channel(None);
        let observations = Arc::clone(&slices);
        let owner =
            runtime.spawn(async move { supervise(revision, pauses, ending, &observations).await });
        Self {
            slices,
            pause,
            end,
            owner: Mutex::new(Some(owner)),
        }
    }

    pub(super) fn slices(&self) -> &AppStateSlices {
        &self.slices
    }

    pub(super) fn toggle_pause(&self) {
        let _ = self.pause.try_send(());
    }

    pub(super) async fn stop(&self) -> Result<()> {
        let owner = self.owner.lock().take().ok_or(UnconfirmedRetirement)?;
        self.end.send_replace(Some(Instant::now() + END_GRACE));
        owner
            .await
            .map_err(|_| UnconfirmedRetirement)?
            .map_err(|_| anyhow!("The local Windows meeting did not acknowledge a clean end."))
    }
}

async fn supervise(
    revision: [u8; 32],
    pauses: mpsc::Receiver<()>,
    ending: watch::Receiver<Option<Instant>>,
    slices: &AppStateSlices,
) -> Result<()> {
    if ending.borrow().is_some() {
        slices
            .session_status
            .send_replace(SessionStatusSlice::default());
        return Ok(());
    }
    let (pipe, process) = process::start().inspect_err(|_| mark_disconnected(slices))?;
    let mut watchdog = ending.clone();
    let completion = tokio::select! {
        result = run_owned(&process, pipe, revision, pauses, ending, slices) => result,
        result = async {
            sleep_until(end_deadline(&mut watchdog).await?).await;
            Result::<()>::Ok(())
        } => result.and(Err(anyhow!("The local Windows meeting did not stop before its deadline."))),
    };

    match completion {
        Ok(SessionCompletion::Ended(status)) => {
            status
                .apply(slices)
                .inspect_err(|_| mark_disconnected(slices))?;
            slices.transcript.send_replace(TranscriptSlice::default());
            Ok(())
        }
        Ok(SessionCompletion::CancelledBeforeStart(deadline)) => {
            force_and_confirm_retirement(&process).await;
            slices
                .session_status
                .send_replace(SessionStatusSlice::default());
            ensure!(
                Instant::now() <= deadline,
                "The Windows session did not retire in time."
            );
            Ok(())
        }
        Err(error) => {
            mark_disconnected(slices);
            force_and_confirm_retirement(&process).await;
            Err(error)
        }
    }
}

enum SessionCompletion {
    CancelledBeforeStart(Instant),
    Ended(StatusObservation),
}

async fn end_deadline(ending: &mut watch::Receiver<Option<Instant>>) -> Result<Instant> {
    (*ending.wait_for(Option::is_some).await?).context("The local Windows meeting owner closed.")
}

async fn force_and_confirm_retirement(process: &process::SessionProcess) {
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
    process: &process::SessionProcess,
    mut pipe: NamedPipeServer,
    revision: [u8; 32],
    mut pauses: mpsc::Receiver<()>,
    mut ending: watch::Receiver<Option<Instant>>,
    slices: &AppStateSlices,
) -> Result<SessionCompletion> {
    tokio::select! {
        biased;
        deadline = end_deadline(&mut ending) => {
            return Ok(SessionCompletion::CancelledBeforeStart(deadline?));
        }
        authenticated = timeout(CONNECT_GRACE, process.authenticate(&mut pipe)) => authenticated??,
    }
    let (mut reader, mut writer) = tokio::io::split(pipe);
    send_command(&mut writer, Command::Start { revision }).await?;
    let end_sent = AtomicBool::new(false);

    // Each future exclusively owns one direction of the pipe. Interrupting a
    // partially read or written frame is allowed only when closing the pipe.
    let send_controls = async {
        loop {
            tokio::select! {
                biased;
                result = end_deadline(&mut ending) => {
                    let deadline = result?;
                    end_sent.store(true, Ordering::Release);
                    send_command(&mut writer, Command::End).await?;
                    return Ok(deadline);
                }
                pause = pauses.recv() => {
                    ensure!(pause.is_some(), "The local Windows meeting owner closed.");
                    send_command(&mut writer, Command::TogglePause).await?;
                }
            }
        }
    };
    let receive_observations = async {
        while let Some(observation) = read_frame(&mut reader, OBSERVATION_BYTES).await? {
            match observation {
                Observation::Status(status) => status.apply(slices)?,
                Observation::Transcript(transcript) => transcript.apply(slices)?,
                Observation::Ended(status) => {
                    ensure!(
                        end_sent.load(Ordering::Acquire) && status.is_ended(),
                        "The local Windows meeting sent an unexpected end acknowledgment."
                    );
                    return Ok(status);
                }
            }
        }
        Err(anyhow!("The local Windows meeting channel closed."))
    };

    let (deadline, status) = tokio::try_join!(send_controls, receive_observations)?;
    let code = process.wait_for_retirement().await?;
    ensure!(code == 0, "The Windows session exited with status {code}.");
    ensure!(
        Instant::now() <= deadline,
        "The Windows session did not retire in time."
    );
    Ok(SessionCompletion::Ended(status))
}

async fn send_command(writer: &mut (impl AsyncWrite + Unpin), command: Command) -> Result<()> {
    timeout(CONTROL_GRACE, write_frame(writer, &command, COMMAND_BYTES)).await??;
    Ok(())
}

pub(in crate::windows_app) fn run_child(args: impl Iterator<Item = OsString>) -> Result<()> {
    let runtime = Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let pipe = process::connect_child(args).await?;
        let (mut reader, writer) = tokio::io::split(pipe);
        let Some(Command::Start { revision }) =
            timeout(CONNECT_GRACE, read_frame(&mut reader, COMMAND_BYTES)).await??
        else {
            return Err(anyhow!("Expected an explicit Windows meeting start."));
        };

        let directory = DesktopSettingsStore::default_directory()?;
        let store = DesktopSettingsStore::new(&directory);
        let (settings, actual_revision) = store.read_with_revision()?;
        ensure!(
            actual_revision == Some(revision),
            "Windows meeting settings changed before start."
        );
        let application =
            application_scope(&settings).context("The Windows meeting scope is unsupported.")?;
        let capture = Arc::new(NativeCapture::selected_application_only(
            application.to_owned(),
        )?);
        let engine = Arc::new(OrtProcessEngine::new(
            directory.join("Models"),
            std::env::current_exe()?,
        ));
        let handle = Handle::current();
        let meeting = Meeting::start(
            capture,
            engine,
            settings.preferences,
            MeetingAnswers::Desktop {
                local: None,
                api: None,
            },
            MeetingContext::default(),
            &handle,
        );
        run_meeting(meeting, &handle, reader, writer).await
    })
}

async fn run_meeting(
    meeting: Arc<Meeting>,
    handle: &Handle,
    mut reader: impl AsyncRead + Unpin,
    writer: impl AsyncWrite + Unpin,
) -> Result<()> {
    let (ending, ended) = oneshot::channel();
    let output = publish(&meeting, writer, ended);
    let commands = async {
        loop {
            match read_frame(&mut reader, COMMAND_BYTES).await? {
                Some(Command::TogglePause) => meeting.pause_or_resume(handle),
                Some(Command::End) => return Ok(()),
                _ => {
                    return Err(anyhow!(
                        "The Windows meeting owner closed or sent an invalid command."
                    ))
                }
            }
        }
    };
    tokio::pin!(commands, output);

    let controls = tokio::select! {
        result = &mut commands => result,
        result = &mut output => {
            meeting.clone().stop().await?;
            return result.and(Err(anyhow!("The Windows meeting output ended before its owner.")));
        }
    };
    meeting.clone().stop().await?;
    controls?;
    let final_status = StatusObservation::from(&*meeting.slices().session_status.borrow());
    ending
        .send(final_status)
        .map_err(|_| anyhow!("The Windows meeting acknowledgment channel closed."))?;
    output.await
}

async fn publish(
    meeting: &Meeting,
    mut writer: impl AsyncWrite + Unpin,
    mut ended: oneshot::Receiver<StatusObservation>,
) -> Result<()> {
    let mut status = meeting.slices().subscribe_session_status();
    let mut transcript = meeting.slices().subscribe_transcript();
    let initial = Observation::Status(StatusObservation::from(&*status.borrow_and_update()));
    write_frame(&mut writer, &initial, OBSERVATION_BYTES).await?;
    // Catch a native source update that arrived before subscriptions were installed.
    let initial = Observation::Transcript(TranscriptObservation::from(
        &*transcript.borrow_and_update(),
    ));
    write_frame(&mut writer, &initial, OBSERVATION_BYTES).await?;
    loop {
        let observation = tokio::select! {
            biased;
            final_status = &mut ended => {
                let final_frame = Observation::Ended(final_status?);
                write_frame(&mut writer, &final_frame, OBSERVATION_BYTES).await?;
                return Ok(());
            }
            changed = status.changed() => {
                changed?;
                Observation::Status(StatusObservation::from(&*status.borrow_and_update()))
            }
            changed = transcript.changed() => {
                changed?;
                Observation::Transcript(TranscriptObservation::from(&*transcript.borrow_and_update()))
            }
        };
        write_frame(&mut writer, &observation, OBSERVATION_BYTES).await?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_child_only_accepts_local_parakeet_and_selected_application_audio() {
        let mut settings = DesktopSettings::default();
        assert!(application_scope(&settings).is_none());

        settings.preferences.audio.system_audio_enabled = true;
        settings.preferences.audio.application_bundle_id = Some(r"C:\Apps\meeting.exe".into());
        assert_eq!(application_scope(&settings), Some(r"C:\Apps\meeting.exe"));

        settings.preferences.audio.system_scope = SystemAudioScope::AllSystemAudio;
        assert!(application_scope(&settings).is_none());
        settings.preferences.audio.system_scope = SystemAudioScope::Application;

        settings.local_speech = DesktopLocalSpeechModel::Whisper {
            model_id: "whisper-base-q5_1".into(),
        };
        assert!(application_scope(&settings).is_none());
    }
}
