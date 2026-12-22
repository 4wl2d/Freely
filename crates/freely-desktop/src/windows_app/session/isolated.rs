//! GPUI's handle to a meeting running in a separate Windows Job.
//!
//! The panel owns the launch, credentials relay and all screen sources. The
//! supervisor authenticates and retires the Job, and transport keeps one reader
//! and one writer on the session pipe. In the child, preparation checks the
//! committed settings and speech grant before dispatch starts the meeting loop.

mod child;
mod preparation;
mod protocol;
mod supervisor;
mod transport;

pub(in crate::windows_app) use super::process::CHILD_FLAG;
pub(in crate::windows_app) use child::run_child;

use super::automatic_owner::AutoOwner;
use super::chatgpt_relay::{PlanAdmission, PlanOwner};
use super::cloud_consent::SpeechStart;
use super::diagnostics::OwnerDiagnostics;
use super::grok::{GrokCleanupFailed, GrokStartFailure, GrokWorkspace};
use super::observation::PreparationFailure;
use super::revocation::RevocationEvent;
use super::vision::{PendingVisual, VisualOwner, VisualRequest};
use super::END_GRACE;
use anyhow::{anyhow, ensure, Result};
use freely_app::{AnswerRetry, AppStateSlices, QuickAction, SessionStatusSlice};
use freely_core::{AudioSource, GenerationId, SessionPhase, VisualSnapshotId};
use freely_desktop::chatgpt_plan::DesktopChatGptSession;
use freely_desktop::windows_screen_context::{
    ReviewedAutomaticScope, ScreenContextError, ScreenPreview, WindowsScreenSource,
};
use freely_desktop::windows_session::{CaptureAdmission, Meeting, MeetingContext};
use freely_storage::{DesktopSettings, DesktopSettingsStore};
use parking_lot::Mutex;
use protocol::{valid_question, validate_context, Command};
use std::sync::Arc;
use std::time::Duration;
use tokio::runtime::Handle;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{timeout, Instant};
use uuid::Uuid;

const COMMAND_QUEUE: usize = 4;
const CONNECT_GRACE: Duration = Duration::from_secs(5);
const CONTROL_GRACE: Duration = Duration::from_millis(500);

/// Shown when a command finds the queue to the meeting process full. The
/// panel's feedback words it in both languages.
pub(in crate::windows_app) const MEETING_BUSY: &str = "The meeting is busy. Try again.";

pub(in crate::windows_app) fn requested() -> bool {
    // The direct session remains available for explicit QA comparison.
    !std::env::var_os("FREELY_SEPARATE_LOCAL_SESSION").is_some_and(|value| value == "0")
}

pub(in crate::windows_app) fn eligible(settings: &DesktopSettings) -> bool {
    preparation::capture_scope(settings).is_some()
}

// Shared only between the panel and its supervisor. A diagnostic recording
// can outlive the meeting, so it has its own handle.
#[derive(Default)]
struct OwnerState {
    slices: AppStateSlices,
    diagnostics: Arc<OwnerDiagnostics>,
    visual: VisualOwner,
    automatic: AutoOwner,
    revocation_event: Option<RevocationEvent>,
}

struct StartSettings {
    revision: [u8; 32],
    speech: SpeechStart,
    transcription_only: bool,
    context: MeetingContext,
    admission: CaptureAdmission,
}

// A busy FIFO must never prevent the panel from stopping an answer, revoking
// cloud audio or ending the meeting. Those commands have their own watches.
struct Controls {
    incoming: mpsc::Receiver<Command>,
    visual_incoming: mpsc::Receiver<PendingVisual>,
    automatic_incoming: mpsc::Receiver<VisualSnapshotId>,
    stops: watch::Receiver<Option<GenerationId>>,
    revoking: watch::Receiver<Option<Instant>>,
    ending: watch::Receiver<Option<Instant>>,
}

