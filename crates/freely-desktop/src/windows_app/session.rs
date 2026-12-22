//! GPUI-facing meeting API. Installed builds normally use the isolated
//! child. The direct backend remains available for explicit QA comparisons.
//! Keep process ownership in `isolated` and native session policy in the
//! desktop library's `windows_session` module.

mod automatic_child;
mod automatic_owner;
mod automatic_wire;
mod chatgpt_relay;
pub(super) mod cloud_consent;
pub(super) mod diagnostics;
mod grok;
pub(super) mod grok_workspace;
pub(super) mod isolated;
mod local_model;
mod observation;
mod process;
mod revocation;
mod vision;
mod wire_types;

pub(super) use freely_desktop::windows_session::{MeetingAnswers, ScreenApproval};
pub(super) use local_model::{model_bytes, prepare_models, LocalModelPreparation};
pub(super) use observation::DISCONNECTED;

use anyhow::Result;
use freely_app::{
    AppStateSlices, AudioCaptureBackend, CloudSpeechGrant, QuickAction, ScreenCapturing,
};
use freely_core::{AudioSource, GenerationId, ScreenContextMode};
use freely_desktop::chatgpt_plan::DesktopChatGptSession;
use freely_desktop::windows_screen_context::{
    ScreenContextError, ScreenCrop, ScreenPreview, WindowsScreenContext, WindowsScreenSource,
};
use freely_desktop::windows_session::{Meeting as NativeMeeting, MeetingContext};
use freely_storage::{AppPreferences, DesktopSettings};
use freely_stt::SpeechEngine;
use std::sync::Arc;
use std::time::Duration;
use tokio::runtime::Handle;
use tokio::sync::oneshot;
use tokio::time::Instant;

const END_GRACE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reconnect {
    Speech,
    Answers,
}

/// The child can reject a saved connection before capture. A worker launch or
/// transport failure alone says nothing about the saved credential.
pub(super) fn reconnect_required(error: &anyhow::Error) -> Option<Reconnect> {
    use freely_stt::CloudSpeechError;
    use grok::GrokStartFailure;
    use observation::PreparationFailure;

    if error.downcast_ref::<CloudSpeechError>() == Some(&CloudSpeechError::Authentication) {
        return Some(Reconnect::Speech);
    }
    match error.downcast_ref::<PreparationFailure>()? {
        PreparationFailure::CloudSpeech(CloudSpeechError::Authentication) => {
            Some(Reconnect::Speech)
        }
        PreparationFailure::GrokBuild(
            GrokStartFailure::SignInRequired
            | GrokStartFailure::NotInstalled
            | GrokStartFailure::ModelUnavailable,
        ) => Some(Reconnect::Answers),
        _ => None,
    }
}

/// Everything the session itself says when a meeting cannot start.
#[cfg(test)]
pub(super) fn start_failures() -> Vec<String> {
    use grok::GrokStartFailure;
    use observation::PreparationFailure;

    let grok = [
        GrokStartFailure::NotInstalled,
        GrokStartFailure::SignInRequired,
        GrokStartFailure::ModelUnavailable,
        GrokStartFailure::SettingsChanged,
        GrokStartFailure::Unavailable,
    ];
    [
        PreparationFailure::SettingsChanged,
        PreparationFailure::AnswerConnection,
    ]
    .into_iter()
    .chain(grok.map(PreparationFailure::GrokBuild))
    .map(|failure| failure.to_string())
    .chain([isolated::SessionLaunchFailed.to_string()])
    .collect()
}

#[cfg(test)]
#[test]
fn reconnect_requires_a_typed_preparation_error() {
    use freely_stt::CloudSpeechError;
    use grok::GrokStartFailure;
    use observation::PreparationFailure;

    assert_eq!(
        reconnect_required(&CloudSpeechError::Authentication.into()),
        Some(Reconnect::Speech)
    );
    for (failure, expected) in [
        (
            PreparationFailure::CloudSpeech(CloudSpeechError::Authentication),
            Some(Reconnect::Speech),
        ),
        (
            PreparationFailure::GrokBuild(GrokStartFailure::SignInRequired),
            Some(Reconnect::Answers),
        ),
        (
            PreparationFailure::GrokBuild(GrokStartFailure::Unavailable),
            None,
        ),
        (PreparationFailure::SettingsChanged, None),
        (PreparationFailure::AnswerConnection, None),
    ] {
        assert_eq!(reconnect_required(&failure.into()), expected);
    }
}

