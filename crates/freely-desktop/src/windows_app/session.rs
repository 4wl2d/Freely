use anyhow::{Context as _, Result};
use freely_app::{
    AppStateSlices, AudioCaptureBackend, DisabledScreenCapture, ProviderFactory, QuickAction,
    SessionCoordinator, TranscriberFactory,
};
use freely_audio::{SpeechTranscribing, WorkerTranscriberAdapter};
use freely_llm::{
    LlmError, LlmEventStream, LlmProviding, LlmRequest, LocalAnswerConfiguration,
    LocalAnswerConnection, SharedRequestBudget,
};
use freely_platform_win::OrtModelInstallation;
use freely_storage::{AppPreferences, LocalAnswerSettings};
use freely_stt::{ModelInstallError, SingleModelWorker, SpeechEngine};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::OnceCell;

pub(super) async fn prepare_models(
    installation: Arc<OrtModelInstallation>,
    cancel: Arc<AtomicBool>,
    download: bool,
) -> Result<(), ModelInstallError> {
    if download {
        installation.preprocessor.install(cancel.clone()).await?;
        installation.transducer.install(cancel).await?;
        return Ok(());
    }

    tokio::task::spawn_blocking(move || {
        installation.preprocessor.verified_installation(&cancel)?;
        installation.transducer.verified_installation(&cancel)?;
        Ok(())
    })
    .await
    .map_err(|_| ModelInstallError::StorageUnavailable)?
}

pub(super) fn model_bytes(installation: &OrtModelInstallation) -> (u64, u64) {
    let preprocessor = installation.preprocessor.progress();
    let transducer = installation.transducer.progress();
    (
        preprocessor
            .completed_bytes
            .min(preprocessor.total_bytes)
            .saturating_add(transducer.completed_bytes.min(transducer.total_bytes)),
        preprocessor
            .total_bytes
            .saturating_add(transducer.total_bytes),
    )
}

pub(super) struct Meeting {
    coordinator: Arc<SessionCoordinator>,
    worker: Arc<SingleModelWorker>,
    cancel_startup: Arc<AtomicBool>,
}

impl Meeting {
    pub(super) fn start(
        capture: Arc<dyn AudioCaptureBackend>,
        engine: Arc<dyn SpeechEngine>,
        preferences: AppPreferences,
        answer: Option<LocalAnswerSettings>,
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

        let (provider, transcription_only) = answer_provider(answer);
        let coordinator = SessionCoordinator::new(
            Arc::default(),
            capture,
            Arc::<DisabledScreenCapture>::default(),
            Arc::<SharedRequestBudget>::default(),
            transcriber,
            provider,
        );
        {
            let _runtime = runtime.enter();
            coordinator.start(
                preferences,
                String::new(),
                String::new(),
                transcription_only,
                false,
            );
        }
        Arc::new(Self {
            coordinator,
            worker,
            cancel_startup,
        })
    }

    pub(super) fn slices(&self) -> &AppStateSlices {
        &self.coordinator.slices
    }

    pub(super) fn pause_or_resume(&self, runtime: &tokio::runtime::Handle) {
        let _runtime = runtime.enter();
        self.coordinator.pause_or_resume();
    }

    pub(super) fn quick_action(&self, action: QuickAction, runtime: &tokio::runtime::Handle) {
        let _runtime = runtime.enter();
        self.coordinator.quick_action(action);
    }

    pub(super) fn ask_question(&self, question: &str, runtime: &tokio::runtime::Handle) {
        let _runtime = runtime.enter();
        self.coordinator.answer_now(question, false, false);
    }

    pub(super) fn cancel_answer(&self, runtime: &tokio::runtime::Handle) {
        let _runtime = runtime.enter();
        self.coordinator.cancel_answer();
    }

    pub(super) async fn stop(self: Arc<Self>) -> Result<()> {
        self.cancel_startup.store(true, Ordering::Release);
        self.coordinator.stop().await;
        tokio::task::spawn_blocking(move || self.worker.shutdown())
            .await
            .context("stopping the local speech worker")
    }
}

fn answer_provider(answer: Option<LocalAnswerSettings>) -> (ProviderFactory, bool) {
    let Some(answer) = answer else {
        return (
            Arc::new(|_, _, _| Arc::new(UnavailableAnswer(LlmError::NoAnswerConnection))),
            true,
        );
    };
    let connection = LocalAnswerConnection::new(answer.profile, &answer.endpoint, None);
    let configuration = LocalAnswerConfiguration::new(answer.model);
    (
        Arc::new(move |_, budget, _| match &connection {
            Ok(connection) => Arc::new(connection.provider(configuration.clone(), budget)),
            Err(error) => Arc::new(UnavailableAnswer(error.clone().into())),
        }),
        false,
    )
}

struct UnavailableAnswer(LlmError);

impl LlmProviding for UnavailableAnswer {
    fn stream(
        &self,
        _: LlmRequest,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        Box::pin(async { Err(self.0.clone()) })
    }

    fn cancel_all(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async {})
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
    use std::time::Duration;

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
            None,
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
    async fn unavailable_meeting_application_leaves_microphone_running() {
        let capture = Arc::new(TestCapture::default());
        let mut preferences = DesktopSettings::default().preferences;
        preferences.audio.system_audio_enabled = true;
        preferences.audio.application_bundle_id = Some("meeting.exe".into());
        let meeting = Meeting::start(
            capture.clone(),
            Arc::new(TestEngine::default()),
            preferences,
            None,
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
            Some(LocalAnswerSettings {
                profile: LocalAnswerProfile::LlamaServer,
                endpoint,
                model: MODEL.into(),
            }),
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
