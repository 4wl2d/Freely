use crate::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repeated_session_stop_awaits_late_native_start_and_clears_all_slices() {
    let capture = MockCapture::new(false, false);
    let start = Gate::new();
    *capture.hold_mic_start.lock() = Some(Arc::clone(&start));
    let coordinator = transcription_fixture(capture.clone(), silent_model());
    coordinator.start(microphone_only(), String::new(), String::new(), true, false);
    start.wait_until_entered().await;

    let first = {
        let coordinator = Arc::clone(&coordinator);
        tokio::spawn(async move { coordinator.stop().await })
    };
    eventually(|| coordinator.phase() == SessionPhase::Stopping).await;
    let second = {
        let coordinator = Arc::clone(&coordinator);
        tokio::spawn(async move { coordinator.stop().await })
    };
    coordinator.start(microphone_only(), String::new(), String::new(), true, false);
    assert_eq!(capture.mic_starts.lock().len(), 1);
    assert!(!first.is_finished());
    start.open();
    tokio::time::timeout(Duration::from_secs(3), async {
        first.await.unwrap();
        second.await.unwrap();
    })
    .await
    .unwrap();
    assert_eq!(coordinator.phase(), SessionPhase::Idle);
    assert_eq!(coordinator.owned_task_count(), 0);
    assert!(capture.mic_ingress.lock().is_none());
    assert!(coordinator.slices.transcript.borrow().segments.is_empty());
    assert!(coordinator
        .slices
        .source_metrics
        .borrow()
        .metrics
        .is_empty());
}

#[tokio::test]
async fn stop_during_source_transition_drops_queued_resume() {
    let capture = MockCapture::new(false, false);
    let release = Gate::new();
    *capture.hold_mic_stop.lock() = Some(Arc::clone(&release));
    let coordinator = transcription_fixture(capture.clone(), silent_model());
    coordinator.start(microphone_only(), String::new(), String::new(), true, false);
    eventually(|| coordinator.phase() == SessionPhase::Running).await;

    coordinator.toggle_source(AudioSource::LocalUser);
    release.wait_until_entered().await;
    coordinator.pause_or_resume();
    let stopping = {
        let coordinator = Arc::clone(&coordinator);
        tokio::spawn(async move { coordinator.stop().await })
    };
    eventually(|| coordinator.phase() == SessionPhase::Stopping).await;
    release.open();
    tokio::time::timeout(Duration::from_secs(3), stopping)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(capture.mic_starts.lock().len(), 1);
    assert_eq!(coordinator.phase(), SessionPhase::Idle);
    assert_eq!(coordinator.owned_task_count(), 0);
}

