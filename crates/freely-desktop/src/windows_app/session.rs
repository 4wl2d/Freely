use anyhow::{Context as _, Result};
use freely_app::{
    AppStateSlices, AudioCaptureBackend, DisabledScreenCapture, SessionCoordinator,
    TranscriberFactory,
};
use freely_audio::{SpeechTranscribing, WorkerTranscriberAdapter};
use freely_llm::{LlmError, LlmEventStream, LlmProviding, LlmRequest, SharedRequestBudget};
use freely_platform_win::OrtModelInstallation;
use freely_storage::AppPreferences;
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

        let coordinator = SessionCoordinator::new(
            Arc::default(),
            capture,
            Arc::<DisabledScreenCapture>::default(),
            Arc::<SharedRequestBudget>::default(),
            transcriber,
            Arc::new(|_, _, _| Arc::new(TranscriptionOnly)),
        );
        {
            let _runtime = runtime.enter();
            coordinator.start(preferences, String::new(), String::new(), true, false);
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

    pub(super) async fn stop(self: Arc<Self>) -> Result<()> {
        self.cancel_startup.store(true, Ordering::Release);
        self.coordinator.stop().await;
        tokio::task::spawn_blocking(move || self.worker.shutdown())
            .await
            .context("stopping the local speech worker")
    }
}

struct TranscriptionOnly;

impl LlmProviding for TranscriptionOnly {
    fn stream(
        &self,
        _: LlmRequest,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        Box::pin(async { Err(LlmError::Cancelled) })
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
}
