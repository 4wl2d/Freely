use super::build_speech_engine;
use super::observation::{
    mark_disconnected, AnswerObservation, Observation, StatusObservation, TranscriptObservation,
};
use super::process;
use super::wire::{read_frame, write_frame};
use crate::windows_app::capture::NativeCapture;
use anyhow::{anyhow, ensure, Context as _, Result};
use freely_app::{AnswerSlice, AppStateSlices, QuickAction, SessionStatusSlice, TranscriptSlice};
use freely_core::{GenerationId, SessionPhase};
use freely_desktop::local_speech::{ResolvedLocalSpeech, WHISPER_ENGINE_LINKED};
use freely_desktop::windows_session::{Meeting, MeetingAnswers, MeetingContext};
use freely_platform_win::wasapi_loopback::ParentProcessExclusion;
use freely_storage::{
    local_answer_origin, valid_local_model_id, DesktopLocalSpeechModel, DesktopSettings,
    DesktopSettingsStore, SystemAudioScope,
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

const QUESTION_BYTES: usize = crate::windows_app::text_field::MAX_QUESTION_BYTES;
// A JSON string can encode an accepted question byte as two escaped bytes.
const COMMAND_BYTES: usize = 2 * QUESTION_BYTES + 512;
const COMMAND_QUEUE: usize = 4;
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
    Start {
        revision: [u8; 32],
    },
    TogglePause {
        was_paused: bool,
        requested_at: Option<u64>,
    },
    ResumeMicrophone,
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
    End,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "QuickAction", rename_all = "snake_case")]
enum WireQuickAction {
    Hint,
    Say,
    Clarify,
    Summary,
}

fn valid_question(question: &str) -> bool {
    !question.trim().is_empty()
        && question.len() <= QUESTION_BYTES
        && question
            .chars()
            .all(|character| !character.is_control() || character == '\n')
}

#[derive(Debug, PartialEq, Eq)]
enum CaptureScope<'a> {
    Application(&'a str),
    AllSystemAudio,
}

fn capture_scope(settings: &DesktopSettings) -> Option<CaptureScope<'_>> {
    let audio = &settings.preferences.audio;
    let local_session = settings.cloud_speech.is_none()
        && settings.local_answer.as_ref().is_none_or(|local| {
            local_answer_origin(&local.endpoint).is_some() && valid_local_model_id(&local.model)
        })
        && settings.api_answer.is_none()
        && settings.custom_answer.is_none()
        && settings.chatgpt_answer.is_none()
        && settings.grok_build_answer.is_none()
        && (WHISPER_ENGINE_LINKED || settings.local_speech == DesktopLocalSpeechModel::Parakeet);
    if !local_session || !audio.system_audio_enabled {
        return None;
    }
    match audio.system_scope {
        SystemAudioScope::Application => audio
            .application_bundle_id
            .as_deref()
            .map(CaptureScope::Application),
        SystemAudioScope::AllSystemAudio => Some(CaptureScope::AllSystemAudio),
    }
}

pub(in crate::windows_app) fn requested() -> bool {
    std::env::var_os("FREELY_SEPARATE_LOCAL_SESSION").is_some_and(|value| value == "1")
}

pub(in crate::windows_app) fn eligible(
    settings: &DesktopSettings,
    context: &MeetingContext,
) -> bool {
    capture_scope(settings).is_some() && context.notes.is_empty() && context.pinned_facts.is_empty()
}

