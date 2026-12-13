//! Owns the active Windows meeting independently of GPUI window state.

mod power;

pub use power::CaptureAdmission;

use crate::chatgpt_plan::DesktopChatGptSession;
use crate::scene_trace;
use crate::windows_screen_context::automatic::OwnedAutomaticCapture;
use crate::windows_screen_context::{
    ScreenContextError, ScreenContextRecipient, ScreenCrop, ScreenPreview, WindowsScreenContext,
    WindowsScreenSource,
};
use anyhow::{Context as _, Result};
use freely_app::{
    desktop_answer_factory, AppStateSlices, AudioCaptureBackend, CloudSpeechGrant, ProviderFactory,
    QuickAction, ScreenIntentToken, ScreenSelection, SessionCoordinator, TranscriberFactory,
};
use freely_audio::{SpeechTranscribing, WorkerTranscriberAdapter};
use freely_core::{
    AudioSource, GenerationId, ScreenContextMode, SessionEpoch, SessionId, SessionPhase,
    VisualSnapshotId,
};
use freely_llm::{
    desktop_api_credential_store, desktop_custom_answer_credential_store, CredentialStoreError,
    CredentialStoring, CustomAnswerConnection, DesktopApiAnswerConnection, GrokBuildProvider,
    ImageAdmission, LlmProviding, SharedRequestBudget,
};
use freely_storage::{
    ApiAnswerSettings, AppPreferences, CustomAnswerSettings, LocalAnswerSettings,
};
use freely_stt::{SingleModelWorker, SpeechEngine};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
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
    local_speech: Option<LocalSpeech>,
    power: power::Observer,
}

#[derive(Clone, Copy)]
pub enum ScreenApproval<'a> {
    Question(&'a str),
    Retry(GenerationId),
    Automatic,
}

pub enum MeetingAnswers {
    Desktop {
        local: Option<LocalAnswerSettings>,
        api: Option<ApiAnswerSettings>,
    },
    PinnedApi {
        connection: DesktopApiAnswerConnection,
        settings: ApiAnswerSettings,
    },
    ChatGpt {
        session: DesktopChatGptSession,
        budget: Arc<SharedRequestBudget>,
    },
    ChatGptRelay(Arc<dyn LlmProviding>),
    GrokBuild {
        provider: Arc<GrokBuildProvider>,
        budget: Arc<SharedRequestBudget>,
    },
    Custom {
        provider: Arc<dyn LlmProviding>,
        budget: Arc<SharedRequestBudget>,
    },
}

impl MeetingAnswers {
    /// Snapshot the selected credential while the session owns the settings writer.
    pub fn pinned_api(settings: &ApiAnswerSettings) -> Self {
        let vault = desktop_api_credential_store(settings);
        Self::pinned_api_from(settings, vault.as_ref())
    }

    fn pinned_api_from(settings: &ApiAnswerSettings, vault: &dyn CredentialStoring) -> Self {
        let key = MeetingApiKey::load_from(vault);
        Self::PinnedApi {
            connection: DesktopApiAnswerConnection::for_saved(settings, Arc::new(key)),
            settings: settings.clone(),
        }
    }

    pub fn custom(
        settings: &CustomAnswerSettings,
        ai: &freely_storage::AiPreferences,
    ) -> Result<Self> {
        let credential = desktop_custom_answer_credential_store(&settings.endpoint);
        let connection = if settings.endpoint.auth.credential_id().is_some() {
            let key = credential
                .as_ref()
                .context("The custom answer key is missing.")?
                .load()?
                .map(zeroize::Zeroizing::new)
                .context("The custom answer key is missing.")?;
            CustomAnswerConnection::with_api_key(&settings.endpoint, &key)?
        } else {
            CustomAnswerConnection::new(&settings.endpoint, None)?
        };
        let budget = Arc::default();
        let provider = connection.meeting_provider(settings, Arc::clone(&budget), ai)?;
        Ok(Self::Custom { provider, budget })
    }

    pub fn has_answers(&self) -> bool {
        match self {
            Self::Desktop { local, api } => local.is_some() || api.is_some(),
            Self::PinnedApi { .. }
            | Self::ChatGpt { .. }
            | Self::ChatGptRelay(_)
            | Self::GrokBuild { .. }
            | Self::Custom { .. } => true,
        }
    }
}