pub(super) struct Meeting {
    backend: MeetingBackend,
    pub(super) screen: Arc<WindowsScreenContext>,
}

enum MeetingBackend {
    Direct(Arc<NativeMeeting>),
    Isolated(isolated::IsolatedMeeting),
}

impl Meeting {
    #[cfg(test)]
    pub(super) fn surface_fixture() -> Arc<Self> {
        Arc::new(Self {
            backend: MeetingBackend::Isolated(isolated::IsolatedMeeting::surface_fixture()),
            screen: Arc::new(WindowsScreenContext::new(None)),
        })
    }

    /// As `surface_fixture`, but it takes commands, up to a full queue, while
    /// the returned guard lives.
    #[cfg(test)]
    pub(super) fn listening_fixture() -> (Arc<Self>, impl Sized) {
        let (meeting, guard) = isolated::IsolatedMeeting::listening_fixture();
        let meeting = Arc::new(Self {
            backend: MeetingBackend::Isolated(meeting),
            screen: Arc::new(WindowsScreenContext::new(None)),
        });
        (meeting, guard)
    }

    fn direct(meeting: Arc<NativeMeeting>) -> Arc<Self> {
        Arc::new(Self {
            screen: Arc::clone(&meeting.screen),
            backend: MeetingBackend::Direct(meeting),
        })
    }

    pub(super) fn is_isolated(&self) -> bool {
        matches!(&self.backend, MeetingBackend::Isolated(_))
    }

    pub(super) fn owned_diagnostics(&self) -> Option<Arc<diagnostics::OwnerDiagnostics>> {
        match &self.backend {
            MeetingBackend::Direct(_) => None,
            MeetingBackend::Isolated(meeting) => Some(meeting.diagnostics()),
        }
    }

    pub(super) async fn refresh_owned_diagnostics(&self) {
        if let MeetingBackend::Isolated(meeting) = &self.backend {
            meeting.refresh_diagnostics().await;
        }
    }

    pub(super) fn start(
        capture: Arc<dyn AudioCaptureBackend>,
        engine: Arc<dyn SpeechEngine>,
        preferences: AppPreferences,
        answers: MeetingAnswers,
        context: MeetingContext,
        runtime: &Handle,
    ) -> Result<Arc<Self>> {
        Ok(Self::direct(NativeMeeting::start(
            capture,
            engine,
            preferences,
            answers,
            context,
            runtime,
        )?))
    }

    pub(super) fn start_cloud(
        capture: Arc<dyn AudioCaptureBackend>,
        preferences: AppPreferences,
        answers: MeetingAnswers,
        grant: CloudSpeechGrant,
        context: MeetingContext,
        runtime: &Handle,
    ) -> Result<Arc<Self>> {
        Ok(Self::direct(NativeMeeting::start_cloud(
            capture,
            preferences,
            answers,
            grant,
            context,
            runtime,
        )?))
    }

    pub(super) fn start_isolated(
        revision: [u8; 32],
        speech: cloud_consent::SpeechStart,
        context: MeetingContext,
        transcription_only: bool,
        settings: &DesktopSettings,
        plan: Option<DesktopChatGptSession>,
        runtime: &Handle,
    ) -> Result<Arc<Self>> {
        let api = settings
            .api_answer
            .as_ref()
            .filter(|_| !transcription_only && settings.local_answer.is_none());
        Ok(Arc::new(Self {
            screen: Arc::new(WindowsScreenContext::new(api)),
            backend: MeetingBackend::Isolated(isolated::IsolatedMeeting::start(
                revision,
                speech,
                context,
                transcription_only,
                settings.grok_build_answer.is_some(),
                plan,
                runtime,
            )?),
        }))
    }

    pub(super) fn slices(&self) -> &AppStateSlices {
        match &self.backend {
            MeetingBackend::Direct(meeting) => meeting.slices(),
            MeetingBackend::Isolated(meeting) => meeting.slices(),
        }
    }

