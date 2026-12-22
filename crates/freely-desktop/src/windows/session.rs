//! Owns one native Windows meeting independently of the GPUI window.
//!
//! The production session child and direct QA mode use the same coordinator.
//! Local speech shares one model across the two sources. Cloud speech requires
//! a one-use grant and never starts a local worker. Power monitoring spans
//! provider preparation through native teardown.

mod answers;
mod power;
mod screen;

pub use answers::MeetingAnswers;
pub use power::CaptureAdmission;
pub use screen::ScreenApproval;

use crate::scene_trace;
use crate::windows_screen_context::WindowsScreenContext;
use anyhow::{Context as _, Result};
use freely_app::{
    AppStateSlices, AudioCaptureBackend, CloudSpeechGrant, QuickAction, SessionCoordinator,
    TranscriberFactory,
};
use freely_audio::{SpeechTranscribing, WorkerTranscriberAdapter};
use freely_core::{AudioSource, GenerationId};
use freely_storage::AppPreferences;
use freely_stt::{SingleModelWorker, SpeechEngine};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::runtime::Handle;
use tokio::sync::OnceCell;

#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MeetingContext {
    pub notes: String,
    pub pinned_facts: String,
}

pub struct Meeting {
    coordinator: Arc<SessionCoordinator>,
    pub screen: Arc<WindowsScreenContext>,
    local_speech: Option<Arc<LocalSpeech>>,
    power: power::Observer,
}

/// Both inputs borrow one decoder. The worker owns inference and the
/// once-cell serializes cold startup without blocking the Tokio executor.
struct LocalSpeech {
    engine: Arc<dyn SpeechEngine>,
    worker: Arc<SingleModelWorker>,
    cancel_startup: AtomicBool,
    warmup: OnceCell<()>,
}

impl LocalSpeech {
    fn prepare(engine: Arc<dyn SpeechEngine>) -> Result<Arc<Self>> {
        let worker = SingleModelWorker::try_new(Arc::clone(&engine))
            .context("starting the Windows speech worker")?;
        Ok(Arc::new(Self {
            engine,
            worker: Arc::new(worker),
            cancel_startup: AtomicBool::new(false),
            warmup: OnceCell::new(),
        }))
    }

    async fn warm_up(self: &Arc<Self>) -> Result<(), String> {
        self.warmup
            .get_or_try_init(|| async {
                let speech = Arc::clone(self);
                tokio::task::spawn_blocking(move || {
                    speech
                        .engine
                        .ensure_loaded_with_cancel(&speech.cancel_startup)
                })
                .await
                .map_err(|error| error.to_string())?
                .map_err(|error| error.to_string())
            })
            .await?;
        Ok(())
    }

    fn factory(self: &Arc<Self>) -> TranscriberFactory {
        let speech = Arc::clone(self);
        Arc::new(move |source, _, epoch| {
            let speech = Arc::clone(&speech);
            Box::pin(async move {
                speech.warm_up().await?;
                Ok(Arc::new(WorkerTranscriberAdapter::new(
                    Arc::clone(&speech.worker),
                    source,
                    epoch.raw_value(),
                )) as Arc<dyn SpeechTranscribing>)
            })
        })
    }
}

impl Meeting {
    pub fn prepare_capture() -> Result<CaptureAdmission> {
        power::prepare()
    }

    pub fn start(
        capture: Arc<dyn AudioCaptureBackend>,
        engine: Arc<dyn SpeechEngine>,
        preferences: AppPreferences,
        answers: MeetingAnswers,
        context: MeetingContext,
        runtime: &Handle,
    ) -> Result<Arc<Self>> {
        Self::start_prepared(
            Self::prepare_capture()?,
            capture,
            engine,
            preferences,
            answers,
            context,
            runtime,
        )
    }

    pub fn start_prepared(
        admission: CaptureAdmission,
        capture: Arc<dyn AudioCaptureBackend>,
        engine: Arc<dyn SpeechEngine>,
        preferences: AppPreferences,
        answers: MeetingAnswers,
        context: MeetingContext,
        runtime: &Handle,
    ) -> Result<Arc<Self>> {
        let local_speech = LocalSpeech::prepare(engine)?;
        let transcriber = local_speech.factory();
        let (coordinator, screen, transcription_only) =
            Self::make_coordinator(capture, transcriber, answers);
        let _runtime = runtime.enter();
        admission.check()?;
        coordinator.start(
            preferences,
            context.notes,
            context.pinned_facts,
            transcription_only,
            false,
        );
        let observer = power::Observer::start(admission, Arc::clone(&coordinator), runtime);
        Ok(Arc::new(Self {
            coordinator,
            screen,
            local_speech: Some(local_speech),
            power: observer,
        }))
    }

    pub fn start_cloud(
        capture: Arc<dyn AudioCaptureBackend>,
        preferences: AppPreferences,
        answers: MeetingAnswers,
        grant: CloudSpeechGrant,
        context: MeetingContext,
        runtime: &Handle,
    ) -> Result<Arc<Self>> {
        Self::start_cloud_prepared(
            Self::prepare_capture()?,
            capture,
            preferences,
            answers,
            grant,
            context,
            runtime,
        )
    }