pub(super) struct IsolatedMeeting {
    state: Arc<OwnerState>,
    commands: mpsc::Sender<Command>,
    visual_commands: mpsc::Sender<PendingVisual>,
    automatic_commands: mpsc::Sender<VisualSnapshotId>,
    answer_stop: watch::Sender<Option<GenerationId>>,
    plan_admission: Option<Arc<PlanAdmission>>,
    revoke: watch::Sender<Option<Instant>>,
    end: watch::Sender<Option<Instant>>,
    owner: Mutex<Option<JoinHandle<Result<()>>>>,
}

#[derive(Debug, thiserror::Error)]
#[error("The previous Windows meeting's shutdown could not be confirmed.")]
pub(in crate::windows_app) struct UnconfirmedRetirement;

#[derive(Debug, thiserror::Error)]
#[error("Could not start the Windows meeting process. Try starting the meeting again.")]
pub(super) struct SessionLaunchFailed;

#[derive(Debug, thiserror::Error)]
#[error("The ChatGPT plan transport stopped after the meeting deadline.")]
struct PlanRetirementLate;

impl IsolatedMeeting {
    fn channels(
        state: Arc<OwnerState>,
        plan_admission: Option<Arc<PlanAdmission>>,
    ) -> (Self, Controls) {
        let (commands, incoming) = mpsc::channel(COMMAND_QUEUE);
        let (visual_commands, visual_incoming) = mpsc::channel(1);
        let (automatic_commands, automatic_incoming) = mpsc::channel(1);
        let (answer_stop, stops) = watch::channel(None);
        let (revoke, revoking) = watch::channel(None);
        let (end, ending) = watch::channel(None);
        let meeting = Self {
            state,
            commands,
            visual_commands,
            automatic_commands,
            answer_stop,
            plan_admission,
            revoke,
            end,
            owner: Mutex::new(None),
        };
        let controls = Controls {
            incoming,
            visual_incoming,
            automatic_incoming,
            stops,
            revoking,
            ending,
        };
        (meeting, controls)
    }

    #[cfg(test)]
    pub(super) fn surface_fixture() -> Self {
        // No reader, worker, or capture process is started for visual fixtures.
        Self::channels(Arc::default(), None).0
    }

    /// A fixture that takes commands, up to a full queue, while the returned
    /// guard lives.
    #[cfg(test)]
    pub(super) fn listening_fixture() -> (Self, impl Sized) {
        Self::channels(Arc::default(), None)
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
        let revocation_event = matches!(speech, SpeechStart::ConfirmedCloud { .. })
            .then(RevocationEvent::new)
            .transpose()?;
        let workspace = grok_build
            .then(|| {
                let directory = DesktopSettingsStore::default_directory()
                    .map_err(|_| GrokStartFailure::Unavailable)?;
                GrokWorkspace::create(&directory).map_err(|_| GrokStartFailure::Unavailable)
            })
            .transpose()?;
        let state = Arc::new(OwnerState {
            revocation_event,
            ..OwnerState::default()
        });
        state
            .slices
            .session_status
            .send_replace(SessionStatusSlice {
                phase: SessionPhase::Preparing,
                preparation_stage: grok_build
                    .then(|| "Verifying the Grok Build subscription…".into()),
                ..SessionStatusSlice::default()
            });
        let plan = plan.map(PlanOwner::new);
        let (mut meeting, controls) =
            Self::channels(Arc::clone(&state), plan.as_ref().map(PlanOwner::admission));
        let start = StartSettings {
            revision,
            speech,
            context,
            transcription_only,
            admission,
        };
        *meeting.owner.get_mut() = Some(runtime.spawn(async move {
            let result = supervisor::supervise(start, workspace, plan, controls, &state).await;
            state.visual.retire();
            result
        }));
        Ok(meeting)
    }

    pub(super) fn slices(&self) -> &AppStateSlices {
        &self.state.slices
    }

    pub(super) fn diagnostics(&self) -> Arc<OwnerDiagnostics> {
        Arc::clone(&self.state.diagnostics)
    }