    pub(super) fn pause_or_resume(
        &self,
        runtime: &Handle,
        was_paused: bool,
        interruption_revision: u64,
    ) {
        let requested_at = freely_desktop::clock::now_ns();
        match &self.backend {
            MeetingBackend::Direct(meeting) => {
                meeting.pause_or_resume(runtime, was_paused, requested_at, interruption_revision);
            }
            MeetingBackend::Isolated(meeting) => {
                meeting.toggle_pause(was_paused, requested_at, interruption_revision)
            }
        }
    }

    pub(super) fn pause_or_resume_source(
        &self,
        source: AudioSource,
        was_paused: bool,
        interruption_revision: u64,
        runtime: &Handle,
    ) {
        let requested_at = freely_desktop::clock::now_ns();
        match &self.backend {
            MeetingBackend::Direct(meeting) => {
                meeting.pause_or_resume_source(
                    source,
                    was_paused,
                    requested_at,
                    interruption_revision,
                    runtime,
                );
            }
            MeetingBackend::Isolated(meeting) => {
                meeting.toggle_source(source, was_paused, requested_at, interruption_revision);
            }
        }
    }

    pub(super) fn resume_failed_source(
        &self,
        source: AudioSource,
        interruption_revision: u64,
        runtime: &Handle,
    ) {
        match &self.backend {
            MeetingBackend::Direct(meeting) => {
                meeting.resume_failed_source(source, interruption_revision, runtime)
            }
            MeetingBackend::Isolated(meeting) => {
                meeting.resume_failed_source(source, interruption_revision)
            }
        }
    }

    pub(super) async fn stop(self: Arc<Self>) -> Result<()> {
        match &self.backend {
            MeetingBackend::Direct(meeting) => Arc::clone(meeting).stop().await,
            MeetingBackend::Isolated(meeting) => meeting.stop().await,
        }
    }

    pub(super) fn begin_end(&self, runtime: &Handle) -> Instant {
        self.screen.close_capture_workers();
        match &self.backend {
            MeetingBackend::Direct(meeting) => {
                let deadline = Instant::now() + END_GRACE;
                meeting.revoke_screen(runtime);
                deadline
            }
            MeetingBackend::Isolated(meeting) => {
                let deadline = meeting.begin_end();
                self.screen.clear();
                deadline
            }
        }
    }

    pub(super) fn revoke_cloud_speech(&self, runtime: &Handle) -> bool {
        match &self.backend {
            MeetingBackend::Direct(meeting) => meeting.revoke_cloud_speech(runtime),
            MeetingBackend::Isolated(meeting) => meeting.revoke_cloud_speech(),
        }
    }

    pub(super) fn select_screen(
        &self,
        source: WindowsScreenSource,
        crop: Option<ScreenCrop>,
        runtime: &Handle,
    ) -> Result<(), ScreenContextError> {
        match &self.backend {
            MeetingBackend::Direct(meeting) => meeting.select_screen(source, crop, runtime),
            MeetingBackend::Isolated(meeting) => {
                meeting.review_screen();
                let scope = self.screen.select_source(source, crop)?;
                self.screen.configure(ScreenContextMode::Off, Some(scope));
                Ok(())
            }
        }
    }

    pub(super) fn supports_automatic_screen(&self) -> bool {
        match &self.backend {
            MeetingBackend::Direct(_) => true,
            MeetingBackend::Isolated(meeting) => {
                self.screen.recipient().is_some() && meeting.automatic_screen_can_prepare()
            }
        }
    }

    pub(super) fn automatic_screen_is_active(&self) -> bool {
        match &self.backend {
            MeetingBackend::Direct(_) => true,
            MeetingBackend::Isolated(meeting) => meeting.automatic_screen_is_active(),
        }
    }

