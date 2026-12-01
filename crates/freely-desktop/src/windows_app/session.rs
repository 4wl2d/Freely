use super::meeting_context::MeetingContext;
use super::ModelState;
use anyhow::{Context as _, Result};
use freely_app::{
    desktop_answer_factory, AppStateSlices, AudioCaptureBackend, CloudSpeechGrant, ProviderFactory,
    QuickAction, SessionCoordinator, TranscriberFactory,
};
use freely_audio::{SpeechTranscribing, WorkerTranscriberAdapter};
use freely_core::{GenerationId, ScreenContextMode, SessionPhase};
use freely_desktop::chatgpt_plan::DesktopChatGptSession;
use freely_desktop::local_speech::{ResolvedLocalSpeech, WHISPER_ENGINE_LINKED};
use freely_desktop::windows_screen_context::{
    ScreenContextError, ScreenCrop, ScreenPreview, WindowsScreenContext, WindowsScreenSource,
};
use freely_llm::{
    desktop_api_credential_store, desktop_custom_answer_credential_store, CredentialStoring,
    CustomAnswerConnection, DesktopApiAnswerConnection, GrokBuildProvider, LlmProviding,
    SharedRequestBudget,
};
use freely_platform_win::OrtProcessEngine;
#[cfg(feature = "whisper-local")]
use freely_platform_win::WhisperProcessEngine;
use freely_storage::{
    ApiAnswerSettings, AppPreferences, CustomAnswerSettings, DesktopLocalSpeechModel,
    LocalAnswerSettings,
};
use freely_stt::{ModelInstallError, SingleModelWorker, SpeechEngine};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::OnceCell;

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
        _speech_language: &str,
    ) -> Result<Arc<dyn SpeechEngine>> {
        anyhow::ensure!(
            self.is_ready_for(selection),
            "Verify the selected local speech model."
        );
        match self
            .installation
            .as_deref()
            .context("The selected speech model is unavailable.")?
        {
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
}

impl Drop for LocalModelPreparation {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Ordering::Release);
        }
    }
}

pub(super) struct Meeting {
    coordinator: Arc<SessionCoordinator>,
    pub(super) screen: Arc<WindowsScreenContext>,
    local_speech: Option<LocalSpeech>,
}

#[derive(Clone, Copy)]
pub(super) enum ScreenApproval<'a> {
    Question(&'a str),
    Retry(GenerationId),
    Automatic,
}

pub(super) enum MeetingAnswers {
    Desktop {
        local: Option<LocalAnswerSettings>,
        api: Option<ApiAnswerSettings>,
    },
    ChatGpt {
        session: DesktopChatGptSession,
        budget: Arc<SharedRequestBudget>,
    },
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
    pub(super) fn custom(settings: &CustomAnswerSettings) -> Result<Self> {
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
        let provider = connection.answer_provider(settings, Arc::clone(&budget))?;
        Ok(Self::Custom { provider, budget })
    }

    pub(super) fn has_answers(&self) -> bool {
        match self {
            Self::Desktop { local, api } => local.is_some() || api.is_some(),
            Self::ChatGpt { .. } | Self::GrokBuild { .. } | Self::Custom { .. } => true,
        }
    }
}

struct LocalSpeech {
    worker: Arc<SingleModelWorker>,
    cancel_startup: Arc<AtomicBool>,
}

impl Meeting {
    pub(super) fn start(
        capture: Arc<dyn AudioCaptureBackend>,
        engine: Arc<dyn SpeechEngine>,
        preferences: AppPreferences,
        answers: MeetingAnswers,
        context: MeetingContext,
        runtime: &tokio::runtime::Handle,
    ) -> Arc<Self> {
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
        coordinator.start(
            preferences,
            context.notes,
            context.pinned_facts,
            transcription_only,
            false,
        );
        Arc::new(Self {
            coordinator,
            screen,
            local_speech: Some(LocalSpeech {
                worker,
                cancel_startup,
            }),
        })
    }