pub(super) struct IsolatedMeeting {
    slices: Arc<AppStateSlices>,
    commands: mpsc::Sender<Command>,
    answer_stop: watch::Sender<Option<GenerationId>>,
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
        let (commands, incoming) = mpsc::channel(COMMAND_QUEUE);
        let (answer_stop, stops) = watch::channel(None);
        let (end, ending) = watch::channel(None);
        let observations = Arc::clone(&slices);
        let owner = runtime.spawn(async move {
            supervise(revision, incoming, stops, ending, &observations).await
        });
        Self {
            slices,
            commands,
            answer_stop,
            end,
            owner: Mutex::new(Some(owner)),
        }
    }

    pub(super) fn slices(&self) -> &AppStateSlices {
        &self.slices
    }

    pub(super) fn toggle_pause(&self, was_paused: bool, requested_at: Option<u64>) {
        self.queue(Command::TogglePause {
            was_paused,
            requested_at,
        });
    }

    pub(super) fn resume_failed_microphone(&self) {
        self.queue(Command::ResumeMicrophone);
    }

    pub(super) fn quick_action(&self, action: QuickAction) {
        self.queue(Command::QuickAction { action });
    }

    pub(super) fn ask_question(&self, question: &str) {
        if valid_question(question) {
            self.queue(Command::Ask {
                question: question.to_owned(),
            });
        }
    }

    pub(super) fn stop_answer(&self, generation: GenerationId) {
        self.answer_stop.send_replace(Some(generation));
    }

    pub(super) fn retry_answer(&self, generation: GenerationId) {
        self.queue(Command::RetryAnswer { generation });
    }

    fn queue(&self, command: Command) {
        if matches!(
            self.commands.try_send(command),
            Err(mpsc::error::TrySendError::Full(_))
        ) {
            self.slices.session_status.send_modify(|status| {
                status.error = Some("The local meeting is busy. Try again.".into());
            });
        }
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
    incoming: mpsc::Receiver<Command>,
    stops: watch::Receiver<Option<GenerationId>>,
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
        result = run_owned(&process, pipe, revision, incoming, stops, ending, slices) => result,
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
            slices.answer.send_replace(AnswerSlice::default());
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
    mut incoming: mpsc::Receiver<Command>,
    mut stops: watch::Receiver<Option<GenerationId>>,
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
                changed = stops.changed() => {
                    changed?;
                    let generation = *stops.borrow_and_update();
                    if let Some(generation) = generation {
                        send_command(&mut writer, Command::StopAnswer { generation }).await?;
                    }
                }
                command = incoming.recv() => {
                    let command = command.context("The local Windows meeting owner closed.")?;
                    send_command(&mut writer, command).await?;
                }
            }
        }
    };
    let receive_observations = async {
        while let Some(observation) = read_frame(&mut reader, OBSERVATION_BYTES).await? {
            match observation {
                Observation::Status(status) => status.apply(slices)?,
                Observation::Transcript(transcript) => transcript.apply(slices)?,
                Observation::Answer(answer) => answer.apply(slices)?,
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
        let (pipe, owner, owner_pid) = process::connect_child(args).await?;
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
        let scope =
            capture_scope(&settings).context("The Windows meeting scope is unsupported.")?;
        let capture = Arc::new(match scope {
            CaptureScope::Application(application) => {
                NativeCapture::selected_application_only(application.to_owned())?
            }
            CaptureScope::AllSystemAudio => {
                let parent = ParentProcessExclusion::from_authenticated_parent(owner, owner_pid)
                    .context("Could not verify the Windows system audio exclusion.")?;
                NativeCapture::all_system_excluding_parent(parent)
            }
        });
        let models_root = directory.join("Models");
        let installation =
            ResolvedLocalSpeech::resolve_windows(&settings.local_speech, &models_root)?;
        let engine = build_speech_engine(
            &installation,
            &models_root,
            &std::env::current_exe()?,
            &settings.preferences.audio.speech_language,
        )?;
        let handle = Handle::current();
        let has_answers = settings.local_answer.is_some();
        let meeting = Meeting::start(
            capture,
            engine,
            settings.preferences,
            MeetingAnswers::Desktop {
                local: settings.local_answer,
                api: None,
            },
            MeetingContext::default(),
            &handle,
        )?;
        run_meeting(meeting, &handle, has_answers, reader, writer).await
    })
}