    pub(super) fn confirm_screen(
        &self,
        preview: &ScreenPreview,
        approval: ScreenApproval<'_>,
        source: Option<&WindowsScreenSource>,
        runtime: &Handle,
    ) -> Result<Option<oneshot::Receiver<bool>>, ScreenContextError> {
        match &self.backend {
            MeetingBackend::Direct(meeting) => {
                meeting.confirm_screen(preview, approval, runtime)?;
                Ok(None)
            }
            MeetingBackend::Isolated(meeting) => {
                let action = match approval {
                    ScreenApproval::Question(question) => {
                        vision::VisualRequest::Question(question.to_owned())
                    }
                    ScreenApproval::Retry(generation) => vision::VisualRequest::Retry(generation),
                    ScreenApproval::Automatic => {
                        if !self.supports_automatic_screen() {
                            return Err(ScreenContextError::ConfirmationRequired);
                        }
                        let scope = self
                            .screen
                            .take_reviewed_automatic_scope(preview.id, &preview.recipient)?;
                        return meeting.submit_automatic_scope(scope).map(Some);
                    }
                };
                let source = source.ok_or(ScreenContextError::SelectionRequired)?;
                let now = freely_desktop::clock::now_ns().ok_or(ScreenContextError::Stale)?;
                let (reviewed, remaining) = self
                    .screen
                    .take_reviewed_frame(preview.id, &preview.recipient)?;
                meeting
                    .submit_reviewed_screen(reviewed, now, remaining, action, source)
                    .map(Some)
            }
        }
    }

    /// Leaves the picture under review, for another one or for none.
    /// Finished answers from approved pictures stay until `revoke_screen`.
    pub(super) fn review_screen(&self, runtime: &Handle) {
        match &self.backend {
            MeetingBackend::Direct(meeting) => meeting.review_screen(runtime),
            MeetingBackend::Isolated(meeting) => {
                meeting.review_screen();
                self.screen.clear();
            }
        }
    }

    pub(super) fn revoke_screen(&self, runtime: &Handle) {
        match &self.backend {
            MeetingBackend::Direct(meeting) => meeting.revoke_screen(runtime),
            MeetingBackend::Isolated(meeting) => {
                meeting.revoke_screen();
                self.screen.clear();
            }
        }
    }

    /// Asks for an answer and says whether the meeting took the request. One
    /// it took is answered or counted as refused; one it did not take leaves
    /// nothing to wait for. The same holds for a question, Retry and an
    /// answer edit.
    pub(super) fn quick_action(&self, action: QuickAction, runtime: &Handle) -> bool {
        match &self.backend {
            MeetingBackend::Direct(meeting) => {
                meeting.quick_action(action, runtime);
                true
            }
            MeetingBackend::Isolated(meeting) => meeting.quick_action(action),
        }
    }

    pub(super) fn ask_question(&self, question: &str, runtime: &Handle) -> bool {
        match &self.backend {
            MeetingBackend::Direct(meeting) => {
                meeting.ask_question(question, runtime);
                true
            }
            MeetingBackend::Isolated(meeting) => meeting.ask_question(question),
        }
    }

    pub(super) fn can_retry_screen(&self, generation: GenerationId) -> bool {
        match &self.backend {
            MeetingBackend::Direct(meeting) => meeting.can_retry_screen(generation),
            MeetingBackend::Isolated(meeting) => {
                self.screen.recipient().is_some() && meeting.can_retry_screen(generation)
            }
        }
    }

    pub(super) fn retry_text_answer(&self, generation: GenerationId, runtime: &Handle) -> bool {
        match &self.backend {
            MeetingBackend::Direct(meeting) => {
                meeting.retry_text_answer(generation, runtime);
                true
            }
            MeetingBackend::Isolated(meeting) => meeting.retry_answer(generation),
        }
    }

    pub(super) fn stop_answer(&self, generation: GenerationId, runtime: &Handle) {
        match &self.backend {
            MeetingBackend::Direct(meeting) => meeting.stop_answer(generation, runtime),
            MeetingBackend::Isolated(meeting) => meeting.stop_answer(generation),
        }
    }

    pub(super) fn edit_answer(
        &self,
        generation: GenerationId,
        edit: freely_app::AnswerEdit,
        runtime: &Handle,
    ) -> bool {
        match &self.backend {
            MeetingBackend::Direct(meeting) => {
                meeting.edit_answer(generation, edit, runtime);
                true
            }
            MeetingBackend::Isolated(meeting) => meeting.edit_answer(generation, edit),
        }
    }
}