    pub fn start_cloud_prepared(
        admission: CaptureAdmission,
        capture: Arc<dyn AudioCaptureBackend>,
        preferences: AppPreferences,
        answers: MeetingAnswers,
        grant: CloudSpeechGrant,
        context: MeetingContext,
        runtime: &Handle,
    ) -> Result<Arc<Self>> {
        let transcriber: TranscriberFactory = Arc::new(|_, _, _| {
            Box::pin(async { Err("Local speech is unavailable in this cloud meeting.".into()) })
        });
        let (coordinator, screen, transcription_only) =
            Self::make_coordinator(capture, transcriber, answers);
        let _runtime = runtime.enter();
        admission.check()?;
        anyhow::ensure!(
            coordinator.start_with_cloud_speech(
                preferences,
                context.notes,
                context.pinned_facts,
                transcription_only,
                false,
                grant,
            ),
            "Cloud audio approval is no longer active."
        );
        let observer = power::Observer::start(admission, Arc::clone(&coordinator), runtime);
        Ok(Arc::new(Self {
            coordinator,
            screen,
            local_speech: None,
            power: observer,
        }))
    }

    fn make_coordinator(
        capture: Arc<dyn AudioCaptureBackend>,
        transcriber: TranscriberFactory,
        answers: MeetingAnswers,
    ) -> (Arc<SessionCoordinator>, Arc<WindowsScreenContext>, bool) {
        let transcription_only = !answers.has_answers();
        let (provider, screen, budget) = answers.into_route();
        let screen = Arc::new(screen);
        scene_trace::enable_session_diagnostics();
        let coordinator = SessionCoordinator::new(
            Arc::default(),
            capture,
            screen.clone(),
            budget,
            transcriber,
            provider,
        );
        (coordinator, screen, transcription_only)
    }

    pub fn slices(&self) -> &AppStateSlices {
        &self.coordinator.slices
    }

    pub fn pause_or_resume(
        &self,
        runtime: &Handle,
        was_paused: bool,
        requested_at: Option<u64>,
        interruption_revision: u64,
    ) {
        if was_paused && !requested_at.is_some_and(|stamp| self.power.resume_allowed(stamp)) {
            return;
        }
        let _runtime = runtime.enter();
        self.coordinator
            .pause_or_resume_if_current(was_paused, interruption_revision);
    }

    pub fn pause_or_resume_source(
        &self,
        source: AudioSource,
        was_paused: bool,
        requested_at: Option<u64>,
        interruption_revision: u64,
        runtime: &Handle,
    ) {
        if was_paused && !requested_at.is_some_and(|stamp| self.power.resume_allowed(stamp)) {
            return;
        }
        let _runtime = runtime.enter();
        self.coordinator
            .toggle_source_if_current(source, was_paused, interruption_revision);
    }

    pub fn resume_failed_source(
        &self,
        source: AudioSource,
        interruption_revision: u64,
        runtime: &Handle,
    ) {
        if !self.power.ready() {
            return;
        }
        let _runtime = runtime.enter();
        self.coordinator
            .resume_failed_source_if_current(source, interruption_revision);
    }

    pub fn revoke_cloud_speech(&self, runtime: &Handle) -> bool {
        let _runtime = runtime.enter();
        self.coordinator.revoke_cloud_speech()
    }

    /// While sleep or a screen lock is being handled the request is refused
    /// before it reaches the coordinator. Counting it lets the panel stop
    /// waiting for its answer.
    pub fn quick_action(&self, action: QuickAction, runtime: &Handle) {
        if !self.power.ready() {
            self.coordinator.refuse_answer_request();
            return;
        }
        let _runtime = runtime.enter();
        self.coordinator.quick_action(action);
    }

    pub fn ask_question(&self, question: &str, runtime: &Handle) {
        if !self.power.ready() {
            self.coordinator.refuse_answer_request();
            return;
        }
        let _runtime = runtime.enter();
        self.coordinator.answer_now(question, false, false);
    }

    pub fn retry_text_answer(&self, generation: GenerationId, runtime: &Handle) {
        if !self.power.ready() {
            self.coordinator.refuse_answer_request();
            return;
        }
        let _runtime = runtime.enter();
        self.coordinator.retry_answer(generation, None);
    }

    pub fn stop_answer(&self, generation: GenerationId, runtime: &Handle) {
        let _runtime = runtime.enter();
        self.coordinator.stop_answer(generation);
    }

    pub fn edit_answer(
        &self,
        generation: GenerationId,
        edit: freely_app::AnswerEdit,
        runtime: &Handle,
    ) {
        if !self.power.ready() {
            // Only a detailed answer is a request the panel waits for.
            if edit == freely_app::AnswerEdit::Detailed {
                self.coordinator.refuse_answer_request();
            }
            return;
        }
        let _runtime = runtime.enter();
        self.coordinator.edit_displayed_answer(generation, edit);
    }

    pub async fn stop(self: Arc<Self>) -> Result<()> {
        let benchmark_session = scene_trace::enabled()
            .then(|| self.coordinator.slices.session_status.borrow().session_id)
            .flatten();
        let worker = self.local_speech.as_ref().map(|speech| {
            speech.cancel_startup.store(true, Ordering::Release);
            speech.worker.clone()
        });
        self.coordinator.stop().await;
        // Revoke audio and close native sources before joining the WTS watcher.
        self.power.stop();
        if let Some(worker) = worker {
            tokio::task::spawn_blocking(move || worker.shutdown())
                .await
                .context("stopping the local speech worker")?;
        }
        scene_trace::export_automatic_help(benchmark_session).await;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
