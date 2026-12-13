mod automatic_child;
mod automatic_owner;
mod automatic_wire;
mod chatgpt_relay;
pub(super) mod cloud_consent;
pub(super) mod diagnostics;
mod grok;
pub(super) mod grok_workspace;
pub(super) mod isolated;
mod observation;
mod process;
mod revocation;
mod vision;
mod wire;

pub(super) use freely_desktop::windows_session::{MeetingAnswers, ScreenApproval};

use super::ModelState;
use anyhow::{Context as _, Result};
use freely_app::{
    AppStateSlices, AudioCaptureBackend, CloudSpeechGrant, QuickAction, ScreenCapturing,
};
use freely_core::{AudioSource, GenerationId, ScreenContextMode};
use freely_desktop::chatgpt_plan::DesktopChatGptSession;
use freely_desktop::local_speech::{ResolvedLocalSpeech, WHISPER_ENGINE_LINKED};
use freely_desktop::windows_screen_context::{
    ScreenContextError, ScreenCrop, ScreenPreview, WindowsScreenContext, WindowsScreenSource,
};
use freely_desktop::windows_session::{Meeting as NativeMeeting, MeetingContext};
use freely_platform_win::OrtProcessEngine;
#[cfg(feature = "whisper-local")]
use freely_platform_win::WhisperProcessEngine;
use freely_storage::{AppPreferences, DesktopLocalSpeechModel, DesktopSettings};
use freely_stt::{ModelInstallError, SpeechEngine};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::runtime::Handle;
use tokio::sync::oneshot;
use tokio::time::Instant;

const END_GRACE: Duration = Duration::from_secs(2);

// Run in both the panel and the authenticated child, on a disposable snapshot.
pub(super) fn meeting_settings(
    mut settings: DesktopSettings,
    transcription_only: bool,
) -> DesktopSettings {
    if transcription_only {
        settings.disable_automatic_answers();
        settings.api_answer = None;
        settings.local_answer = None;
        settings.custom_answer = None;
        settings.chatgpt_answer = None;
        settings.grok_build_answer = None;
    }
    settings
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
        let requested_at = freely_desktop::scene_trace::clock_ns();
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
        let requested_at = freely_desktop::scene_trace::clock_ns();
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
                meeting.revoke_screen();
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
                let now =
                    freely_desktop::scene_trace::clock_ns().ok_or(ScreenContextError::Stale)?;
                let (reviewed, remaining) = self
                    .screen
                    .take_reviewed_frame(preview.id, &preview.recipient)?;
                meeting
                    .submit_reviewed_screen(reviewed, now, remaining, action, source)
                    .map(Some)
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

    pub(super) fn quick_action(&self, action: QuickAction, runtime: &Handle) {
        match &self.backend {
            MeetingBackend::Direct(meeting) => meeting.quick_action(action, runtime),
            MeetingBackend::Isolated(meeting) => meeting.quick_action(action),
        }
    }

    pub(super) fn ask_question(&self, question: &str, runtime: &Handle) {
        match &self.backend {
            MeetingBackend::Direct(meeting) => meeting.ask_question(question, runtime),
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

    pub(super) fn retry_text_answer(&self, generation: GenerationId, runtime: &Handle) {
        match &self.backend {
            MeetingBackend::Direct(meeting) => meeting.retry_text_answer(generation, runtime),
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
    ) {
        match &self.backend {
            MeetingBackend::Direct(meeting) => meeting.edit_answer(generation, edit, runtime),
            MeetingBackend::Isolated(meeting) => meeting.edit_answer(generation, edit),
        }
    }
}

pub(super) async fn prepare_models(
    installation: Arc<ResolvedLocalSpeech>,
    cancel: Arc<AtomicBool>,
    download: bool,
) -> Result<(), ModelInstallError> {
    if download {
        return installation.install(cancel).await;
    }

    tokio::task::spawn_blocking(move || installation.verify_installed(&cancel))
        .await
        .map_err(|_| ModelInstallError::StorageUnavailable)?
}

pub(super) fn model_bytes(installation: &ResolvedLocalSpeech) -> (u64, u64) {
    installation
        .installers()
        .fold((0_u64, 0_u64), |(current, total), installer| {
            let progress = installer.progress();
            (
                current.saturating_add(progress.completed_bytes.min(progress.total_bytes)),
                total.saturating_add(progress.total_bytes),
            )
        })
}

pub(super) struct LocalModelPreparation {
    pub(super) selection: DesktopLocalSpeechModel,
    pub(super) installation: Option<Arc<ResolvedLocalSpeech>>,
    pub(super) state: ModelState,
    pub(super) cancel: Option<Arc<AtomicBool>>,
}

impl LocalModelPreparation {
    pub(super) fn new(selection: DesktopLocalSpeechModel, models_root: &Path) -> Self {
        let (installation, state) = if matches!(&selection, DesktopLocalSpeechModel::Whisper { .. })
            && !WHISPER_ENGINE_LINKED
        {
            (None, ModelState::WhisperUnlinked)
        } else {
            match ResolvedLocalSpeech::resolve_windows(&selection, models_root) {
                Ok(installation) => (Some(Arc::new(installation)), ModelState::Checking),
                Err(error) => (None, ModelState::Failed(error.to_string())),
            }
        };
        Self {
            selection,
            installation,
            state,
            cancel: None,
        }
    }

    pub(super) fn is_ready_for(&self, selection: &DesktopLocalSpeechModel) -> bool {
        &self.selection == selection
            && self.installation.is_some()
            && matches!(self.state, ModelState::Ready)
    }

    pub(super) fn owns_check(&self, cancel: &Arc<AtomicBool>) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, cancel))
    }

    pub(super) fn speech_engine(
        &self,
        selection: &DesktopLocalSpeechModel,
        models_root: &Path,
        executable: &Path,
        speech_language: &str,
    ) -> Result<Arc<dyn SpeechEngine>> {
        anyhow::ensure!(
            self.is_ready_for(selection),
            "Verify the selected local speech model."
        );
        let installation = self
            .installation
            .as_deref()
            .context("The selected speech model is unavailable.")?;
        build_speech_engine(installation, models_root, executable, speech_language)
    }
}