    pub(super) async fn refresh_diagnostics(&self) {
        let session_id = self.state.slices.session_status.borrow().session_id;
        let Some(session_id) = session_id.filter(|_| self.end.borrow().is_none()) else {
            return;
        };
        let Some((request_id, wait)) = self.state.diagnostics.begin_request(session_id) else {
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
        self.state.diagnostics.cancel_request(request_id);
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
        let Some(event) = &self.state.revocation_event else {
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

    /// Whether the request is on its way to the meeting process. One that is
    /// not never gets an answer or a refusal, so nothing may wait for it. The
    /// same holds for a question, Retry and an answer edit.
    pub(super) fn quick_action(&self, action: QuickAction) -> bool {
        self.queue(Command::QuickAction { action })
    }

    pub(super) fn ask_question(&self, question: &str) -> bool {
        valid_question(question)
            && self.queue(Command::Ask {
                question: question.to_owned(),
            })
    }

    pub(super) fn stop_answer(&self, generation: GenerationId) {
        if let Some(plan) = &self.plan_admission {
            plan.stop(generation.raw_value());
        }
        self.state
            .visual
            .stop_upload(&self.state.slices.answer.borrow(), generation);
        self.state.automatic.stop(generation);
        self.answer_stop.send_replace(Some(generation));
    }

    pub(super) fn retry_answer(&self, generation: GenerationId) -> bool {
        self.queue(Command::RetryAnswer { generation })
    }

    pub(super) fn edit_answer(
        &self,
        generation: GenerationId,
        edit: freely_app::AnswerEdit,
    ) -> bool {
        self.queue(Command::EditAnswer { generation, edit })
    }

    pub(super) fn can_retry_screen(&self, generation: GenerationId) -> bool {
        self.state.slices.answer.borrow().controls.retry == Some(AnswerRetry::Screen(generation))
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
        self.state.automatic.revoke();
        let (pending, received) = self.state.visual.prepare(
            frame,
            before_approval,
            remaining,
            action,
            source,
            &self.end,
        )?;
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
        self.state.visual.retire();
        let (grant, ready) = self.state.automatic.prepare(scope, session, &self.end)?;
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
        let status = self.state.slices.session_status.borrow();
        if !matches!(
            status.phase,
            SessionPhase::Running | SessionPhase::Recovering
        ) {
            return None;
        }
        status.session_id
    }

    pub(super) fn automatic_screen_is_active(&self) -> bool {
        self.state.automatic.is_active()
    }

    /// Another picture is being chosen. Finished answers from approved
    /// pictures stay, and the meeting process gives up the one it still
    /// writes. If it cannot be told so, everything is withdrawn.
    pub(super) fn review_screen(&self) {
        self.state.automatic.revoke();
        if self.state.visual.settle() && self.commands.try_send(Command::ReviewScreen).is_err() {
            self.state.visual.retire();
        }
    }

    pub(super) fn revoke_screen(&self) {
        self.state.visual.retire();
        self.state.automatic.revoke();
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

    /// Whether the command was queued. A full queue says so in the status,
    /// but the refusal count stays the meeting process's own: its next status
    /// replaces this one.
    fn queue(&self, command: Command) -> bool {
        if self.end.borrow().is_some() {
            return false;
        }
        match self.commands.try_send(command) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.state
                    .slices
                    .session_status
                    .send_modify(|status| status.error = Some(MEETING_BUSY.into()));
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }

    pub(super) async fn stop(&self) -> Result<()> {
        let deadline = self.begin_end();
        let owner = self.owner.lock().take().ok_or(UnconfirmedRetirement)?;
        let (owner, native) = tokio::join!(owner, self.state.automatic.drain(deadline));
        let native_on_time = native.map_err(|_| UnconfirmedRetirement)?;
        owner.map_err(|_| UnconfirmedRetirement)?.map_err(|error| {
            if error.is::<PreparationFailure>()
                || error.is::<SessionLaunchFailed>()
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
            let deadline = stop_deadline(self.state.revocation_event.as_ref());
            *requested = Some(requested.map_or(deadline, |earlier| earlier.min(deadline)));
        });
    }
}

impl Drop for IsolatedMeeting {
    fn drop(&mut self) {
        // The last handle may disappear before the async supervisor next runs.
        // Withdraw the duplicated cloud-audio permission synchronously, just as
        // for explicit End. Closing the command channel alone does not signal it.
        self.begin_end();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn losing_the_last_panel_handle_revokes_cloud_audio_before_the_owner_runs() {
        let state = Arc::new(OwnerState {
            revocation_event: Some(RevocationEvent::new().unwrap()),
            ..OwnerState::default()
        });
        let event = state.revocation_event.as_ref().unwrap();
        let (meeting, controls) = IsolatedMeeting::channels(Arc::clone(&state), None);
        assert!(!event.is_signalled());
        assert!(controls.ending.borrow().is_none());
        drop(meeting);
        assert!(event.is_signalled());
        assert!(controls.ending.borrow().is_some());
    }

    #[test]
    fn a_full_command_queue_cannot_delay_or_extend_end() {
        let (meeting, controls) = IsolatedMeeting::channels(Arc::default(), None);
        for _ in 0..COMMAND_QUEUE {
            assert!(meeting.quick_action(QuickAction::Hint));
        }
        assert_eq!(meeting.commands.capacity(), 0);
        let first = meeting.begin_end();
        assert_eq!(meeting.begin_end(), first);
        drop(meeting);
        assert_eq!(*controls.ending.borrow(), Some(first));
    }

    #[test]
    fn controls_queued_after_end_cannot_replace_the_final_status() {
        let (meeting, mut controls) = IsolatedMeeting::channels(Arc::default(), None);
        meeting.begin_end();
        for _ in 0..=COMMAND_QUEUE {
            assert!(!meeting.quick_action(QuickAction::Hint));
        }
        assert_eq!(answer_requests(&meeting), [false; 4]);
        assert!(controls.incoming.try_recv().is_err());
        assert!(meeting.slices().session_status.borrow().error.is_none());
    }

    /// Whether the meeting took each kind of answer request.
    fn answer_requests(meeting: &IsolatedMeeting) -> [bool; 4] {
        let generation = GenerationId::new();
        [
            meeting.quick_action(QuickAction::Hint),
            meeting.ask_question("What is the budget?"),
            meeting.retry_answer(generation),
            meeting.edit_answer(generation, freely_app::AnswerEdit::Detailed),
        ]
    }

    #[test]
    fn only_a_queued_answer_request_counts_as_taken() {
        let (meeting, mut controls) = IsolatedMeeting::channels(Arc::default(), None);
        let status = || {
            let status = meeting.slices().session_status.borrow();
            (status.error.clone(), status.refusal_revision)
        };
        // A question the meeting process would reject never takes a slot.
        for invalid in ["", " \n ", "bell\u{7}"] {
            assert!(!meeting.ask_question(invalid));
        }
        assert_eq!(meeting.commands.capacity(), COMMAND_QUEUE);
        assert_eq!(answer_requests(&meeting), [true; 4]);
        assert_eq!(status(), (None, 0));
        // A full queue takes none of them and says so. The refusal count is
        // mirrored from the meeting process and never moves here.
        assert_eq!(meeting.commands.capacity(), 0);
        assert_eq!(answer_requests(&meeting), [false; 4]);
        assert_eq!(status(), (Some(MEETING_BUSY.into()), 0));
        // Once the process reads a command there is room for another.
        assert!(matches!(
            controls.incoming.try_recv(),
            Ok(Command::QuickAction {
                action: QuickAction::Hint
            })
        ));
        assert!(meeting.quick_action(QuickAction::Say));
        // A process that is gone takes nothing either.
        drop(controls);
        assert_eq!(answer_requests(&meeting), [false; 4]);
        assert_eq!(status(), (Some(MEETING_BUSY.into()), 0));
    }
}