#[tokio::test]
async fn transcription_only_skips_saved_answer_provider_and_visual_access_for_one_meeting() {
    let (provider, mut requests) = ControlledProvider::new();
    let factories = Arc::new(AtomicUsize::new(0));
    let opened = factories.clone();
    let native = Arc::new(MockScreen::default());
    let coordinator = SessionCoordinator::new(
        Arc::new(AppStateSlices::new()),
        MockCapture::new(false, false),
        native.clone(),
        Arc::new(SharedRequestBudget::default()),
        silent_model(),
        Arc::new(move |_, _, _| {
            opened.fetch_add(1, Ordering::Relaxed);
            provider.clone()
        }),
    );
    let mut settings = microphone_only();
    settings.ai.automatic_answers = true;
    settings.ai.local_speech_triggers_answers = true;
    coordinator.start(
        settings.clone(),
        "Meeting notes".into(),
        String::new(),
        true,
        true,
    );
    eventually(|| coordinator.phase() == SessionPhase::Running).await;
    assert_eq!(factories.load(Ordering::Relaxed), 0);
    let session = SessionId::from_uuid(
        coordinator
            .slices
            .session_status
            .borrow()
            .session_id
            .unwrap(),
    );
    assert!(coordinator.screen_session_epoch(session).is_none());
    coordinator.select_screen(screen("blocked"));
    let token = coordinator.prepare_screen_consent(ScreenContextMode::Automatic);
    assert!(!coordinator.commit_screen_intent(token));
    let source = AudioSource::LocalUser;
    let stream = coordinator.current_source_epoch(source);
    let mut segment = final_segment(source, stream, 1, "How does this work?");
    segment.start_time = 0.0;
    segment.end_time = 0.000_001;
    coordinator.receive_event(
        TranscriptEvent::Insert(segment),
        source,
        coordinator.active_epoch(),
        stream,
    );
    eventually(|| {
        coordinator
            .slices
            .transcript
            .borrow()
            .last_question
            .is_some()
    })
    .await;
    coordinator.answer_now("Explain the screen", true, false);
    assert!(
        !coordinator.answer_reviewed_screen_question("What is visible?", VisualSnapshotId::new())
    );
    for action in [
        QuickAction::Hint,
        QuickAction::Say,
        QuickAction::Clarify,
        QuickAction::Summary,
    ] {
        coordinator.quick_action(action);
    }
    assert!(requests.try_recv().is_err());
    assert_eq!(native.captures.load(Ordering::Relaxed), 0);
    assert!(coordinator
        .slices
        .answer
        .borrow()
        .presentation
        .displayed()
        .is_none());
    coordinator.stop().await;

    coordinator.start(settings, String::new(), String::new(), false, true);
    eventually(|| coordinator.phase() == SessionPhase::Running).await;
    assert_eq!(factories.load(Ordering::Relaxed), 1);
    coordinator.answer_now("Ask next meeting", false, false);
    let (request, _) = next_request(&mut requests).await;
    assert!(request.selected_context.contains("Ask next meeting"));
    assert!(!request.selected_context.contains("Meeting notes"));
    coordinator.stop().await;
}

#[tokio::test]
async fn old_deferred_consent_cannot_enable_a_new_session() {
    let native = Arc::new(MockScreen::default());
    let (provider, mut requests) = ControlledProvider::new();
    let coordinator = session_fixture(
        MockCapture::new(false, false),
        native.clone(),
        provider,
        silent_model(),
    );
    coordinator.start(
        microphone_only(),
        String::new(),
        String::new(),
        false,
        false,
    );
    eventually(|| coordinator.phase() == SessionPhase::Running).await;
    coordinator.select_screen(screen("retired"));
    let retired = coordinator.prepare_screen_consent(ScreenContextMode::Manual);
    coordinator.stop().await;

    coordinator.start(
        microphone_only(),
        String::new(),
        String::new(),
        false,
        false,
    );
    coordinator.pause_or_resume();
    coordinator.pause_or_resume();
    eventually(|| {
        coordinator
            .slices
            .session_status
            .borrow()
            .sources
            .get(&AudioSource::LocalUser)
            == Some(&SourceStatus::Running)
    })
    .await;
    coordinator.set_screen_mode(ScreenContextMode::Manual);
    assert_eq!(native.config.lock().0, ScreenContextMode::Off);
    assert!(native.config.lock().1.is_none());
    coordinator.select_screen(screen("fixture"));
    assert!(!coordinator.commit_screen_intent(retired));
    assert_eq!(native.config.lock().0, ScreenContextMode::Off);
    coordinator.answer_now("Describe my screen", true, false);
    eventually(|| {
        coordinator
            .slices
            .answer
            .borrow()
            .presentation
            .displayed()
            .is_some_and(|answer| answer.lifecycle == AnswerLifecycle::Failed)
    })
    .await;
    assert_eq!(native.captures.load(Ordering::Relaxed), 0);
    assert!(requests.try_recv().is_err());

    coordinator.answer_now("Show a detailed plan", false, true);
    let (request, events) = next_request(&mut requests).await;
    assert!(request.detailed);
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    coordinator.stop().await;
}

type ModelAcquisition =
    Pin<Box<dyn Future<Output = Result<Arc<dyn SpeechTranscribing>, String>> + Send>>;

struct ControlledTranscriber {
    stops: AtomicUsize,
    entered: Semaphore,
    inference_active: AtomicBool,
    cleanup_overlapped: AtomicBool,
}

