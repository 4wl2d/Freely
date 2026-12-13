use super::automatic_child::ChildAutomatic;
use super::automatic_owner::AutoOwner;
use super::automatic_wire::{AutomaticGrant, AutomaticResult};
use super::build_speech_engine;
use super::chatgpt_relay::{self, PlanAdmission, PlanListener, PlanOwner};
use super::cloud_consent::SpeechStart;
use super::grok::{self, GrokCleanupFailed, GrokStartFailure, GrokWorkspace};
use super::observation::{
    mark_disconnected, AnswerObservation, Observation, PreparationFailure, StatusObservation,
    TranscriptObservation,
};
use super::process;
use super::revocation::RevocationEvent;
use super::vision::{
    upload_remaining, PendingVisual, VisualOwner, VisualQuestion, VisualRequest, MAX_IMAGE_BYTES,
};
use super::wire::{read_frame, read_visual_image, write_frame, write_visual_image};
use super::END_GRACE;
use crate::windows_app::capture::NativeCapture;
use crate::windows_app::text_field::valid_meeting_context;
use anyhow::{anyhow, ensure, Context as _, Result};
use freely_app::{
    AnswerRetry, AnswerSlice, AppStateSlices, QuickAction, SessionStatusSlice, TranscriptSlice,
};
use freely_core::{AudioSource, GenerationId, SessionPhase, VisualSnapshotId};
use freely_desktop::chatgpt_plan::DesktopChatGptSession;
use freely_desktop::cloud_speech::{cloud_speech_credential_store, open_route};
use freely_desktop::local_speech::{ResolvedLocalSpeech, WHISPER_ENGINE_LINKED};
use freely_desktop::scene_trace::clock_ns;
use freely_desktop::windows_screen_context::{
    ReviewedAutomaticScope, ScreenContextError, ScreenPreview, WindowsScreenSource,
};
use freely_desktop::windows_session::{Meeting, MeetingAnswers, MeetingContext};
use freely_llm::ImageAdmission;
use freely_platform_win::wasapi_loopback::ParentProcessExclusion;
use freely_storage::{
    local_answer_origin, valid_local_model_id, DesktopLocalSpeechModel, DesktopSettings,
    DesktopSettingsStore, DesktopSettingsWriter, GrokBuildAnswerSettings, SystemAudioScope,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::os::windows::io::OwnedHandle;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::windows::named_pipe::NamedPipeServer;
use tokio::runtime::{Builder, Handle};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{sleep, sleep_until, timeout, timeout_at, Instant};
use uuid::Uuid;
use windows::Win32::Foundation::WAIT_TIMEOUT;
use windows::Win32::System::Threading::WaitForSingleObject;

pub(in crate::windows_app) use super::process::CHILD_FLAG;

const QUESTION_BYTES: usize = crate::windows_app::text_field::MAX_QUESTION_BYTES;
// A JSON string can encode an accepted question byte as two escaped bytes.
const COMMAND_BYTES: usize = 2 * QUESTION_BYTES + 512;
const COMMAND_QUEUE: usize = 4;
// The retained transcript is 2 MiB of text plus 2,000 segment records.
// JSON may encode one text byte as as many as six bytes.
const OBSERVATION_BYTES: usize = 16 * 1024 * 1024;
const CONNECT_GRACE: Duration = Duration::from_secs(5);
// DesktopGrokBuild bounds the native catalog probe to 20 seconds.
const GROK_PREPARE_GRACE: Duration = Duration::from_secs(25);
const CONTROL_GRACE: Duration = Duration::from_millis(500);
const FORCED_REAP_GRACE: Duration = Duration::from_secs(2);
const REAP_RETRY: Duration = Duration::from_millis(100);

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Start {
        revision: [u8; 32],
        speech: SpeechStart,
        transcription_only: bool,
        revoke_handle: Option<u64>,
        context: MeetingContext,
        grok_workspace: Option<Uuid>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plan_nonce: Option<String>,
    },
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
    VisualQuestion(VisualQuestion),
    EnableAutomatic(AutomaticGrant),
    AutomaticResult(AutomaticResult),
    ReadDiagnostics {
        request_id: Uuid,
        session_id: Uuid,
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
    MicrophoneOnly,
    Application(Option<&'a str>),
    AllSystemAudio,
}

fn capture_scope(settings: &DesktopSettings) -> Option<CaptureScope<'_>> {
    let audio = &settings.preferences.audio;
    let cloud = settings.cloud_speech.is_some();
    let supported = settings.local_answer.as_ref().is_none_or(|local| {
        local_answer_origin(&local.endpoint).is_some() && valid_local_model_id(&local.model)
    }) && settings
        .grok_build_answer
        .as_ref()
        .is_none_or(|selection| GrokBuildAnswerSettings::supports_model(&selection.model))
        && (cloud
            || WHISPER_ENGINE_LINKED
            || settings.local_speech == DesktopLocalSpeechModel::Parakeet);
    if !supported {
        return None;
    }
    if !audio.system_audio_enabled {
        return audio
            .microphone_enabled
            .then_some(CaptureScope::MicrophoneOnly);
    }
    match audio.system_scope {
        SystemAudioScope::Application => Some(CaptureScope::Application(
            audio.application_bundle_id.as_deref(),
        )),
        SystemAudioScope::AllSystemAudio => Some(CaptureScope::AllSystemAudio),
    }
}

pub(in crate::windows_app) fn requested() -> bool {
    // The direct session remains available for explicit QA comparison.
    !std::env::var_os("FREELY_SEPARATE_LOCAL_SESSION").is_some_and(|value| value == "0")
}

pub(in crate::windows_app) fn eligible(settings: &DesktopSettings) -> bool {
    capture_scope(settings).is_some()
}

fn validate_context(context: &MeetingContext) -> Result<()> {
    ensure!(
        valid_meeting_context(&context.notes, &context.pinned_facts),
        "The temporary Windows meeting context is invalid."
    );
    Ok(())
}

pub(super) struct IsolatedMeeting {
    slices: Arc<AppStateSlices>,
    diagnostics: Arc<super::diagnostics::OwnerDiagnostics>,
    commands: mpsc::Sender<Command>,
    visual_commands: mpsc::Sender<PendingVisual>,
    visual: Arc<VisualOwner>,
    automatic_commands: mpsc::Sender<VisualSnapshotId>,
    automatic: Arc<AutoOwner>,
    answer_stop: watch::Sender<Option<GenerationId>>,
    plan_admission: Option<Arc<PlanAdmission>>,
    revocation_event: Option<Arc<RevocationEvent>>,
    revoke: watch::Sender<Option<Instant>>,
    end: watch::Sender<Option<Instant>>,
    owner: Mutex<Option<JoinHandle<Result<()>>>>,
}

#[derive(Debug, thiserror::Error)]
#[error("The previous Windows meeting's shutdown could not be confirmed.")]
pub(in crate::windows_app) struct UnconfirmedRetirement;

#[derive(Debug, thiserror::Error)]
#[error("The ChatGPT plan transport stopped after the meeting deadline.")]
struct PlanRetirementLate;

impl IsolatedMeeting {
    #[cfg(test)]
    pub(super) fn surface_fixture() -> Self {
        // No reader, worker, or capture process is started for visual fixtures.
        Self {
            slices: Arc::new(AppStateSlices::new()),
            diagnostics: Arc::default(),
            commands: mpsc::channel(1).0,
            visual_commands: mpsc::channel(1).0,
            visual: Arc::default(),
            automatic_commands: mpsc::channel(1).0,
            automatic: Arc::default(),
            answer_stop: watch::channel(None).0,
            plan_admission: None,
            revocation_event: None,
            revoke: watch::channel(None).0,
            end: watch::channel(None).0,
            owner: Mutex::new(None),
        }
    }

    pub(super) fn start(
        revision: [u8; 32],
        speech: SpeechStart,
        context: MeetingContext,
        transcription_only: bool,
        grok_build: bool,
        plan: Option<DesktopChatGptSession>,
        runtime: &Handle,
    ) -> Result<Self> {
        validate_context(&context)?;
        ensure!(
            !transcription_only || (!grok_build && plan.is_none()),
            "Transcription-only meetings cannot open a plan."
        );
        let admission = Meeting::prepare_capture()?;
        let (commands, incoming) = mpsc::channel(COMMAND_QUEUE);
        let (visual_commands, visual_incoming) = mpsc::channel(1);
        let visual = Arc::new(VisualOwner::default());
        let visual_owner = Arc::clone(&visual);
        let (automatic_commands, automatic_incoming) = mpsc::channel(1);
        let automatic = Arc::new(AutoOwner::default());
        let automatic_owner = Arc::clone(&automatic);
        let (answer_stop, stops) = watch::channel(None);
        let (revoke, revoking) = watch::channel(None);
        let (end, ending) = watch::channel(None);
        let revocation_event = matches!(speech, SpeechStart::ConfirmedCloud { .. })
            .then(RevocationEvent::new)
            .transpose()?
            .map(Arc::new);
        let workspace = grok_build
            .then(|| {
                let directory = DesktopSettingsStore::default_directory()
                    .map_err(|_| GrokStartFailure::Unavailable)?;
                GrokWorkspace::create(&directory).map_err(|_| GrokStartFailure::Unavailable)
            })
            .transpose()?;
        let slices = Arc::new(AppStateSlices::new());
        slices.session_status.send_replace(SessionStatusSlice {
            phase: SessionPhase::Preparing,
            preparation_stage: grok_build.then(|| "Verifying the Grok Build subscription…".into()),
            ..SessionStatusSlice::default()
        });
        let grok_workspace = workspace.as_ref().map(GrokWorkspace::id);
        let event = revocation_event.clone();
        let observations = Arc::clone(&slices);
        let diagnostics = Arc::<super::diagnostics::OwnerDiagnostics>::default();
        let diagnostic_owner = Arc::clone(&diagnostics);
        let plan = plan.map(PlanOwner::new);
        let plan_admission = plan.as_ref().map(PlanOwner::admission);
        let owner = runtime.spawn(async move {
            let result = supervise(
                StartSettings {
                    revision,
                    speech,
                    context,
                    transcription_only,
                    admission,
                },
                workspace,
                plan,
                Controls {
                    incoming,
                    visual_incoming,
                    visual: Arc::clone(&visual_owner),
                    automatic_incoming,
                    automatic: automatic_owner,
                    stops,
                    revoking,
                    ending,
                    event,
                    grok_workspace,
                    diagnostics: diagnostic_owner,
                },
                &observations,
            )
            .await;
            visual_owner.disconnected();
            result
        });
        Ok(Self {
            slices,
            diagnostics,
            commands,
            visual_commands,
            visual,
            automatic_commands,
            automatic,
            answer_stop,
            plan_admission,
            revocation_event,
            revoke,
            end,
            owner: Mutex::new(Some(owner)),
        })
    }

    pub(super) fn slices(&self) -> &AppStateSlices {
        &self.slices
    }

    pub(super) fn diagnostics(&self) -> Arc<super::diagnostics::OwnerDiagnostics> {
        Arc::clone(&self.diagnostics)
    }

    pub(super) async fn refresh_diagnostics(&self) {
        let session_id = self.slices.session_status.borrow().session_id;
        let Some(session_id) = session_id.filter(|_| self.end.borrow().is_none()) else {
            return;
        };
        let Some((request_id, wait)) = self.diagnostics.begin_request(session_id) else {
            return;
        };
        if self
            .commands
            .try_send(Command::ReadDiagnostics {
                request_id,
                session_id,
            })
            .is_ok()
        {
            let _ = timeout(CONTROL_GRACE, wait).await;
        }
        self.diagnostics.cancel_request(request_id);
    }

    pub(super) fn toggle_pause(
        &self,
        was_paused: bool,
        requested_at: Option<u64>,
        interruption_revision: u64,
    ) {
        if !was_paused {
            self.revoke_screen();
        }
        self.queue(Command::TogglePause {
            was_paused,
            requested_at,
            interruption_revision,
        });
    }

    pub(super) fn toggle_source(
        &self,
        source: AudioSource,
        was_paused: bool,
        requested_at: Option<u64>,
        interruption_revision: u64,
    ) {
        self.queue(Command::ToggleSource {
            source,
            was_paused,
            requested_at,
            interruption_revision,
        });
    }

    pub(super) fn resume_failed_source(&self, source: AudioSource, interruption_revision: u64) {
        self.queue(match source {
            AudioSource::LocalUser => Command::ResumeMicrophone(interruption_revision),
            AudioSource::SystemAudio => Command::ResumeSystemAudio(interruption_revision),
        });
    }

    pub(super) fn revoke_cloud_speech(&self) -> bool {
        let Some(event) = &self.revocation_event else {
            return false;
        };
        if self.revoke.is_closed() {
            let _ = event.signal();
            return false;
        }
        self.revoke.send_if_modified(|requested| {
            if requested.is_some() {
                false
            } else {
                // This signal reaches Begin, Resume and audio gates before
                // the pipe can deliver a previously queued control frame.
                *requested = Some(stop_deadline(Some(event)));
                true
            }
        })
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
        if let Some(plan) = &self.plan_admission {
            plan.stop(generation.raw_value());
        }
        self.visual
            .stop_upload(&self.slices.answer.borrow(), generation, &self.end);
        self.automatic.stop(generation);
        self.answer_stop.send_replace(Some(generation));
    }

    pub(super) fn retry_answer(&self, generation: GenerationId) {
        self.queue(Command::RetryAnswer { generation });
    }

    pub(super) fn edit_answer(&self, generation: GenerationId, edit: freely_app::AnswerEdit) {
        self.queue(Command::EditAnswer { generation, edit });
    }

    pub(super) fn can_retry_screen(&self, generation: GenerationId) -> bool {
        self.slices.answer.borrow().controls.retry == Some(AnswerRetry::Screen(generation))
    }

    pub(super) fn submit_reviewed_screen(
        &self,
        frame: ScreenPreview,
        before_approval: u64,
        remaining: Duration,
        action: VisualRequest,
        source: &WindowsScreenSource,
    ) -> std::result::Result<oneshot::Receiver<bool>, ScreenContextError> {
        if matches!(&action, VisualRequest::Question(question) if !valid_question(question))
            || self.end.borrow().is_some()
        {
            return Err(ScreenContextError::Stale);
        }
        let admission = self
            .visual_commands
            .try_reserve()
            .map_err(|_| ScreenContextError::Stale)?;
        self.automatic.revoke();
        let (pending, received) =
            self.visual
                .prepare(frame, before_approval, remaining, action, source, &self.end)?;
        admission.send(pending);
        Ok(received)
    }

    pub(super) fn submit_automatic_scope(
        &self,
        scope: ReviewedAutomaticScope,
    ) -> std::result::Result<oneshot::Receiver<bool>, ScreenContextError> {
        let session = self
            .automatic_approval_session()
            .ok_or(ScreenContextError::Stale)?;
        let command = self
            .automatic_commands
            .try_reserve()
            .map_err(|_| ScreenContextError::Stale)?;
        self.visual.retire(&self.end);
        let (grant, ready) = self.automatic.prepare(scope, session, &self.end)?;
        command.send(grant);
        Ok(ready)
    }

    pub(super) fn automatic_screen_can_prepare(&self) -> bool {
        self.automatic_approval_session().is_some()
    }

    fn automatic_approval_session(&self) -> Option<Uuid> {
        if self.end.borrow().is_some() || self.automatic_commands.is_closed() {
            return None;
        }
        let status = self.slices.session_status.borrow();
        if !matches!(
            status.phase,
            SessionPhase::Running | SessionPhase::Recovering
        ) {
            return None;
        }
        status.session_id
    }

    pub(super) fn automatic_screen_is_active(&self) -> bool {
        self.automatic.is_active()
    }

    pub(super) fn revoke_screen(&self) {
        self.visual.retire(&self.end);
        self.automatic.revoke();
    }

    fn close_plan_admission(&self) {
        if let Some(plan) = &self.plan_admission {
            plan.close();
        }
    }

    pub(super) fn begin_end(&self) -> Instant {
        self.request_end();
        self.revoke_screen();
        self.end.borrow().unwrap_or_else(Instant::now)
    }

    fn queue(&self, command: Command) {
        if matches!(
            self.commands.try_send(command),
            Err(mpsc::error::TrySendError::Full(_))
        ) {
            self.slices.session_status.send_modify(|status| {
                status.error = Some("The meeting is busy. Try again.".into());
            });
        }
    }

    pub(super) async fn stop(&self) -> Result<()> {
        let deadline = self.begin_end();
        let owner = self.owner.lock().take().ok_or(UnconfirmedRetirement)?;
        let (owner, native) = tokio::join!(owner, self.automatic.drain(deadline));
        let native_on_time = native.map_err(|_| UnconfirmedRetirement)?;
        owner.map_err(|_| UnconfirmedRetirement)?.map_err(|error| {
            if error.is::<PreparationFailure>()
                || error.is::<GrokCleanupFailed>()
                || error.is::<PlanRetirementLate>()
            {
                error
            } else {
                anyhow!("The Windows meeting did not acknowledge a clean end.")
            }
        })?;
        ensure!(
            native_on_time,
            "The Windows automatic screen capture took longer than two seconds to stop."
        );
        Ok(())
    }

    fn request_end(&self) {
        // End also withdraws cloud audio permission immediately. Keep this
        // signal and the End intent together for the receipt reader.
        self.end.send_modify(|requested| {
            // A before-start Begin failure must see the End intent if the
            // same user action closed plan admission.
            self.close_plan_admission();
            let deadline = stop_deadline(self.revocation_event.as_deref());
            *requested = Some(requested.map_or(deadline, |earlier| earlier.min(deadline)));
        });
    }
}

impl Drop for IsolatedMeeting {
    fn drop(&mut self) {
        self.close_plan_admission();
        self.revoke_screen();
    }
}

fn stop_deadline(event: Option<&RevocationEvent>) -> Instant {
    let now = Instant::now();
    if event.is_none_or(|event| event.signal().is_ok()) {
        now + END_GRACE
    } else {
        now
    }
}

struct StartSettings {
    revision: [u8; 32],
    speech: SpeechStart,
    transcription_only: bool,
    context: MeetingContext,
    admission: freely_desktop::windows_session::CaptureAdmission,
}

async fn supervise(
    start: StartSettings,
    workspace: Option<GrokWorkspace>,
    mut plan: Option<PlanOwner>,
    controls: Controls,
    slices: &AppStateSlices,
) -> Result<()> {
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
            mark_disconnected(slices);
            if matches!(start.speech, SpeechStart::ConfirmedCloud { .. }) {
                // No capture can start without the authenticated Begin command.
                publish_revoked(slices);
            }
            let _ = workspace.map(GrokWorkspace::remove);
            return Err(error);
        }
    };
    let automatic = Arc::clone(&controls.automatic);
    let mut watchdog = controls.ending.clone();
    let ending = controls.ending.clone();
    let mut ending_during_revoke = controls.ending.clone();
    let mut revoke_watchdog = controls.revoking.clone();
    let mut revoked = slices.subscribe_session_status();
    let completion = tokio::select! {
        result = run_owned(&process, pipe, start, controls, slices, plan.as_mut()) => result,
        result = async {
            sleep_until(end_deadline(&mut watchdog).await?).await;
            Result::<()>::Ok(())
        } => result.and(Err(anyhow!("The Windows meeting did not stop before its deadline."))),
        result = async {
            let deadline = end_deadline(&mut revoke_watchdog).await?;
            wait_for_revocation_or_end(deadline, &mut revoked, &mut ending_during_revoke).await?;
            std::future::pending::<Result<SessionCompletion>>().await
        } => result,
    };

    automatic.revoke();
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
    let completion = match (completion, plan_cleanup) {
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
    };
    // Every branch has either received the clean End and verified Job exit,
    // or verified that forced retirement has removed the exact Job's workers.
    let workspace_cleanup = workspace.map_or(Ok(()), GrokWorkspace::remove);
    let completion = match completion {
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
        Err(error) if error.is::<PreparationFailure>() => {
            slices.session_status.send_replace(SessionStatusSlice {
                error: Some(error.to_string()),
                ..SessionStatusSlice::default()
            });
            Err(error)
        }
        Err(error) => {
            if revoke_watchdog.borrow().is_some() {
                publish_revoked(slices);
            }
            Err(error)
        }
    };
    workspace_cleanup.map_err(Into::into).and(completion)
}