fn build_speech_engine(
    installation: &ResolvedLocalSpeech,
    models_root: &Path,
    executable: &Path,
    _speech_language: &str,
) -> Result<Arc<dyn SpeechEngine>> {
    match installation {
        ResolvedLocalSpeech::Parakeet(_) => {
            Ok(Arc::new(OrtProcessEngine::new(models_root, executable)))
        }
        #[cfg(feature = "whisper-local")]
        ResolvedLocalSpeech::Whisper { model, .. } => Ok(Arc::new(WhisperProcessEngine::new(
            models_root,
            executable,
            &model.manifest().id,
            Some(_speech_language),
        )?)),
        #[cfg(not(feature = "whisper-local"))]
        ResolvedLocalSpeech::Whisper { .. } => {
            anyhow::bail!("Whisper is unavailable in this build. Choose a supported model.")
        }
    }
}

impl Drop for LocalModelPreparation {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "whisper-local")]
    #[test]
    fn the_activated_worker_uses_the_exact_whisper_selection_and_speech_language() {
        let model_root = tempfile::tempdir().unwrap();
        let executable = std::env::current_exe().unwrap();
        let selection = DesktopLocalSpeechModel::Whisper {
            model_id: "whisper-base-q5_1".into(),
        };
        let installation =
            ResolvedLocalSpeech::resolve_windows(&selection, model_root.path()).unwrap();
        let engine =
            build_speech_engine(&installation, model_root.path(), &executable, "ru-RU").unwrap();
        assert_eq!(engine.backend_name(), "whisper-process-cpu");
        assert!(build_speech_engine(&installation, model_root.path(), &executable, "zz").is_err());

        let unknown = DesktopLocalSpeechModel::Whisper {
            model_id: "whisper-unknown-test-model".into(),
        };
        assert!(ResolvedLocalSpeech::resolve_windows(&unknown, model_root.path()).is_err());
    }

    #[test]
    fn reselecting_a_model_cannot_publish_its_previous_check() {
        let selection = DesktopLocalSpeechModel::Parakeet;
        let root = std::env::temp_dir().join("freely-speech-check-fixture");
        let mut first = LocalModelPreparation::new(selection.clone(), &root);
        let cancelled = Arc::<AtomicBool>::default();
        first.cancel = Some(cancelled.clone());
        assert!(first.owns_check(&cancelled));
        drop(first);

        let mut reselected = LocalModelPreparation::new(selection, &root);
        let active = Arc::<AtomicBool>::default();
        reselected.cancel = Some(active.clone());

        assert!(cancelled.load(Ordering::Acquire));
        assert!(!reselected.owns_check(&cancelled));
        assert!(reselected.owns_check(&active));
    }
}