impl ControlledTranscriber {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            stops: AtomicUsize::new(0),
            entered: Semaphore::new(0),
            inference_active: AtomicBool::new(false),
            cleanup_overlapped: AtomicBool::new(false),
        })
    }
}

impl SpeechTranscribing for ControlledTranscriber {
    fn transcribe(
        &self,
        _samples: &[f32],
        cancel: &AtomicBool,
    ) -> Result<SpeechHypothesis, SttError> {
        self.inference_active.store(true, Ordering::Release);
        self.entered.add_permits(1);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !cancel.load(Ordering::Acquire) {
            assert!(
                std::time::Instant::now() < deadline,
                "inference cancellation was never requested"
            );
            std::thread::park_timeout(Duration::from_millis(1));
        }
        self.inference_active.store(false, Ordering::Release);
        Err(SttError::Cancelled)
    }

    fn stop(&self) {
        if self.inference_active.load(Ordering::Acquire) {
            self.cleanup_overlapped.store(true, Ordering::Release);
        }
        self.stops.fetch_add(1, Ordering::Relaxed);
    }
}

#[tokio::test]
async fn stop_waits_for_late_model_acquisition_without_starting_a_source() {
    let capture = MockCapture::new(false, false);
    let preparation = Gate::new();
    let transcriber = ControlledTranscriber::new();
    let factory = {
        let preparation = Arc::clone(&preparation);
        let transcriber = Arc::clone(&transcriber);
        Arc::new(move |_, _, _| -> ModelAcquisition {
            let preparation = Arc::clone(&preparation);
            let transcriber = Arc::clone(&transcriber);
            Box::pin(async move {
                preparation.hold().await;
                Ok(transcriber as Arc<dyn SpeechTranscribing>)
            })
        })
    };
    let coordinator = transcription_fixture(capture.clone(), factory);
    coordinator.start(microphone_only(), String::new(), String::new(), true, false);
    preparation.wait_until_entered().await;
    let stopping = {
        let coordinator = Arc::clone(&coordinator);
        tokio::spawn(async move { coordinator.stop().await })
    };
    eventually(|| coordinator.phase() == SessionPhase::Stopping).await;
    assert!(!stopping.is_finished());
    preparation.open();
    tokio::time::timeout(Duration::from_secs(3), stopping)
        .await
        .unwrap()
        .unwrap();
    assert!(capture.mic_starts.lock().is_empty());
    assert_eq!(transcriber.stops.load(Ordering::Relaxed), 1);
    assert_eq!(coordinator.owned_task_count(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_cancels_and_joins_blocking_inference_before_cleanup() {
    let capture = MockCapture::new(false, false);
    let transcriber = ControlledTranscriber::new();
    let factory = {
        let transcriber = Arc::clone(&transcriber);
        Arc::new(move |_, _, _| -> ModelAcquisition {
            let transcriber = Arc::clone(&transcriber);
            Box::pin(async move { Ok(transcriber as Arc<dyn SpeechTranscribing>) })
        })
    };
    let coordinator = transcription_fixture(capture.clone(), factory);
    coordinator.start(microphone_only(), String::new(), String::new(), true, false);
    eventually(|| coordinator.phase() == SessionPhase::Running).await;
    let ingress = capture.mic_ingress.lock().as_ref().unwrap().clone();
    ingress.offer(
        &[0.2; 8000],
        16000.0,
        freely_audio::monotonic_uptime_seconds(),
    );
    tokio::time::timeout(Duration::from_secs(3), transcriber.entered.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    tokio::time::timeout(Duration::from_secs(3), coordinator.stop())
        .await
        .unwrap();
    assert!(!transcriber.inference_active.load(Ordering::Acquire));
    assert!(!transcriber.cleanup_overlapped.load(Ordering::Acquire));
    assert_eq!(transcriber.stops.load(Ordering::Relaxed), 1);
    assert_eq!(coordinator.owned_task_count(), 0);
}