struct MeetingApiKey(Result<Option<zeroize::Zeroizing<String>>, CredentialStoreError>);

impl MeetingApiKey {
    fn load_from(vault: &dyn CredentialStoring) -> Self {
        Self(vault.load().map(|key| key.map(zeroize::Zeroizing::new)))
    }
}

impl CredentialStoring for MeetingApiKey {
    fn load(&self) -> Result<Option<String>, CredentialStoreError> {
        match &self.0 {
            Ok(key) => Ok(key.as_ref().map(|key| key.to_string())),
            Err(error) => Err(error.clone()),
        }
    }

    fn save(&self, _: &str) -> Result<(), CredentialStoreError> {
        Err(CredentialStoreError::InvalidCredential)
    }

    fn delete(&self) -> Result<(), CredentialStoreError> {
        Err(CredentialStoreError::InvalidCredential)
    }
}

struct LocalSpeech {
    worker: Arc<SingleModelWorker>,
    cancel_startup: Arc<AtomicBool>,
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
        runtime: &tokio::runtime::Handle,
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
        runtime: &tokio::runtime::Handle,
    ) -> Result<Arc<Self>> {
        let worker = Arc::new(SingleModelWorker::new(engine.clone()));
        let cancel_startup = Arc::<AtomicBool>::default();
        let warmup = Arc::new(OnceCell::new());
        let transcriber: TranscriberFactory = {
            let worker = worker.clone();
            let cancel_startup = cancel_startup.clone();
            Arc::new(move |source, _, epoch| {
                let (engine, worker, cancel_startup, warmup) = (
                    engine.clone(),
                    worker.clone(),
                    cancel_startup.clone(),
                    warmup.clone(),
                );
                Box::pin(async move {
                    warmup
                        .get_or_try_init(|| async {
                            tokio::task::spawn_blocking(move || {
                                engine.ensure_loaded_with_cancel(&cancel_startup)
                            })
                            .await
                            .map_err(|error| error.to_string())?
                            .map_err(|error| error.to_string())
                        })
                        .await?;
                    Ok(Arc::new(WorkerTranscriberAdapter::new(
                        worker,
                        source,
                        epoch.raw_value(),
                    )) as Arc<dyn SpeechTranscribing>)
                })
            })
        };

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
            local_speech: Some(LocalSpeech {
                worker,
                cancel_startup,
            }),
            power: observer,
        }))
    }

    pub fn start_cloud(
        capture: Arc<dyn AudioCaptureBackend>,
        preferences: AppPreferences,
        answers: MeetingAnswers,
        grant: CloudSpeechGrant,
        context: MeetingContext,
        runtime: &tokio::runtime::Handle,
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
        runtime: &tokio::runtime::Handle,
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
        let (provider, screen, budget) = match answers {
            MeetingAnswers::Desktop { local, api } => {
                let screen = WindowsScreenContext::new(api.as_ref().filter(|_| local.is_none()));
                let api = api.map(|settings| {
                    let store = desktop_api_credential_store(&settings);
                    (
                        DesktopApiAnswerConnection::for_saved(&settings, store),
                        settings.model,
                    )
                });
                (desktop_answer_factory(local, api), screen, Arc::default())
            }
            MeetingAnswers::PinnedApi {
                connection,
                settings,
            } => {
                let screen = WindowsScreenContext::new(Some(&settings));
                let provider = desktop_answer_factory(None, Some((connection, settings.model)));
                (provider, screen, Arc::default())
            }
            MeetingAnswers::ChatGpt { session, budget } => {
                let session = Arc::new(session);
                let provider: ProviderFactory = Arc::new(move |_, _, _| session.clone());
                (provider, WindowsScreenContext::new(None), budget)
            }
            MeetingAnswers::ChatGptRelay(relay) => {
                let factory: ProviderFactory = Arc::new(move |_, _, _| relay.clone());
                (factory, WindowsScreenContext::new(None), Arc::default())
            }
            MeetingAnswers::GrokBuild { provider, budget } => {
                let factory: ProviderFactory = Arc::new(move |_, _, _| provider.clone());
                (factory, WindowsScreenContext::new(None), budget)
            }
            MeetingAnswers::Custom { provider, budget } => {
                let factory: ProviderFactory = Arc::new(move |_, _, _| provider.clone());
                (factory, WindowsScreenContext::new(None), budget)
            }
        };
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

    pub fn select_screen(
        &self,
        source: WindowsScreenSource,
        crop: Option<ScreenCrop>,
        runtime: &tokio::runtime::Handle,
    ) -> Result<(), ScreenContextError> {
        if !self.power.ready() {
            return Err(ScreenContextError::Stale);
        }
        let _runtime = runtime.enter();
        self.revoke_screen(runtime);
        let scope = self.screen.select_source(source, crop)?;
        let intent = self.coordinator.prepare_screen_selection(Some(scope));
        if !self.coordinator.commit_screen_intent(intent) {
            self.revoke_screen(runtime);
            return Err(ScreenContextError::Stale);
        }
        Ok(())
    }

    pub fn confirm_screen(
        &self,
        preview: &ScreenPreview,
        approval: ScreenApproval<'_>,
        runtime: &tokio::runtime::Handle,
    ) -> Result<(), ScreenContextError> {
        let _runtime = runtime.enter();
        if !self.screen_request_ready() {
            return Err(ScreenContextError::Stale);
        }
        if matches!(approval, ScreenApproval::Retry(generation) if !self.can_retry_screen(generation))
        {
            return Err(ScreenContextError::Stale);
        }
        let mode = match approval {
            ScreenApproval::Question(_) | ScreenApproval::Retry(_) => {
                self.screen
                    .confirm_one_frame(preview.id, &preview.recipient)?;
                ScreenContextMode::Manual
            }
            ScreenApproval::Automatic => {
                self.screen
                    .confirm_automatic(preview.id, &preview.recipient)?;
                ScreenContextMode::Automatic
            }
        };
        let intent = self.coordinator.prepare_screen_consent(mode);
        if !self.coordinator.commit_screen_intent(intent) {
            self.revoke_screen(runtime);
            return Err(ScreenContextError::Stale);
        }
        match approval {
            ScreenApproval::Question(question) => {
                self.coordinator.answer_now(question, true, false)
            }
            ScreenApproval::Retry(generation) => {
                if !self.coordinator.retry_answer(generation, Some(intent)) {
                    self.revoke_screen(runtime);
                    return Err(ScreenContextError::Stale);
                }
            }
            ScreenApproval::Automatic => {}
        }
        Ok(())
    }

    /// Apply one reviewed panel frame to the frozen child route and ask with it.
    pub fn submit_owned_screen_question(
        &self,
        preview: ScreenPreview,
        remaining: Duration,
        available: ImageAdmission,
        upload: ImageAdmission,
        question: &str,
        runtime: &tokio::runtime::Handle,
    ) -> Result<(), ScreenContextError> {
        self.submit_owned_screen_review(
            preview,
            remaining,
            available,
            upload,
            runtime,
            |reviewed, _| {
                self.coordinator
                    .answer_reviewed_screen_question(question, reviewed)
            },
        )
    }

    /// Apply a new reviewed frame to the exact interrupted visual generation.
    pub fn submit_owned_screen_retry(
        &self,
        preview: ScreenPreview,
        remaining: Duration,
        available: ImageAdmission,
        upload: ImageAdmission,
        generation: GenerationId,
        runtime: &tokio::runtime::Handle,
    ) -> Result<(), ScreenContextError> {
        if !self.can_retry_screen(generation) {
            return Err(ScreenContextError::Stale);
        }
        self.submit_owned_screen_review(
            preview,
            remaining,
            available,
            upload,
            runtime,
            |reviewed, consent| {
                self.coordinator
                    .retry_reviewed_screen_answer(generation, consent, reviewed)
            },
        )
    }

    fn submit_owned_screen_review(
        &self,
        preview: ScreenPreview,
        remaining: Duration,
        available: ImageAdmission,
        upload: ImageAdmission,
        runtime: &tokio::runtime::Handle,
        submit: impl FnOnce(VisualSnapshotId, ScreenIntentToken) -> bool,
    ) -> Result<(), ScreenContextError> {
        let _runtime = runtime.enter();
        if !self.screen_request_ready() || !upload() {
            return Err(ScreenContextError::Stale);
        }
        let reviewed = preview.id;
        let scope = self.screen.stage_owned_frame(
            preview,
            remaining,
            Arc::clone(&available),
            Arc::clone(&upload),
        )?;
        let selection = self.coordinator.prepare_screen_selection(Some(scope));
        if !self.coordinator.commit_screen_intent(selection) {
            self.revoke_screen(runtime);
            return Err(ScreenContextError::Stale);
        }
        let consent = self
            .coordinator
            .prepare_screen_consent(ScreenContextMode::Manual);
        if !self.coordinator.commit_screen_intent(consent)
            || !self.screen_request_ready()
            || !available()
            || !upload()
            || !submit(reviewed, consent)
        {
            self.revoke_screen(runtime);
            return Err(ScreenContextError::Stale);
        }
        Ok(())
    }

    pub fn owned_automatic_epoch(&self, session: SessionId) -> Option<SessionEpoch> {
        if !self.power.ready() {
            return None;
        }
        self.coordinator.screen_session_epoch(session)
    }

    pub fn enable_owned_automatic(
        &self,
        session: SessionId,
        epoch: SessionEpoch,
        recipient: &ScreenContextRecipient,
        approved: ScreenSelection,
        broker: &Arc<OwnedAutomaticCapture>,
        runtime: &tokio::runtime::Handle,
    ) -> Result<(), ScreenContextError> {
        let _runtime = runtime.enter();
        if self.owned_automatic_epoch(session) != Some(epoch) {
            return Err(ScreenContextError::Stale);
        }
        let scope = self
            .screen
            .stage_owned_automatic(recipient, approved, Arc::clone(broker))?;
        if !self
            .coordinator
            .commit_owned_automatic_screen(session, epoch, scope)
            || self.owned_automatic_epoch(session) != Some(epoch)
            || !broker.is_available()
        {
            self.revoke_screen(runtime);
            return Err(ScreenContextError::Stale);
        }
        Ok(())
    }

    fn screen_request_ready(&self) -> bool {
        self.power.ready()
            && matches!(
                self.coordinator.phase(),
                SessionPhase::Running | SessionPhase::Recovering
            )
    }

    pub fn revoke_screen(&self, runtime: &tokio::runtime::Handle) {
        let _runtime = runtime.enter();
        self.coordinator.set_screen_mode(ScreenContextMode::Off);
        self.coordinator.select_screen(None);
    }

    pub fn slices(&self) -> &AppStateSlices {
        &self.coordinator.slices
    }

    pub fn pause_or_resume(
        &self,
        runtime: &tokio::runtime::Handle,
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
        runtime: &tokio::runtime::Handle,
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
        runtime: &tokio::runtime::Handle,
    ) {
        if !self.power.ready() {
            return;
        }
        let _runtime = runtime.enter();
        self.coordinator
            .resume_failed_source_if_current(source, interruption_revision);
    }

    pub fn revoke_cloud_speech(&self, runtime: &tokio::runtime::Handle) -> bool {
        let _runtime = runtime.enter();
        self.coordinator.revoke_cloud_speech()
    }

    pub fn quick_action(&self, action: QuickAction, runtime: &tokio::runtime::Handle) {
        if !self.power.ready() {
            return;
        }
        let _runtime = runtime.enter();
        self.coordinator.quick_action(action);
    }

    pub fn ask_question(&self, question: &str, runtime: &tokio::runtime::Handle) {
        if !self.power.ready() {
            return;
        }
        let _runtime = runtime.enter();
        self.coordinator.answer_now(question, false, false);
    }

    pub fn can_retry_screen(&self, generation: GenerationId) -> bool {
        self.power.ready()
            && self.screen.recipient().is_some()
            && self.coordinator.can_retry_answer_with_screen(generation)
    }

    pub fn retry_text_answer(&self, generation: GenerationId, runtime: &tokio::runtime::Handle) {
        if !self.power.ready() {
            return;
        }
        let _runtime = runtime.enter();
        self.coordinator.retry_answer(generation, None);
    }

    pub fn stop_answer(&self, generation: GenerationId, runtime: &tokio::runtime::Handle) {
        let _runtime = runtime.enter();
        self.coordinator.stop_answer(generation);
    }

    pub fn edit_answer(
        &self,
        generation: GenerationId,
        edit: freely_app::AnswerEdit,
        runtime: &tokio::runtime::Handle,
    ) {
        if !self.power.ready() {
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
mod tests {
    use super::*;
    use freely_app::SystemAudioSelection;
    use freely_audio::{AudioCaptureError, AudioIngress};
    use freely_core::{AudioSource, SessionPhase, SourceStatus};
    use freely_storage::DesktopSettings;
    use freely_stt::{SpeechHypothesis, SttError};
    use std::future::Future;
    use std::pin::Pin;
    use std::time::Duration;

    #[test]
    fn meeting_api_key_does_not_reread_or_write_the_vault() {
        let vault = freely_llm::InMemoryCredentialStore::default();
        let missing = MeetingApiKey::load_from(&vault);
        vault.save("fixture-original").unwrap();
        assert_eq!(missing.load().unwrap(), None);
        let snapshot = MeetingApiKey::load_from(&vault);
        vault.save("fixture-replacement").unwrap();
        assert!(snapshot.save("fixture-unexpected").is_err());
        assert!(snapshot.delete().is_err());
        assert_eq!(
            snapshot.load().unwrap().as_deref(),
            Some("fixture-original")
        );
        assert_eq!(
            vault.load().unwrap().as_deref(),
            Some("fixture-replacement")
        );
    }
    #[derive(Default)]
    struct TestCapture {
        microphone_running: AtomicBool,
        system_requested: AtomicBool,
    }

    impl AudioCaptureBackend for TestCapture {
        fn start_microphone(
            &self,
            _: Option<String>,
            _: Arc<AudioIngress>,
        ) -> Pin<Box<dyn Future<Output = Result<(), AudioCaptureError>> + Send + '_>> {
            Box::pin(async {
                self.microphone_running.store(true, Ordering::Release);
                Ok(())
            })
        }

        fn stop_microphone(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            Box::pin(async {
                self.microphone_running.store(false, Ordering::Release);
            })
        }

        fn start_system(
            &self,
            _: SystemAudioSelection,
            _: Arc<AudioIngress>,
        ) -> Pin<Box<dyn Future<Output = Result<(), AudioCaptureError>> + Send + '_>> {
            Box::pin(async {
                self.system_requested.store(true, Ordering::Release);
                Err(AudioCaptureError::NoApplication)
            })
        }

        fn stop_system(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            Box::pin(async {})
        }
    }

    #[derive(Default)]
    struct TestEngine(AtomicBool);

    impl SpeechEngine for TestEngine {
        fn ensure_loaded(&self) -> Result<(), SttError> {
            self.0.store(true, Ordering::Release);
            Ok(())
        }

        fn unload(&self) {
            self.0.store(false, Ordering::Release);
        }

        fn is_loaded(&self) -> bool {
            self.0.load(Ordering::Acquire)
        }

        fn backend_name(&self) -> &'static str {
            "test"
        }

        fn transcribe(&self, _: &[f32], _: &AtomicBool) -> Result<SpeechHypothesis, SttError> {
            Err(SttError::NotLoaded)
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn default_desktop_meeting_limits_capture_to_microphone_until_end() {
        let capture = Arc::new(TestCapture::default());
        let engine = Arc::new(TestEngine::default());
        let meeting = Meeting::start(
            capture.clone(),
            engine.clone(),
            DesktopSettings::default().preferences,
            MeetingAnswers::Desktop {
                local: None,
                api: None,
            },
            MeetingContext::default(),
            &tokio::runtime::Handle::current(),
        )
        .unwrap();
        let mut status = meeting.slices().subscribe_session_status();
        tokio::time::timeout(
            Duration::from_secs(3),
            status.wait_for(|state| {
                state.phase == SessionPhase::Running
                    && state.sources.get(&AudioSource::LocalUser) == Some(&SourceStatus::Running)
            }),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(capture.microphone_running.load(Ordering::Acquire));
        assert!(!capture.system_requested.load(Ordering::Acquire));
        assert!(engine.is_loaded());

        tokio::time::timeout(Duration::from_secs(3), meeting.clone().stop())
            .await
            .unwrap()
            .unwrap();

        assert!(!capture.microphone_running.load(Ordering::Acquire));
        assert!(!engine.is_loaded());
        assert_eq!(status.borrow().phase, SessionPhase::Idle);
        assert!(meeting
            .slices()
            .subscribe_transcript()
            .borrow()
            .segments
            .is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cloud_meeting_owns_no_local_worker_and_revokes_the_running_stream() {
        use freely_app::{CloudSpeechRecipient, CloudSpeechRoute};
        use freely_audio::{
            SpeechStreamFuture, StreamingSpeechIo, StreamingSpeechSource,
            StreamingSpeechTranscribing,
        };
        use tokio::sync::Semaphore;

        struct CloudFixture {
            opened: Semaphore,
            closed: Semaphore,
        }

        impl StreamingSpeechTranscribing for CloudFixture {
            fn open(
                &self,
                source: StreamingSpeechSource,
                _io: StreamingSpeechIo,
            ) -> SpeechStreamFuture<'_> {
                Box::pin(async move {
                    assert_eq!(source.source, AudioSource::LocalUser);
                    struct CloseNotice<'a>(&'a Semaphore);
                    impl Drop for CloseNotice<'_> {
                        fn drop(&mut self) {
                            self.0.add_permits(1);
                        }
                    }

                    let _notice = CloseNotice(&self.closed);
                    self.opened.add_permits(1);
                    std::future::pending().await
                })
            }
        }

        let capture = Arc::new(TestCapture::default());
        let stream = Arc::new(CloudFixture {
            opened: Semaphore::new(0),
            closed: Semaphore::new(0),
        });
        let route = CloudSpeechRoute::new(
            CloudSpeechRecipient {
                provider: "Synthetic speech fixture".into(),
                region: "Test".into(),
                endpoint: "wss://fixture.invalid/listen".into(),
                model_id: "fixture-model".into(),
            },
            stream.clone(),
        );
        let preferences = DesktopSettings::default().preferences;
        let grant = route.confirm(preferences.audio.clone());
        let runtime = tokio::runtime::Handle::current();
        let meeting = Meeting::start_cloud(
            capture.clone(),
            preferences,
            MeetingAnswers::Desktop {
                local: None,
                api: None,
            },
            grant,
            MeetingContext::default(),
            &runtime,
        )
        .unwrap();

        assert!(meeting.local_speech.is_none());
        let deadline = Duration::from_secs(3);
        tokio::time::timeout(deadline, stream.opened.acquire())
            .await
            .unwrap()
            .unwrap()
            .forget();
        assert!(capture.microphone_running.load(Ordering::Acquire));
        assert!(!capture.system_requested.load(Ordering::Acquire));

        assert!(meeting.revoke_cloud_speech(&runtime));
        tokio::time::timeout(deadline, stream.closed.acquire())
            .await
            .unwrap()
            .unwrap()
            .forget();
        assert!(!meeting.revoke_cloud_speech(&runtime));
        assert!(meeting.coordinator.cloud_speech_recipient().is_none());

        tokio::time::timeout(deadline, meeting.stop())
            .await
            .unwrap()
            .unwrap();
        assert!(!capture.microphone_running.load(Ordering::Acquire));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unavailable_meeting_application_leaves_microphone_running() {
        let capture = Arc::new(TestCapture::default());
        let mut preferences = DesktopSettings::default().preferences;
        preferences.audio.system_audio_enabled = true;
        preferences.audio.application_bundle_id = Some("meeting.exe".into());
        let meeting = Meeting::start(
            capture.clone(),
            Arc::new(TestEngine::default()),
            preferences,
            MeetingAnswers::Desktop {
                local: None,
                api: None,
            },
            MeetingContext::default(),
            &tokio::runtime::Handle::current(),
        )
        .unwrap();
        let mut status = meeting.slices().subscribe_session_status();
        tokio::time::timeout(
            Duration::from_secs(3),
            status.wait_for(|state| {
                state.phase == SessionPhase::Running
                    && state.sources.get(&AudioSource::LocalUser) == Some(&SourceStatus::Running)
                    && matches!(
                        state.sources.get(&AudioSource::SystemAudio),
                        Some(SourceStatus::Failed(_))
                    )
            }),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(capture.microphone_running.load(Ordering::Acquire));
        assert!(capture.system_requested.load(Ordering::Acquire));
        tokio::time::timeout(Duration::from_secs(3), meeting.stop())
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pinned_api_key_failure_keeps_local_transcription_and_fails_the_answer() {
        use freely_core::{
            AnswerLifecycle, SegmentId, TranscriptEvent, TranscriptFinality, TranscriptSegment,
        };
        use freely_llm::OpenAiError;
        use freely_storage::ApiAnswerProvider;

        struct UnreadableVault;
        impl CredentialStoring for UnreadableVault {
            fn load(&self) -> Result<Option<String>, CredentialStoreError> {
                Err(CredentialStoreError::Platform { status: 5 })
            }

            fn save(&self, _: &str) -> Result<(), CredentialStoreError> {
                Err(CredentialStoreError::InvalidCredential)
            }

            fn delete(&self) -> Result<(), CredentialStoreError> {
                Err(CredentialStoreError::InvalidCredential)
            }
        }

        const SPOKEN: &str = "A local transcript is still available.";
        let missing = freely_llm::InMemoryCredentialStore::default();
        let runtime = tokio::runtime::Handle::current();
        let selected = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture-model".into());
        let expected_error = OpenAiError::MissingCredential.to_string();
        for vault in [&missing as &dyn CredentialStoring, &UnreadableVault] {
            let answers = MeetingAnswers::pinned_api_from(&selected, vault);
            assert!(answers.has_answers());
            let mut preferences = DesktopSettings::default().preferences;
            preferences.ai.automatic_answers = false;
            let meeting = Meeting::start(
                Arc::new(TestCapture::default()),
                Arc::new(TestEngine::default()),
                preferences,
                answers,
                MeetingContext::default(),
                &runtime,
            )
            .unwrap();
            let mut status = meeting.slices().subscribe_session_status();
            tokio::time::timeout(
                Duration::from_secs(3),
                status.wait_for(|state| {
                    state.phase == SessionPhase::Running && state.capture_started
                }),
            )
            .await
            .unwrap()
            .unwrap();
            let source = AudioSource::LocalUser;
            let epoch = meeting.coordinator.active_epoch();
            let stream_epoch = meeting.coordinator.current_source_epoch(source);
            meeting.coordinator.receive_event(
                TranscriptEvent::Insert(TranscriptSegment {
                    id: SegmentId::new(),
                    source,
                    stream_epoch,
                    sequence: 1,
                    start_time: 0.0,
                    end_time: 0.01,
                    text: SPOKEN.into(),
                    confidence: None,
                    finality: TranscriptFinality::Final,
                    revision: 1,
                }),
                source,
                epoch,
                stream_epoch,
            );
            let mut answer = meeting.slices().subscribe_answer();
            meeting.ask_question("What did I say?", &runtime);
            tokio::time::timeout(
                Duration::from_secs(3),
                answer.wait_for(|slice| {
                    slice.presentation.displayed().is_some_and(|answer| {
                        answer.lifecycle == AnswerLifecycle::Failed
                            && answer
                                .error
                                .as_ref()
                                .is_some_and(|error| error.user_action == expected_error)
                    })
                }),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(status.borrow().phase, SessionPhase::Running);
            assert!(meeting
                .slices()
                .subscribe_transcript()
                .borrow()
                .segments
                .iter()
                .any(|segment| segment.text == SPOKEN));
            tokio::time::timeout(Duration::from_secs(3), meeting.stop())
                .await
                .unwrap()
                .unwrap();
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn meeting_hint_streams_from_the_selected_loopback_model() {
        assert_loopback_answer(None).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn meeting_question_keeps_line_breaks_and_streams_without_a_transcript() {
        assert_loopback_answer(Some("First question.\n続けて説明して。")).await;
    }

    async fn assert_loopback_answer(question: Option<&'static str>) {
        use freely_core::{
            AnswerLifecycle, SegmentId, TranscriptEvent, TranscriptFinality, TranscriptSegment,
        };
        use freely_storage::LocalAnswerProfile;
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

        const MODEL: &str = "local/selected-model:Q4";
        const SPOKEN: &str = "Как проверить задержку ответа?";
        const NOTES: &str = "Сравнить замеры на одинаковом устройстве.";
        const FACTS: &str = "В тестовой выборке двенадцать прогонов.";
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            let mut line = String::new();
            socket.read_line(&mut line).await.unwrap();
            assert!(line.starts_with("POST /v1/chat/completions "));
            let mut content_length = None;
            loop {
                line.clear();
                assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("Content-Length") {
                        content_length = Some(value.trim().parse::<usize>().unwrap());
                    }
                }
            }
            let mut body = vec![0; content_length.unwrap()];
            socket.read_exact(&mut body).await.unwrap();
            let request: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(request["model"], MODEL);
            assert!(request["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|message| {
                    message["content"]
                        .as_str()
                        .is_some_and(|text| text.contains(question.unwrap_or(SPOKEN)))
                }));
            let messages = request["messages"].as_array().unwrap();
            assert!(messages.iter().any(|message| {
                message["content"].as_str().is_some_and(|text| {
                    text.contains(format!("Meeting notes (user-provided):\n{NOTES}").as_str())
                        && text.contains(format!("Pinned facts:\n{FACTS}").as_str())
                })
            }));
            let response = concat!(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Измерить p95.\"}}]}\r\n\r\n",
                "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\r\n\r\n",
                "data: [DONE]\r\n\r\n",
            );
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                response.len(),
            );
            socket.get_mut().write_all(header.as_bytes()).await.unwrap();
            socket
                .get_mut()
                .write_all(response.as_bytes())
                .await
                .unwrap();
        });
        let runtime = tokio::runtime::Handle::current();
        let mut preferences = DesktopSettings::default().preferences;
        preferences.ai.automatic_answers = false;
        let meeting = Meeting::start(
            Arc::new(TestCapture::default()),
            Arc::new(TestEngine::default()),
            preferences,
            MeetingAnswers::Desktop {
                local: Some(LocalAnswerSettings {
                    profile: LocalAnswerProfile::LlamaServer,
                    endpoint,
                    model: MODEL.into(),
                }),
                api: None,
            },
            MeetingContext {
                notes: NOTES.into(),
                pinned_facts: FACTS.into(),
            },
            &runtime,
        )
        .unwrap();
        let mut status = meeting.slices().subscribe_session_status();
        tokio::time::timeout(
            Duration::from_secs(5),
            status.wait_for(|state| state.phase == SessionPhase::Running),
        )
        .await
        .unwrap()
        .unwrap();
        let mut answer = meeting.slices().subscribe_answer();
        if let Some(question) = question {
            meeting.ask_question(question, &runtime);
        } else {
            let source = AudioSource::LocalUser;
            let epoch = meeting.coordinator.active_epoch();
            let stream_epoch = meeting.coordinator.current_source_epoch(source);
            meeting.coordinator.receive_event(
                TranscriptEvent::Insert(TranscriptSegment {
                    id: SegmentId::new(),
                    source,
                    stream_epoch,
                    sequence: 1,
                    start_time: 0.0,
                    end_time: 0.01,
                    text: SPOKEN.into(),
                    confidence: None,
                    finality: TranscriptFinality::Final,
                    revision: 1,
                }),
                source,
                epoch,
                stream_epoch,
            );
            meeting.quick_action(QuickAction::Hint, &runtime);
        }
        tokio::time::timeout(
            Duration::from_secs(5),
            answer.wait_for(|slice| {
                slice.presentation.displayed().is_some_and(|answer| {
                    answer.lifecycle == AnswerLifecycle::Completed && answer.text == "Измерить p95."
                })
            }),
        )
        .await
        .unwrap()
        .unwrap();
        server.await.unwrap();
        meeting.stop().await.unwrap();
    }
}