async fn run_meeting(
    meeting: Arc<Meeting>,
    handle: &Handle,
    has_answers: bool,
    mut reader: impl AsyncRead + Unpin,
    writer: impl AsyncWrite + Unpin,
) -> Result<()> {
    let (ending, ended) = oneshot::channel();
    let output = publish(&meeting, writer, ended);
    let commands = async {
        loop {
            match read_frame(&mut reader, COMMAND_BYTES).await? {
                Some(Command::TogglePause {
                    was_paused,
                    requested_at,
                }) => {
                    meeting.pause_or_resume(handle, was_paused, requested_at);
                }
                Some(Command::ResumeMicrophone) => meeting.resume_failed_microphone(handle),
                Some(Command::QuickAction { action }) if has_answers => {
                    meeting.quick_action(action, handle);
                }
                Some(Command::Ask { question }) if has_answers && valid_question(&question) => {
                    meeting.ask_question(&question, handle);
                }
                Some(Command::StopAnswer { generation }) if has_answers => {
                    meeting.stop_answer(generation, handle);
                }
                Some(Command::RetryAnswer { generation }) if has_answers => {
                    meeting.retry_text_answer(generation, handle);
                }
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
                let final_frame = Observation::Ended(final_status?);
                write_frame(&mut writer, &final_frame, OBSERVATION_BYTES).await?;
                return Ok(());
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use freely_storage::{LocalAnswerProfile, LocalAnswerSettings};

    #[test]
    fn the_child_requires_linked_local_speech_and_an_explicit_system_audio_scope() {
        let mut settings = DesktopSettings::default();
        assert!(capture_scope(&settings).is_none());

        settings.preferences.audio.system_audio_enabled = true;
        assert!(capture_scope(&settings).is_none());
        settings.preferences.audio.application_bundle_id = Some(r"C:\Apps\meeting.exe".into());
        assert_eq!(
            capture_scope(&settings),
            Some(CaptureScope::Application(r"C:\Apps\meeting.exe"))
        );

        settings.preferences.audio.system_scope = SystemAudioScope::AllSystemAudio;
        assert_eq!(capture_scope(&settings), Some(CaptureScope::AllSystemAudio));
        settings.preferences.audio.system_audio_enabled = false;
        assert!(capture_scope(&settings).is_none());
        settings.preferences.audio.system_audio_enabled = true;
        settings.preferences.audio.system_scope = SystemAudioScope::Application;

        settings.local_speech = DesktopLocalSpeechModel::Whisper {
            model_id: "whisper-base-q5_1".into(),
        };
        assert_eq!(capture_scope(&settings).is_some(), WHISPER_ENGINE_LINKED);
    }

    #[test]
    fn the_child_admits_only_the_selected_loopback_answer_origin() {
        let mut settings = DesktopSettings::default();
        settings.preferences.audio.system_audio_enabled = true;
        settings.preferences.audio.application_bundle_id = Some(r"C:\Apps\meeting.exe".into());
        let local = |endpoint: &str| LocalAnswerSettings {
            profile: LocalAnswerProfile::LlamaServer,
            endpoint: endpoint.into(),
            model: "selected-model:Q4".into(),
        };

        for endpoint in [
            "http://localhost:9931/v1",
            "http://[::1]:9931",
            "http://127.0.0.1:9931",
        ] {
            settings.local_answer = Some(local(endpoint));
            assert!(capture_scope(&settings).is_some());
        }
        for endpoint in [
            "http://192.0.2.1:9931",
            "http://model.example.com:9931",
            "http://user:password@127.0.0.1:9931",
            "http://127.0.0.1:9931/other",
        ] {
            settings.local_answer = Some(local(endpoint));
            assert!(capture_scope(&settings).is_none());
        }
    }

    #[tokio::test]
    async fn the_command_wire_preserves_questions_and_generation_ids() {
        let (mut sender, mut receiver) = tokio::io::duplex(COMMAND_BYTES + 8);
        let question = "\"".repeat(QUESTION_BYTES - 2) + "\na";
        assert!(valid_question(&question));
        assert!(!valid_question(&(question.clone() + "a")));
        assert!(!valid_question("invalid\0control"));
        send_command(
            &mut sender,
            Command::Ask {
                question: question.clone(),
            },
        )
        .await
        .unwrap();
        let sent = read_frame::<Command>(&mut receiver, COMMAND_BYTES)
            .await
            .unwrap();
        assert!(matches!(sent, Some(Command::Ask { question: text }) if text == question));

        let generation = GenerationId::new();
        send_command(&mut sender, Command::StopAnswer { generation })
            .await
            .unwrap();
        let stop = read_frame::<Command>(&mut receiver, COMMAND_BYTES)
            .await
            .unwrap();
        assert!(matches!(stop, Some(Command::StopAnswer { generation: id }) if id == generation));

        send_command(&mut sender, Command::RetryAnswer { generation })
            .await
            .unwrap();
        let retry = read_frame::<Command>(&mut receiver, COMMAND_BYTES)
            .await
            .unwrap();
        assert!(matches!(retry, Some(Command::RetryAnswer { generation: id }) if id == generation));

        send_command(&mut sender, Command::ResumeMicrophone)
            .await
            .unwrap();
        assert!(matches!(
            read_frame::<Command>(&mut receiver, COMMAND_BYTES)
                .await
                .unwrap(),
            Some(Command::ResumeMicrophone)
        ));
    }
}