    pub(super) fn start_cloud(
        capture: Arc<dyn AudioCaptureBackend>,
        preferences: AppPreferences,
        answers: MeetingAnswers,
        grant: CloudSpeechGrant,
        context: MeetingContext,
        runtime: &tokio::runtime::Handle,
    ) -> Arc<Self> {
        let transcriber: TranscriberFactory = Arc::new(|_, _, _| {
            Box::pin(async { Err("Local speech is unavailable in this cloud meeting.".into()) })
        });
        let (coordinator, screen, transcription_only) =
            Self::make_coordinator(capture, transcriber, answers);
        let _runtime = runtime.enter();
        coordinator.start_with_cloud_speech(
            preferences,
            context.notes,
            context.pinned_facts,
            transcription_only,
            false,
            grant,
        );
        Arc::new(Self {
            coordinator,
            screen,
            local_speech: None,
        })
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
            MeetingAnswers::ChatGpt { session, budget } => {
                let session = Arc::new(session);
                let provider: ProviderFactory = Arc::new(move |_, _, _| session.clone());
                (provider, WindowsScreenContext::new(None), budget)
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

    pub(super) fn select_screen(
        &self,
        source: WindowsScreenSource,
        crop: Option<ScreenCrop>,
        runtime: &tokio::runtime::Handle,
    ) -> Result<(), ScreenContextError> {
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

    pub(super) fn confirm_screen(
        &self,
        preview: &ScreenPreview,
        approval: ScreenApproval<'_>,
        runtime: &tokio::runtime::Handle,
    ) -> Result<(), ScreenContextError> {
        let _runtime = runtime.enter();
        if !matches!(
            self.coordinator.phase(),
            SessionPhase::Running | SessionPhase::Recovering
        ) {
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

    pub(super) fn revoke_screen(&self, runtime: &tokio::runtime::Handle) {
        let _runtime = runtime.enter();
        self.coordinator.set_screen_mode(ScreenContextMode::Off);
        self.coordinator.select_screen(None);
    }

    pub(super) fn slices(&self) -> &AppStateSlices {
        &self.coordinator.slices
    }

    pub(super) fn pause_or_resume(&self, runtime: &tokio::runtime::Handle) {
        let _runtime = runtime.enter();
        self.coordinator.pause_or_resume();
    }

    pub(super) fn revoke_cloud_speech(&self, runtime: &tokio::runtime::Handle) -> bool {
        let _runtime = runtime.enter();
        self.coordinator.revoke_cloud_speech()
    }

    pub(super) fn quick_action(&self, action: QuickAction, runtime: &tokio::runtime::Handle) {
        let _runtime = runtime.enter();
        self.coordinator.quick_action(action);
    }

    pub(super) fn ask_question(&self, question: &str, runtime: &tokio::runtime::Handle) {
        let _runtime = runtime.enter();
        self.coordinator.answer_now(question, false, false);
    }

    pub(super) fn can_retry_screen(&self, generation: GenerationId) -> bool {
        self.screen.recipient().is_some()
            && self.coordinator.can_retry_answer_with_screen(generation)
    }

    pub(super) fn retry_text_answer(
        &self,
        generation: GenerationId,
        runtime: &tokio::runtime::Handle,
    ) {
        let _runtime = runtime.enter();
        self.coordinator.retry_answer(generation, None);
    }

    pub(super) fn stop_answer(&self, generation: GenerationId, runtime: &tokio::runtime::Handle) {
        let _runtime = runtime.enter();
        self.coordinator.stop_answer(generation);
    }

    pub(super) async fn stop(self: Arc<Self>) -> Result<()> {
        let benchmark_session = freely_desktop::scene_trace::enabled()
            .then(|| self.coordinator.slices.session_status.borrow().session_id)
            .flatten();
        let worker = self.local_speech.as_ref().map(|speech| {
            speech.cancel_startup.store(true, Ordering::Release);
            speech.worker.clone()
        });
        self.coordinator.stop().await;
        if let Some(worker) = worker {
            tokio::task::spawn_blocking(move || worker.shutdown())
                .await
                .context("stopping the local speech worker")?;
        }
        freely_desktop::scene_trace::export_automatic_help(benchmark_session).await;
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
        );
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
        );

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
        );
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
        );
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