enum SessionCompletion {
    CancelledBeforeStart(Instant),
    RevokedBeforeStart,
    Ended(StatusObservation),
}

struct Controls {
    incoming: mpsc::Receiver<Command>,
    visual_incoming: mpsc::Receiver<PendingVisual>,
    visual: Arc<VisualOwner>,
    automatic_incoming: mpsc::Receiver<VisualSnapshotId>,
    automatic: Arc<AutoOwner>,
    stops: watch::Receiver<Option<GenerationId>>,
    revoking: watch::Receiver<Option<Instant>>,
    ending: watch::Receiver<Option<Instant>>,
    event: Option<Arc<RevocationEvent>>,
    grok_workspace: Option<Uuid>,
    diagnostics: Arc<super::diagnostics::OwnerDiagnostics>,
}

fn publish_revoked(slices: &AppStateSlices) {
    slices.session_status.send_modify(|status| {
        status.phase = SessionPhase::Paused;
        status.cloud_speech_revoked = true;
    });
}

async fn end_deadline(ending: &mut watch::Receiver<Option<Instant>>) -> Result<Instant> {
    (*ending.wait_for(Option::is_some).await?).context("The Windows meeting owner closed.")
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
    start: StartSettings,
    controls: Controls,
    slices: &AppStateSlices,
    mut plan: Option<&mut PlanOwner>,
) -> Result<SessionCompletion> {
    let Controls {
        mut incoming,
        mut visual_incoming,
        visual,
        mut automatic_incoming,
        automatic,
        mut stops,
        mut revoking,
        mut ending,
        event,
        grok_workspace,
        diagnostics,
    } = controls;
    tokio::select! {
        biased;
        deadline = end_deadline(&mut ending) => {
            return Ok(SessionCompletion::CancelledBeforeStart(deadline?));
        }
        deadline = end_deadline(&mut revoking) => {
            deadline?;
            return Ok(SessionCompletion::RevokedBeforeStart);
        }
        authenticated = timeout(CONNECT_GRACE, process.authenticate(&mut pipe)) => authenticated??,
    }
    let (mut reader, mut writer) = tokio::io::split(pipe);
    let revoke_handle = event
        .as_ref()
        .map(|event| event.duplicate_for_child(process))
        .transpose()?;
    let listener = plan
        .is_some()
        .then(PlanListener::bind)
        .transpose()
        .map_err(|_| PreparationFailure::AnswerConnection)?;
    let uses_plan = listener.is_some();
    let cloud = matches!(start.speech, SpeechStart::ConfirmedCloud { .. });
    let admission = start.admission;
    admission.check()?;
    let start = Command::Start {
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
    if cloud || grok_workspace.is_some() || uses_plan {
        let grace = if grok_workspace.is_some() {
            GROK_PREPARE_GRACE
        } else {
            CONNECT_GRACE
        };
        let prepare = async {
            send_command(&mut writer, start).await?;
            if let (Some(plan), Some(listener)) = (plan.as_deref_mut(), listener) {
                return read_preparation_with_plan(&mut reader, plan.prepare(listener, process))
                    .await;
            }
            read_preparation(&mut reader).await
        };
        tokio::select! {
            biased;
            deadline = end_deadline(&mut ending) => {
                return Ok(SessionCompletion::CancelledBeforeStart(deadline?));
            }
            deadline = end_deadline(&mut revoking) => {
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
            deadline = end_deadline(&mut ending) => {
                deadline?;
                // A partial write cannot be reused and may have reached the
                // child. Require forced retirement instead of a clean End.
                return Err(anyhow!("The Windows meeting admission was cancelled."));
            }
            deadline = end_deadline(&mut revoking) => {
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
        send_command(&mut writer, start).await?;
    }
    // The session process keeps its own watch until End.
    drop(admission);
    let end_sent = AtomicBool::new(false);
    let revoke_requested = revoking.clone();
    let end_requested = ending.clone();
    let (automatic_completed, mut automatic_results) = mpsc::channel(1);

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
    };
    let receive_observations = async {
        let mut session_id = None;
        while let Some(observation) = read_frame(&mut reader, OBSERVATION_BYTES).await? {
            match observation {
                Observation::Status(status) => {
                    ensure!(
                        !status.cloud_speech_revoked()
                            || revoke_requested.borrow().is_some()
                            || end_requested.borrow().is_some(),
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
                ) if !cloud => {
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
                        diagnostics.accept_reply(request_id, process.pid(), id, *recording);
                    }
                }
                Observation::Ended {
                    status,
                    diagnostics,
                } => {
                    ensure!(
                        end_sent.load(Ordering::Acquire) && status.is_ended(),
                        "The Windows meeting sent an unexpected end acknowledgment."
                    );
                    return Ok((status, session_id, diagnostics));
                }
            }
        }
        Err(anyhow!("The Windows meeting channel closed."))
    };

    let (deadline, (status, session_id, final_diagnostics)) =
        tokio::try_join!(send_controls, receive_observations)?;
    let code = process.wait_for_retirement().await?;
    ensure!(code == 0, "The Windows session exited with status {code}.");
    ensure!(
        Instant::now() <= deadline,
        "The Windows session did not retire in time."
    );
    if let (Some(session_id), Some(recording)) = (session_id, final_diagnostics) {
        diagnostics.retain_after_child_end(process.pid(), session_id, *recording);
    }
    Ok(SessionCompletion::Ended(status))
}

async fn send_command(writer: &mut (impl AsyncWrite + Unpin), command: Command) -> Result<()> {
    timeout(CONTROL_GRACE, write_frame(writer, &command, COMMAND_BYTES)).await??;
    Ok(())
}

async fn send_visual_question(
    writer: &mut (impl AsyncWrite + Unpin),
    process: &process::SessionProcess,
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

async fn send_automatic_result(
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

async fn read_preparation(reader: &mut (impl AsyncRead + Unpin)) -> Result<()> {
    match read_frame(reader, COMMAND_BYTES).await? {
        Some(Observation::Prepared) => Ok(()),
        Some(Observation::PreparationFailed(error)) => Err(error.into()),
        _ => Err(anyhow!(
            "The Windows session did not prepare the selected connections."
        )),
    }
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

async fn await_admission(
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

pub(in crate::windows_app) fn run_child(args: impl Iterator<Item = OsString>) -> Result<()> {
    let runtime = Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let (pipe, owner, owner_pid) = process::connect_child(args).await?;
        let owner = Arc::new(owner);
        let (mut reader, mut writer) = tokio::io::split(pipe);
        let Some(Command::Start {
            revision,
            speech,
            transcription_only,
            revoke_handle,
            context,
            grok_workspace,
            plan_nonce,
        }) = timeout(CONNECT_GRACE, read_frame(&mut reader, COMMAND_BYTES)).await??
        else {
            return Err(anyhow!("Expected an explicit Windows meeting start."));
        };
        validate_context(&context)?;

        // Provider setup can take several seconds. Invalidate the pending
        // Start even if the user has already unlocked by the time it returns.
        let admission = Meeting::prepare_capture()?;
        let directory = DesktopSettingsStore::default_directory()?;
        let store = DesktopSettingsStore::new(&directory);
        // Pin the persisted revision and all credential reads under the
        // same writer guard as the direct meeting path.
        let cloud = matches!(speech, SpeechStart::ConfirmedCloud { .. });
        let revocation = match (cloud, revoke_handle) {
            (true, Some(handle)) => {
                // The authenticated owner duplicated this unnamed event into
                // the exact process that accepted the private Start.
                let event = unsafe { RevocationEvent::from_child_handle(handle) }?;
                ensure!(!event.is_signalled(), "Cloud audio admission was revoked.");
                Some(Arc::new(event))
            }
            (false, None) => None,
            _ => {
                return Err(anyhow!(
                    "The Windows speech authorization did not match its route."
                ))
            }
        };
        let (lock, settings) = match read_start_settings(&store, revision) {
            Ok(snapshot) => snapshot,
            Err(failure) => {
                send_preparation_failure(&mut writer, failure).await?;
                return Ok(());
            }
        };
        let mut settings_lock = Some(lock);
        speech.validate(&settings, &revision)?;
        let mut settings = super::meeting_settings(settings, transcription_only);
        ensure!(
            settings.grok_build_answer.is_some() == grok_workspace.is_some(),
            "The Grok Build workspace did not match the selected answer connection."
        );
        ensure!(
            settings.chatgpt_answer.is_some() == plan_nonce.is_some(),
            "The private plan relay did not match the selected answer connection."
        );
        let scope =
            capture_scope(&settings).context("The Windows meeting scope is unsupported.")?;
        let capture = Arc::new(match scope {
            CaptureScope::MicrophoneOnly => NativeCapture::microphone_only(),
            CaptureScope::Application(application) => {
                NativeCapture::selected_application_only(application.map(str::to_owned))
            }
            CaptureScope::AllSystemAudio => {
                let parent = ParentProcessExclusion::from_authenticated_parent(
                    owner.try_clone()?,
                    owner_pid,
                )
                .context("Could not verify the Windows system audio exclusion.")?;
                NativeCapture::all_system_excluding_parent(parent)
            }
        });
        let handle = Handle::current();
        let prepared = if let Some(workspace) = grok_workspace {
            // The CLI may spend up to 20 seconds checking the account. Hold
            // the writer only to read and revalidate the committed selection.
            drop(settings_lock.take());
            grok::bind(&directory, &settings, workspace)
                .await
                .and_then(|answers| {
                    let lock = store
                        .open_writer()
                        .map_err(|_| GrokStartFailure::Unavailable)?;
                    let (_, current_revision) = store
                        .read_with_revision()
                        .map_err(|_| GrokStartFailure::Unavailable)?;
                    if current_revision != Some(revision) {
                        return Err(GrokStartFailure::SettingsChanged);
                    }
                    settings_lock = Some(lock);
                    settings.preferences.ai.automatic_answers = false;
                    Ok(answers)
                })
                .map_err(PreparationFailure::from)
        } else if let Some(nonce) = plan_nonce.as_deref() {
            chatgpt_relay::connect(nonce, owner_pid)
                .await
                .map(|provider| MeetingAnswers::ChatGptRelay(Arc::new(provider)))
                .map_err(|_| PreparationFailure::AnswerConnection)
        } else {
            prepare_answers(&mut settings)
        };
        let answers = match prepared {
            Ok(answers) => answers,
            Err(failure) => {
                drop(settings_lock);
                send_preparation_failure(&mut writer, failure).await?;
                return Ok(());
            }
        };
        let has_answers = answers.has_answers();
        let meeting = if let Some(route) = settings.cloud_speech.as_ref() {
            let event = Arc::clone(
                revocation
                    .as_ref()
                    .context("Missing cloud audio revocation event.")?,
            );
            ensure!(!event.is_signalled(), "Cloud audio admission was revoked.");
            let credential = cloud_speech_credential_store(route);
            let route = match open_route(
                route,
                &settings.preferences.audio.speech_language,
                credential.as_ref(),
            ) {
                Ok(route) => route,
                Err(error) => {
                    drop(settings_lock);
                    send_preparation_failure(&mut writer, PreparationFailure::CloudSpeech(error))
                        .await?;
                    return Ok(());
                }
            };
            let grant = route
                .require_audio_admission(Arc::new({
                    let event = Arc::clone(&event);
                    move || !event.is_signalled()
                }))
                .confirm(settings.preferences.audio.clone());
            // Preparing the route above does not open a provider socket.
            // Neither capture nor streaming starts before this second command.
            await_admission(&mut reader, &mut writer, Some(&event)).await?;
            drop(settings_lock);
            Meeting::start_cloud_prepared(
                admission,
                capture,
                settings.preferences,
                answers,
                grant,
                context,
                &handle,
            )?
        } else {
            if grok_workspace.is_some() || plan_nonce.is_some() {
                await_admission(&mut reader, &mut writer, None).await?;
            }
            drop(settings_lock);
            let models_root = directory.join("Models");
            let installation =
                ResolvedLocalSpeech::resolve_windows(&settings.local_speech, &models_root)?;
            let engine = build_speech_engine(
                &installation,
                &models_root,
                &std::env::current_exe()?,
                &settings.preferences.audio.speech_language,
            )?;
            Meeting::start_prepared(
                admission,
                capture,
                engine,
                settings.preferences,
                answers,
                context,
                &handle,
            )?
        };
        run_meeting(
            meeting,
            &handle,
            has_answers,
            revocation.as_deref(),
            owner,
            reader,
            writer,
        )
        .await
    })
}

fn read_start_settings(
    store: &DesktopSettingsStore,
    revision: [u8; 32],
) -> Result<(DesktopSettingsWriter<'_>, DesktopSettings), PreparationFailure> {
    let writer = store
        .open_writer()
        .map_err(|_| PreparationFailure::SettingsChanged)?;
    let (settings, actual_revision) = store
        .read_with_revision()
        .map_err(|_| PreparationFailure::SettingsChanged)?;
    if actual_revision != Some(revision) {
        return Err(PreparationFailure::SettingsChanged);
    }
    Ok((writer, settings))
}

fn prepare_answers(
    settings: &mut DesktopSettings,
) -> std::result::Result<MeetingAnswers, PreparationFailure> {
    if settings.chatgpt_answer.is_some() {
        Err(PreparationFailure::AnswerConnection)
    } else if let Some(api) = &settings.api_answer {
        Ok(MeetingAnswers::pinned_api(api))
    } else if let Some(custom) = &settings.custom_answer {
        settings.preferences.ai.automatic_answers = false;
        MeetingAnswers::custom(custom, &settings.preferences.ai)
            .map_err(|_| PreparationFailure::AnswerConnection)
    } else {
        Ok(MeetingAnswers::Desktop {
            local: settings.local_answer.take(),
            api: None,
        })
    }
}

async fn send_preparation_failure(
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

async fn run_meeting(
    meeting: Arc<Meeting>,
    handle: &Handle,
    has_answers: bool,
    revocation: Option<&RevocationEvent>,
    owner: Arc<OwnedHandle>,
    mut reader: impl AsyncRead + Unpin,
    writer: impl AsyncWrite + Unpin,
) -> Result<()> {
    let (ending, ended) = oneshot::channel();
    let (visual_receipts, receipts) = mpsc::channel(1);
    let output = publish(&meeting, writer, ended, receipts);
    let commands = async {
        let mut revoked = false;
        let mut active_visual: Option<Arc<RevocationEvent>> = None;
        let mut automatic: Option<ChildAutomatic> = None;
        loop {
            let command = {
                let frame = receive_control(&mut reader, revocation);
                tokio::pin!(frame);
                // Keep polling the same frame after either revocation. Dropping
                // a partially read frame would corrupt the authenticated stream.
                loop {
                    tokio::select! {
                        biased;
                        () = wait_for_revocation(revocation), if !revoked => {
                            revoked = true;
                            meeting.revoke_cloud_speech(handle);
                        }
                        () = wait_for_revocation(active_visual.as_deref()), if active_visual.is_some() => {
                            active_visual = None;
                            meeting.revoke_screen(handle);
                        }
                        () = wait_for_revocation(automatic.as_ref().map(ChildAutomatic::revocation)), if automatic.is_some() => {
                            automatic = None;
                            meeting.revoke_screen(handle);
                        }
                        () = async {
                            match automatic.as_ref() {
                                Some(scope) => scope.wait_for_abort_fault().await,
                                None => std::future::pending().await,
                            }
                        }, if automatic.is_some() => {
                            return Err(anyhow!("The Windows automatic capture abort could not be signalled."));
                        }
                        command = &mut frame => break command?,
                    }
                }
            };
            match command {
                Some(Command::TogglePause {
                    was_paused,
                    requested_at,
                    interruption_revision,
                }) => {
                    if !was_paused {
                        let was_visual = active_visual.take().is_some();
                        let was_automatic = automatic.take().is_some();
                        if was_visual || was_automatic {
                            meeting.revoke_screen(handle);
                        }
                    }
                    meeting.pause_or_resume(
                        handle,
                        was_paused,
                        requested_at,
                        interruption_revision,
                    );
                }
                Some(Command::ToggleSource {
                    source,
                    was_paused,
                    requested_at,
                    interruption_revision,
                }) => {
                    meeting.pause_or_resume_source(
                        source,
                        was_paused,
                        requested_at,
                        interruption_revision,
                        handle,
                    );
                }
                Some(Command::ResumeMicrophone(revision)) => {
                    meeting.resume_failed_source(AudioSource::LocalUser, revision, handle);
                }
                Some(Command::ResumeSystemAudio(revision)) => {
                    meeting.resume_failed_source(AudioSource::SystemAudio, revision, handle);
                }
                Some(Command::RevokeCloudSpeech) if revocation.is_some() => {
                    revoked = true;
                    meeting.revoke_cloud_speech(handle);
                }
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
                Some(Command::EditAnswer { generation, edit }) if has_answers => {
                    meeting.edit_answer(generation, edit, handle);
                }
                Some(Command::VisualQuestion(request)) if has_answers => {
                    let id = request.id;
                    let was_visual = active_visual.take().is_some();
                    let was_automatic = automatic.take().is_some();
                    if was_visual || was_automatic {
                        meeting.revoke_screen(handle);
                    }
                    active_visual =
                        receive_visual_question(&meeting, &owner, &mut reader, request, handle)
                            .await?;
                    visual_receipts
                        .send(Observation::VisualQuestion {
                            id,
                            accepted: active_visual.is_some(),
                        })
                        .await?;
                }
                Some(Command::EnableAutomatic(grant)) if has_answers => {
                    let id = grant.grant;
                    let was_visual = active_visual.take().is_some();
                    let was_automatic = automatic.take().is_some();
                    if was_visual || was_automatic {
                        meeting.revoke_screen(handle);
                    }
                    automatic = ChildAutomatic::install(&meeting, &owner, grant, handle)?;
                    visual_receipts
                        .send(Observation::AutomaticApproved {
                            grant: id,
                            accepted: automatic.is_some(),
                        })
                        .await?;
                    // The single writer observes the approval before it can
                    // publish any new requests from the child broker.
                    if let Some(automatic) = automatic.as_mut() {
                        automatic.activate_forwarding(visual_receipts.clone());
                    }
                }
                Some(Command::AutomaticResult(result)) if has_answers => {
                    ChildAutomatic::receive_result(automatic.as_ref(), &mut reader, result).await?;
                }
                Some(Command::ReadDiagnostics {
                    request_id,
                    session_id,
                }) => {
                    if meeting.slices().session_status.borrow().session_id == Some(session_id) {
                        let recording = super::diagnostics::Recording::take(session_id);
                        // A busy observation writer must not delay End for diagnostics.
                        let _ = visual_receipts.try_send(Observation::Diagnostics {
                            request_id,
                            recording: Box::new(recording),
                        });
                    }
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
    let diagnostics = session_id
        .map(super::diagnostics::Recording::take)
        .map(Box::new);
    ending
        .send(Observation::Ended {
            status: final_status,
            diagnostics,
        })
        .map_err(|_| anyhow!("The Windows meeting acknowledgment channel closed."))?;
    output.await
}

async fn receive_visual_question(
    meeting: &Meeting,
    owner: &Arc<OwnedHandle>,
    reader: &mut (impl AsyncRead + Unpin),
    request: VisualQuestion,
    runtime: &Handle,
) -> Result<Option<Arc<RevocationEvent>>> {
    // The authenticated owner sent this handle from its exact, owned process
    // table. Take it once even if the reviewed frame is already stale.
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
    let available: ImageAdmission = Arc::new({
        let event = Arc::clone(&event);
        let owner = Arc::clone(owner);
        move || {
            !event.is_signalled()
                && unsafe { WaitForSingleObject(super::super::panel_process::handle(&owner), 0) }
                    == WAIT_TIMEOUT
        }
    });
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

async fn receive_control(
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows_app::meeting_context::MAX_CONTEXT_FIELD_BYTES;
    use crate::windows_app::session::automatic_wire::{AutomaticDemand, AutomaticFrame};
    use freely_core::{GenerationIdentity, QuestionId, SessionEpoch};
    use freely_desktop::windows_screen_context::automatic::AutomaticCaptureRequest;
    use freely_storage::{
        ApiAnswerProvider, ApiAnswerSettings, CustomAnswerAuth, CustomAnswerEndpoint,
        CustomAnswerSettings, LocalAnswerProfile, LocalAnswerSettings,
    };
    use freely_stt::CloudSpeechError;

    #[tokio::test]
    async fn automatic_frame_and_end_use_the_same_framed_pipe_without_interleaving() {
        let demand = AutomaticCaptureRequest {
            grant: VisualSnapshotId::new(),
            credit: 1,
            identity: GenerationIdentity::new(SessionEpoch::new(1), QuestionId::new(), 1),
            consent_revision: 2,
            requested_at: 5,
            deadline: 100,
        };
        let png = vec![1, 2, 3];
        let (mut writer, mut reader) = tokio::io::duplex(256);
        let send = async {
            send_automatic_result(
                &mut writer,
                AutomaticResult {
                    request: AutomaticDemand(demand),
                    frame: Some(AutomaticFrame {
                        captured_at: 6,
                        image_bytes: png.len(),
                        width: 1,
                        height: 1,
                    }),
                    next: None,
                },
                Some(png.clone()),
            )
            .await
            .unwrap();
            send_command(&mut writer, Command::End).await.unwrap();
        };
        let receive = async {
            let Some(Command::AutomaticResult(result)) =
                read_frame(&mut reader, COMMAND_BYTES).await.unwrap()
            else {
                panic!("expected correlated automatic frame metadata");
            };
            assert_eq!(result.request.0, demand);
            let frame = result.frame.unwrap();
            let image = read_visual_image(&mut reader, frame.image_bytes, MAX_IMAGE_BYTES)
                .await
                .unwrap();
            assert_eq!(image, png);
            assert!(matches!(
                read_frame(&mut reader, COMMAND_BYTES).await.unwrap(),
                Some(Command::End)
            ));
        };
        tokio::join!(send, receive);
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
    async fn owner_can_distinguish_a_failed_connection_from_a_prepared_route() {
        let (mut child, mut owner) = tokio::io::duplex(COMMAND_BYTES + 16);
        for failure in [
            PreparationFailure::SettingsChanged,
            PreparationFailure::CloudSpeech(CloudSpeechError::Authentication),
            PreparationFailure::AnswerConnection,
            PreparationFailure::GrokBuild(GrokStartFailure::ModelUnavailable),
        ] {
            send_preparation_failure(&mut child, failure).await.unwrap();
            let error = read_preparation(&mut owner).await.unwrap_err();
            assert_eq!(error.downcast_ref::<PreparationFailure>(), Some(&failure));
        }
        write_frame(&mut child, &Observation::Prepared, COMMAND_BYTES)
            .await
            .unwrap();
        read_preparation(&mut owner).await.unwrap();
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

    #[test]
    fn a_missing_or_replaced_document_cannot_satisfy_the_start_revision() {
        let directory = tempfile::tempdir().unwrap();
        let store = DesktopSettingsStore::new(directory.path());
        assert!(matches!(
            read_start_settings(&store, [0; 32]),
            Err(PreparationFailure::SettingsChanged)
        ));
        assert!(!store.file_path().exists());

        let mut settings = DesktopSettings::default();
        store.open_writer().unwrap().save(&settings).unwrap();
        let revision = store.read_with_revision().unwrap().1.unwrap();
        let (lock, pinned) = read_start_settings(&store, revision).unwrap();
        assert_eq!(pinned, settings);
        drop(lock);

        settings.preferences.audio.system_audio_enabled = true;
        store.open_writer().unwrap().save(&settings).unwrap();
        assert!(matches!(
            read_start_settings(&store, revision),
            Err(PreparationFailure::SettingsChanged)
        ));
        assert_eq!(store.read_existing().unwrap(), settings);
    }

    #[tokio::test]
    async fn a_prepared_route_needs_a_separate_begin_command() {
        for (cloud, command, expected) in [
            (true, Command::RevokeCloudSpeech, false),
            (true, Command::BeginPreparedSession, true),
            (false, Command::End, false),
            (false, Command::BeginPreparedSession, true),
        ] {
            let (owner, child) = tokio::io::duplex(COMMAND_BYTES + 16);
            let (mut reader, mut writer) = tokio::io::split(child);
            let (mut owner_reader, mut owner_writer) = tokio::io::split(owner);
            let prepared = tokio::spawn(async move {
                let event = cloud.then(|| RevocationEvent::new().unwrap());
                await_admission(&mut reader, &mut writer, event.as_ref())
                    .await
                    .is_ok()
            });
            assert!(matches!(
                read_frame(&mut owner_reader, COMMAND_BYTES).await.unwrap(),
                Some(Observation::Prepared)
            ));
            assert!(!prepared.is_finished());
            send_command(&mut owner_writer, command).await.unwrap();
            assert_eq!(prepared.await.unwrap(), expected);
        }
    }

    #[tokio::test]
    async fn revocation_wins_over_an_already_buffered_cloud_begin() {
        use std::future::Future;

        let event = RevocationEvent::new().unwrap();
        let (owner, child) = tokio::io::duplex(COMMAND_BYTES + 16);
        let (mut reader, mut writer) = tokio::io::split(child);
        let (mut owner_reader, mut owner_writer) = tokio::io::split(owner);
        let admission = await_admission(&mut reader, &mut writer, Some(&event));
        tokio::pin!(admission);
        std::future::poll_fn(|cx| {
            assert!(admission.as_mut().poll(cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        assert!(matches!(
            read_frame(&mut owner_reader, COMMAND_BYTES).await.unwrap(),
            Some(Observation::Prepared)
        ));
        send_command(&mut owner_writer, Command::BeginPreparedSession)
            .await
            .unwrap();
        event.signal().unwrap();
        assert!(admission.await.is_err());
    }

    #[tokio::test]
    async fn revocation_wins_over_buffered_resume_and_source_retry_without_consuming_end() {
        let event = RevocationEvent::new().unwrap();
        let (mut owner, mut child) = tokio::io::duplex(COMMAND_BYTES + 16);
        send_command(
            &mut owner,
            Command::TogglePause {
                was_paused: true,
                requested_at: Some(10),
                interruption_revision: 1,
            },
        )
        .await
        .unwrap();
        for source in AudioSource::ALL {
            send_command(
                &mut owner,
                Command::ToggleSource {
                    source,
                    was_paused: true,
                    requested_at: Some(11),
                    interruption_revision: 1,
                },
            )
            .await
            .unwrap();
        }
        send_command(&mut owner, Command::ResumeMicrophone(1))
            .await
            .unwrap();
        send_command(&mut owner, Command::ResumeSystemAudio(1))
            .await
            .unwrap();
        send_command(&mut owner, Command::End).await.unwrap();
        event.signal().unwrap();
        for _ in 0..5 {
            assert!(matches!(
                receive_control(&mut child, Some(&event)).await.unwrap(),
                Some(Command::RevokeCloudSpeech)
            ));
        }
        assert!(matches!(
            receive_control(&mut child, Some(&event)).await.unwrap(),
            Some(Command::End)
        ));
    }

    #[test]
    fn the_child_requires_linked_local_speech_and_an_explicit_capture_scope() {
        let mut settings = DesktopSettings::default();
        assert_eq!(capture_scope(&settings), Some(CaptureScope::MicrophoneOnly));

        settings.preferences.audio.system_audio_enabled = true;
        assert_eq!(
            capture_scope(&settings),
            Some(CaptureScope::Application(None))
        );
        settings.preferences.audio.application_bundle_id = Some(r"C:\Apps\meeting.exe".into());
        assert_eq!(
            capture_scope(&settings),
            Some(CaptureScope::Application(Some(r"C:\Apps\meeting.exe")))
        );

        settings.preferences.audio.system_scope = SystemAudioScope::AllSystemAudio;
        assert_eq!(capture_scope(&settings), Some(CaptureScope::AllSystemAudio));
        settings.preferences.audio.system_audio_enabled = false;
        assert_eq!(capture_scope(&settings), Some(CaptureScope::MicrophoneOnly));
        settings.preferences.audio.microphone_enabled = false;
        assert!(capture_scope(&settings).is_none());
        settings.preferences.audio.microphone_enabled = true;
        settings.local_speech = DesktopLocalSpeechModel::Whisper {
            model_id: "whisper-base-q5_1".into(),
        };
        assert_eq!(
            capture_scope(&settings),
            WHISPER_ENGINE_LINKED.then_some(CaptureScope::MicrophoneOnly)
        );

        settings.preferences.audio.system_audio_enabled = true;
        settings.preferences.audio.system_scope = SystemAudioScope::Application;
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

    #[test]
    fn the_child_admits_saved_api_and_custom_answers_without_starting_requests() {
        let mut settings = DesktopSettings::default();
        settings.preferences.audio.microphone_enabled = true;
        settings.api_answer = Some(ApiAnswerSettings::new(
            ApiAnswerProvider::OpenAi,
            "fixture-model".into(),
        ));
        assert!(eligible(&settings));

        let endpoint =
            CustomAnswerEndpoint::new("http://127.0.0.1:9/v1", CustomAnswerAuth::None).unwrap();
        settings
            .select_custom_answer(Some(
                CustomAnswerSettings::new(endpoint, "fixture-model".into()).unwrap(),
            ))
            .unwrap();
        assert!(eligible(&settings));
        settings.preferences.ai.automatic_answers = true;
        assert!(matches!(
            prepare_answers(&mut settings),
            Ok(MeetingAnswers::Custom { .. })
        ));
        assert!(!settings.preferences.ai.automatic_answers);
    }

    #[test]
    fn the_child_can_admit_only_an_exact_first_party_grok_model() {
        let mut settings = DesktopSettings::default();
        settings.preferences.audio.microphone_enabled = true;
        settings.grok_build_answer = Some(GrokBuildAnswerSettings {
            model: GrokBuildAnswerSettings::FIRST_PARTY_MODELS[0].into(),
        });
        assert!(eligible(&settings));
        settings.grok_build_answer.as_mut().unwrap().model = "auto".into();
        assert!(!eligible(&settings));
    }

    #[test]
    fn a_selected_plan_cannot_open_an_answer_route_without_the_relay() {
        let mut settings = DesktopSettings::default();
        settings.preferences.audio.microphone_enabled = true;
        settings.chatgpt_answer = Some(freely_storage::ChatGptPlanAnswerSettings {
            account_id: Uuid::new_v4(),
            model_slug: "fixture-plan-model".into(),
        });
        assert!(eligible(&settings));
        assert!(matches!(
            prepare_answers(&mut settings),
            Err(PreparationFailure::AnswerConnection)
        ));
        let mut speech_only = super::super::meeting_settings(settings, true);
        assert!(speech_only.chatgpt_answer.is_none());
        assert!(!prepare_answers(&mut speech_only).unwrap().has_answers());
    }

    #[test]
    fn transcription_only_drops_saved_answers_but_keeps_the_exact_speech_grant() {
        use crate::windows_app::speech_setup::SpeechConsent;
        use freely_storage::{CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings};

        let mut saved = DesktopSettings::default();
        saved.api_answer = Some(ApiAnswerSettings::new(
            ApiAnswerProvider::OpenAi,
            "fixture-model".into(),
        ));
        saved.approve_automatic_answers(true).unwrap();
        let cloud = CloudSpeechSettings::new(
            CloudSpeechProvider::Deepgram,
            CloudSpeechRegion::EuropeanUnion,
            "nova-3".into(),
        );
        saved.cloud_speech = Some(cloud.clone());
        let revision = [7; 32];
        let consent = SpeechConsent {
            settings: cloud,
            audio: saved.preferences.audio.clone(),
        };
        let approved = SpeechStart::approve(&consent, &revision).unwrap();
        let mut meeting = super::super::meeting_settings(saved.clone(), true);
        assert!(meeting.api_answer.is_none());
        assert!(!meeting.preferences.ai.automatic_answers);
        assert!(!meeting.preferences.ai.local_speech_triggers_answers);
        assert!(!prepare_answers(&mut meeting).unwrap().has_answers());
        assert!(SpeechStart::Local.validate(&meeting, &revision).is_err());
        assert!(approved.validate(&meeting, &revision).is_ok());
        assert!(approved.validate(&meeting, &[8; 32]).is_err());

        let next = super::super::meeting_settings(saved.clone(), false);
        assert_eq!(next, saved);
        assert!(next.preferences.ai.automatic_answers);
        assert!(next.api_answer.is_some());
    }

    #[test]
    fn owned_start_requires_the_panels_explicit_answer_choice() {
        let start = Command::Start {
            revision: [11; 32],
            speech: SpeechStart::Local,
            transcription_only: true,
            revoke_handle: None,
            context: MeetingContext::default(),
            grok_workspace: None,
            plan_nonce: None,
        };
        let mut wire = serde_json::to_value(start).unwrap();
        assert!(matches!(
            serde_json::from_value::<Command>(wire.clone()).unwrap(),
            Command::Start {
                transcription_only: true,
                ..
            }
        ));
        wire["start"]
            .as_object_mut()
            .unwrap()
            .remove("transcription_only");
        assert!(serde_json::from_value::<Command>(wire).is_err());
    }

    #[tokio::test]
    async fn start_wire_preserves_bounded_temporary_context() {
        let max_escaped = "\\\"\n".repeat(MAX_CONTEXT_FIELD_BYTES / 3);
        assert_eq!(max_escaped.len(), MAX_CONTEXT_FIELD_BYTES);
        let (mut owner, mut child) = tokio::io::duplex(COMMAND_BYTES + 8);
        let workspace = Uuid::new_v4();
        for (notes, pinned_facts) in [
            (max_escaped.clone(), max_escaped),
            ("Meeting notes\nДоговорённости".into(), "Факт 🤝".into()),
        ] {
            send_command(
                &mut owner,
                Command::Start {
                    revision: [255; 32],
                    transcription_only: false,
                    speech: SpeechStart::ConfirmedCloud {
                        consent_digest: [255; 32],
                    },
                    revoke_handle: Some(u64::MAX),
                    context: MeetingContext {
                        notes: notes.clone(),
                        pinned_facts: pinned_facts.clone(),
                    },
                    grok_workspace: Some(workspace),
                    plan_nonce: None,
                },
            )
            .await
            .unwrap();
            let Some(Command::Start {
                context,
                grok_workspace,
                ..
            }) = read_frame(&mut child, COMMAND_BYTES).await.unwrap()
            else {
                panic!("expected a Windows meeting Start");
            };
            validate_context(&context).unwrap();
            assert_eq!(context.notes, notes);
            assert_eq!(context.pinned_facts, pinned_facts);
            assert_eq!(grok_workspace, Some(workspace));
        }
    }

    #[test]
    fn start_context_preserves_empty_fields_and_rejects_invalid_input() {
        assert!(validate_context(&MeetingContext::default()).is_ok());
        for invalid in [
            "x".repeat(MAX_CONTEXT_FIELD_BYTES + 1),
            "null\0control".into(),
            "carriage\rreturn".into(),
            "tab\tcontrol".into(),
        ] {
            assert!(validate_context(&MeetingContext {
                notes: invalid.clone(),
                pinned_facts: String::new(),
            })
            .is_err());
            assert!(validate_context(&MeetingContext {
                notes: String::new(),
                pinned_facts: invalid,
            })
            .is_err());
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

        for edit in [
            freely_app::AnswerEdit::Freeze,
            freely_app::AnswerEdit::Unfreeze,
            freely_app::AnswerEdit::Detailed,
            freely_app::AnswerEdit::Clear,
        ] {
            send_command(&mut sender, Command::EditAnswer { generation, edit })
                .await
                .unwrap();
            assert!(matches!(
                receive_control(&mut receiver, None).await.unwrap(),
                Some(Command::EditAnswer { generation: id, edit: received })
                    if id == generation && received == edit
            ));
        }

        for source in AudioSource::ALL {
            send_command(
                &mut sender,
                Command::ToggleSource {
                    source,
                    was_paused: true,
                    requested_at: Some(14),
                    interruption_revision: 3,
                },
            )
            .await
            .unwrap();
            assert!(matches!(
                receive_control(&mut receiver, None).await.unwrap(),
                Some(Command::ToggleSource {
                    source: received,
                    was_paused: true,
                    requested_at: Some(14),
                    interruption_revision: 3,
                }) if source == received
            ));
        }
        send_command(&mut sender, Command::ResumeMicrophone(3))
            .await
            .unwrap();
        assert!(matches!(
            read_frame::<Command>(&mut receiver, COMMAND_BYTES)
                .await
                .unwrap(),
            Some(Command::ResumeMicrophone(3))
        ));
        assert_eq!(
            serde_json::to_value(Command::ResumeMicrophone(3)).unwrap(),
            serde_json::json!({"resume_microphone": 3})
        );
        send_command(&mut sender, Command::ResumeSystemAudio(4))
            .await
            .unwrap();
        assert!(matches!(
            read_frame::<Command>(&mut receiver, COMMAND_BYTES)
                .await
                .unwrap(),
            Some(Command::ResumeSystemAudio(4))
        ));
    }
}
