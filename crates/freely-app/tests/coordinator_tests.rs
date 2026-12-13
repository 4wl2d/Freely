use freely_app::*;
use freely_audio::{
    AudioCaptureError, AudioIngress, SpeechStreamFuture, SpeechTranscribing, StreamingSpeechIo,
    StreamingSpeechSource, StreamingSpeechTranscribing,
};
use freely_core::{
    AnswerLifecycle, AnswerStyle, AudioSource, ConversationEngine, GenerationId, QuestionState,
    ScreenContextMode, SegmentId, SessionEpoch, SessionId, SessionPhase, SourceEpoch, SourceStatus,
    TranscriptEvent, TranscriptFinality, TranscriptSegment, VisualSnapshotId,
};
use freely_llm::{
    LlmError, LlmEvent, LlmEventStream, LlmProviding, LlmRequest, LlmUsage, SharedRequestBudget,
    XaiError,
};
use freely_storage::{
    AiPreferences, AppPreferences, MeetingContextPreset, SystemAudioScope, UserProfile,
};
use freely_stt::{SpeechHypothesis, SttError};
use parking_lot::Mutex;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::{mpsc, Semaphore};

#[test]
fn automatic_screen_relevance_accepts_russian_and_english_visual_references() {
    for question in [
        "What does this diagram show?",
        "Why does this code return null?",
        "Что выделено на ЭКРАНЕ?",
        "Что меняется на этом графике?",
        "Поясни второй слайд",
    ] {
        assert!(GenerationCoordinator::needs_screen(question), "{question}");
    }
    for question in [
        "What is the screening schedule?",
        "What changed in the pipeline?",
        "Уточни график встреч",
        "Как настраивать распознавание?",
    ] {
        assert!(!GenerationCoordinator::needs_screen(question), "{question}");
    }
}

struct MockProvider {
    requests: Mutex<Vec<LlmRequest>>,
    chunks: Vec<LlmEvent>,
    delay_ms: u64,
    cancel_calls: AtomicUsize,
}

impl MockProvider {
    fn new(chunks: Vec<LlmEvent>, delay_ms: u64) -> Arc<Self> {
        Arc::new(Self {
            requests: Mutex::new(Vec::new()),
            chunks,
            delay_ms,
            cancel_calls: AtomicUsize::new(0),
        })
    }
}

impl LlmProviding for MockProvider {
    fn stream(
        &self,
        request: LlmRequest,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        self.requests.lock().push(request);
        let chunks = self.chunks.clone();
        let delay_ms = self.delay_ms;
        Box::pin(async move {
            let (tx, rx) = mpsc::channel(256);
            tokio::spawn(async move {
                for ev in chunks {
                    if delay_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    }
                    if tx.send(Ok(ev)).await.is_err() {
                        break;
                    }
                }
            });
            Ok(rx)
        })
    }

    fn cancel_all(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        self.cancel_calls.fetch_add(1, Ordering::Relaxed);
        Box::pin(async {})
    }
}

struct MockCapture {
    mic_fail: bool,
    sys_fail: AtomicBool,
    mic_ingress: Mutex<Option<Arc<AudioIngress>>>,
    sys_ingress: Mutex<Option<Arc<AudioIngress>>>,
    mic_starts: Mutex<Vec<Option<String>>>,
    sys_starts: Mutex<Vec<SystemAudioSelection>>,
    hold_mic_start: Mutex<Option<Arc<Gate>>>,
    hold_mic_stop: Mutex<Option<Arc<Gate>>>,
    hold_sys_stop: Mutex<Option<Arc<Gate>>>,
}

impl MockCapture {
    fn new(mic_fail: bool, sys_fail: bool) -> Arc<Self> {
        Arc::new(Self {
            mic_fail,
            sys_fail: AtomicBool::new(sys_fail),
            mic_ingress: Mutex::new(None),
            sys_ingress: Mutex::new(None),
            mic_starts: Mutex::new(Vec::new()),
            sys_starts: Mutex::new(Vec::new()),
            hold_mic_start: Mutex::new(None),
            hold_mic_stop: Mutex::new(None),
            hold_sys_stop: Mutex::new(None),
        })
    }
}

impl AudioCaptureBackend for MockCapture {
    fn start_microphone(
        &self,
        device_uid: Option<String>,
        ingress: Arc<AudioIngress>,
    ) -> Pin<Box<dyn Future<Output = Result<(), AudioCaptureError>> + Send + '_>> {
        self.mic_starts.lock().push(device_uid);
        let gate = self.hold_mic_start.lock().take();
        Box::pin(async move {
            if let Some(gate) = gate {
                gate.hold().await;
            }
            *self.mic_ingress.lock() = Some(ingress);
            if self.mic_fail {
                Err(AudioCaptureError::NoDevice)
            } else {
                Ok(())
            }
        })
    }

    fn stop_microphone(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let gate = self.hold_mic_stop.lock().take();
        Box::pin(async move {
            if let Some(gate) = gate {
                gate.hold().await;
            }
            if let Some(ingress) = self.mic_ingress.lock().take() {
                ingress.close();
            }
        })
    }

    fn start_system(
        &self,
        selection: SystemAudioSelection,
        ingress: Arc<AudioIngress>,
    ) -> Pin<Box<dyn Future<Output = Result<(), AudioCaptureError>> + Send + '_>> {
        let fail = self.sys_fail.load(Ordering::Acquire);
        self.sys_starts.lock().push(selection);
        *self.sys_ingress.lock() = Some(ingress);
        Box::pin(async move {
            if fail {
                Err(AudioCaptureError::NoApplication)
            } else {
                Ok(())
            }
        })
    }

    fn stop_system(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let gate = self.hold_sys_stop.lock().take();
        Box::pin(async move {
            if let Some(gate) = gate {
                gate.hold().await;
            }
            if let Some(ingress) = self.sys_ingress.lock().take() {
                ingress.close();
            }
        })
    }
}

struct SilentTranscriber;
impl SpeechTranscribing for SilentTranscriber {
    fn transcribe(
        &self,
        _samples: &[f32],
        _cancel: &AtomicBool,
    ) -> Result<SpeechHypothesis, SttError> {
        Ok(SpeechHypothesis {
            text: String::new(),
            confidence: None,
            token_count: 0,
            processing_ms: 0.1,
        })
    }
}

struct Gate {
    entered: Semaphore,
    released: Semaphore,
}

impl Gate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            entered: Semaphore::new(0),
            released: Semaphore::new(0),
        })
    }

    async fn hold(&self) {
        self.entered.add_permits(1);
        self.released.acquire().await.unwrap().forget();
    }

    async fn wait_until_entered(&self) {
        tokio::time::timeout(Duration::from_secs(3), self.entered.acquire())
            .await
            .expect("operation never reached its gate")
            .unwrap()
            .forget();
    }

    fn open(&self) {
        self.released.add_permits(1);
    }
}

async fn eventually(check: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while !check() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("expected state transition did not arrive");
}

type RecordedRequest = (LlmRequest, mpsc::Sender<Result<LlmEvent, LlmError>>);

struct ControlledProvider {
    requests: mpsc::UnboundedSender<RecordedRequest>,
    hold_cleanup: Mutex<Option<Arc<Gate>>>,
}

impl ControlledProvider {
    fn new() -> (Arc<Self>, mpsc::UnboundedReceiver<RecordedRequest>) {
        let (requests, receiver) = mpsc::unbounded_channel();
        (
            Arc::new(Self {
                requests,
                hold_cleanup: Mutex::new(None),
            }),
            receiver,
        )
    }
}

impl LlmProviding for ControlledProvider {
    fn stream(
        &self,
        request: LlmRequest,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        Box::pin(async move {
            let (events, receiver) = mpsc::channel(16);
            self.requests.send((request, events)).unwrap();
            Ok(receiver)
        })
    }

    fn cancel_all(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let gate = self.hold_cleanup.lock().take();
        Box::pin(async move {
            if let Some(gate) = gate {
                gate.hold().await;
            }
        })
    }
}

async fn next_request(receiver: &mut mpsc::UnboundedReceiver<RecordedRequest>) -> RecordedRequest {
    tokio::time::timeout(Duration::from_secs(3), receiver.recv())
        .await
        .expect("request did not reach the transport")
        .unwrap()
}

#[derive(Default)]
struct MockScreen {
    config: Mutex<(ScreenContextMode, Option<ScreenSelection>, u64)>,
    held_capture: Mutex<Option<Arc<Gate>>>,
    captures: AtomicUsize,
}

impl ScreenCapturing for MockScreen {
    fn configure(&self, mode: ScreenContextMode, selection: Option<ScreenSelection>) {
        let mut config = self.config.lock();
        if config.0 != mode || config.1 != selection {
            *config = (mode, selection, config.2 + 1);
        }
    }

    fn capture(
        &self,
        _manual: bool,
    ) -> Pin<Box<dyn Future<Output = Result<CapturedVisualFrame, String>> + Send + '_>> {
        Box::pin(async {
            self.captures.fetch_add(1, Ordering::Relaxed);
            let revision = self.config.lock().2;
            let gate = self.held_capture.lock().take();
            if let Some(gate) = gate {
                gate.hold().await;
            }
            Ok(CapturedVisualFrame {
                png: vec![137, 80, 78, 71, 13, 10, 26, 10],
                width: 1,
                height: 1,
                selection_revision: revision,
            })
        })
    }

    fn is_current(&self, captured: &CapturedVisualFrame) -> bool {
        let config = self.config.lock();
        config.0 != ScreenContextMode::Off && captured.selection_revision == config.2
    }

    fn clear(&self) {
        self.configure(ScreenContextMode::Off, None);
    }
}

#[derive(Default)]
struct OwnedMockScreen {
    direct: MockScreen,
    request: Mutex<Option<ScreenCaptureRequest>>,
    upload_lease: Mutex<Option<Weak<AtomicBool>>>,
}

impl ScreenCapturing for OwnedMockScreen {
    fn configure(&self, mode: ScreenContextMode, selection: Option<ScreenSelection>) {
        self.direct.configure(mode, selection);
    }

    fn capture(
        &self,
        manual: bool,
    ) -> Pin<Box<dyn Future<Output = Result<CapturedVisualFrame, String>> + Send + '_>> {
        self.direct.capture(manual)
    }

    fn capture_for_generation(
        &self,
        request: ScreenCaptureRequest,
    ) -> Pin<Box<dyn Future<Output = Result<ScreenCapture, String>> + Send + '_>> {
        Box::pin(async move {
            let frame = self.capture(request.manual).await?;
            *self.request.lock() = Some(request);
            let upload = Arc::new(AtomicBool::new(true));
            *self.upload_lease.lock() = Some(Arc::downgrade(&upload));
            Ok(ScreenCapture {
                frame,
                upload_admission: Some(Arc::new(move || upload.load(Ordering::Acquire))),
            })
        })
    }

    fn is_current(&self, captured: &CapturedVisualFrame) -> bool {
        self.direct.is_current(captured)
    }

    fn clear(&self) {
        self.direct.clear();
    }
}

fn screen(id: &str) -> Option<ScreenSelection> {
    Some(ScreenSelection {
        source_id: id.to_owned(),
        display_crop: None,
    })
}

fn grant_screen(coordinator: &GenerationCoordinator, mode: ScreenContextMode) {
    let revision = coordinator.prepare_screen_mode(mode);
    assert!(coordinator.commit_screen_configuration(revision));
}

fn generation_fixture(
    provider: Arc<dyn LlmProviding>,
    screen: Arc<dyn ScreenCapturing>,
) -> (
    Arc<GenerationCoordinator>,
    Arc<AppStateSlices>,
    Arc<Mutex<ConversationEngine>>,
) {
    let slices = Arc::new(AppStateSlices::new());
    let conversation = Arc::new(Mutex::new(ConversationEngine::default()));
    let epoch = SessionEpoch::new(1);
    let session_id = SessionId::new();
    conversation.lock().begin(session_id, epoch, false);
    let coordinator = GenerationCoordinator::new(
        Arc::clone(&conversation),
        screen,
        provider,
        Arc::new(SharedRequestBudget::default()),
        Arc::clone(&slices),
        epoch,
        session_id,
        0.0,
        AiPreferences::default(),
        None,
    );
    (coordinator, slices, conversation)
}

fn session_fixture(
    capture: Arc<MockCapture>,
    screen: Arc<dyn ScreenCapturing>,
    provider: Arc<dyn LlmProviding>,
    factory: TranscriberFactory,
) -> Arc<SessionCoordinator> {
    SessionCoordinator::new(
        Arc::new(AppStateSlices::new()),
        capture,
        screen,
        Arc::new(SharedRequestBudget::default()),
        factory,
        Arc::new(move |_, _, _| Arc::clone(&provider)),
    )
}

fn silent_model() -> TranscriberFactory {
    Arc::new(|_, _, _| {
        Box::pin(async { Ok(Arc::new(SilentTranscriber) as Arc<dyn SpeechTranscribing>) })
    })
}

#[cfg(feature = "speech-benchmark")]
#[tokio::test]
async fn benchmark_observer_receives_only_accepted_transcript_events() {
    let coordinator = session_fixture(
        MockCapture::new(false, false),
        Arc::new(MockScreen::default()),
        MockProvider::new(vec![], 0),
        silent_model(),
    );
    let (accepted, mut observations) = mpsc::unbounded_channel();
    assert!(
        coordinator.set_benchmark_transcript_observer(Arc::new(move |event, accepted_at| {
            accepted.send((event, accepted_at)).unwrap();
        }))
    );
    coordinator.start(microphone_only(), String::new(), String::new(), true, false);
    eventually(|| coordinator.phase() == SessionPhase::Running).await;

    let source = AudioSource::LocalUser;
    let stream = coordinator.current_source_epoch(source);
    let mut segment = final_segment(source, stream, 1, "Benchmark transcript");
    segment.start_time = 0.0;
    segment.end_time = 0.000_001;
    let event = TranscriptEvent::Upsert(segment.clone());
    let epoch = coordinator.active_epoch();
    let submitted = freely_audio::monotonic_uptime_seconds();
    coordinator.receive_event(event.clone(), source, epoch, stream);
    coordinator.receive_event(event, source, epoch, stream);
    let (observed, accepted_at) = observations.try_recv().unwrap();
    assert!(matches!(observed, TranscriptEvent::Upsert(value) if value == segment));
    assert!(submitted <= accepted_at && accepted_at <= freely_audio::monotonic_uptime_seconds());
    assert!(observations.try_recv().is_err());

    coordinator.stop().await;
}

fn microphone_only() -> AppPreferences {
    let mut preferences = AppPreferences::default();
    preferences.audio.microphone_enabled = true;
    preferences.audio.system_audio_enabled = false;
    preferences
}

fn final_segment(
    source: AudioSource,
    stream_epoch: SourceEpoch,
    sequence: u64,
    text: &str,
) -> TranscriptSegment {
    TranscriptSegment {
        id: SegmentId::new(),
        source,
        stream_epoch,
        sequence,
        start_time: sequence as f64,
        end_time: sequence as f64 + 0.1,
        text: text.to_owned(),
        confidence: None,
        finality: TranscriptFinality::Final,
        revision: 1,
    }
}

#[tokio::test]
async fn displayed_answer_controls_follow_the_generation_and_repeat_only_its_text_context() {
    let (provider, mut requests) = ControlledProvider::new();
    let screen_capture = Arc::new(MockScreen::default());
    let coordinator = session_fixture(
        MockCapture::new(false, false),
        screen_capture.clone(),
        provider,
        silent_model(),
    );
    let mut prefs = microphone_only();
    prefs.ai.automatic_answers = false;
    coordinator.start(
        prefs,
        "Use the test plan".into(),
        String::new(),
        false,
        false,
    );
    eventually(|| coordinator.phase() == SessionPhase::Running).await;
    coordinator.answer_now("What changed on this screen?", false, false);
    let (first, events) = next_request(&mut requests).await;
    let id = GenerationId::from_uuid(first.diagnostic_request_id);
    assert!(!coordinator.edit_displayed_answer(id, AnswerEdit::Detailed));
    assert!(!coordinator.edit_displayed_answer(id, AnswerEdit::Clear));
    events
        .send(Ok(LlmEvent::TextDelta("First answer".into())))
        .await
        .unwrap();
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    let answer = &coordinator.slices.answer;
    eventually(|| answer.borrow().can_detail()).await;
    assert!(coordinator.edit_displayed_answer(id, AnswerEdit::Freeze));
    assert!(!answer.borrow().can_detail());
    for stale in [AnswerEdit::Clear, AnswerEdit::Freeze, AnswerEdit::Detailed] {
        assert!(!coordinator.edit_displayed_answer(id, stale));
    }
    assert!(coordinator.edit_displayed_answer(id, AnswerEdit::Unfreeze));
    assert!(!coordinator.edit_displayed_answer(id, AnswerEdit::Unfreeze));

    let source = AudioSource::LocalUser;
    let stream = coordinator.current_source_epoch(source);
    coordinator.receive_event(
        TranscriptEvent::Insert(final_segment(
            source,
            stream,
            1,
            "New unrelated meeting topic",
        )),
        source,
        coordinator.active_epoch(),
        stream,
    );
    assert_eq!(coordinator.slices.transcript.borrow().segments.len(), 1);
    coordinator.select_screen(screen("later-selection"));
    coordinator.set_screen_mode(ScreenContextMode::Automatic);
    assert!(coordinator.edit_displayed_answer(id, AnswerEdit::Detailed));
    assert!(!coordinator.edit_displayed_answer(id, AnswerEdit::Detailed));
    let (detail, events) = next_request(&mut requests).await;
    assert!(detail.detailed);
    assert_ne!(detail.diagnostic_request_id, first.diagnostic_request_id);
    assert_eq!(detail.selected_context, first.selected_context);
    assert!(detail.image.is_none());
    assert_eq!(screen_capture.captures.load(Ordering::Relaxed), 0);
    events
        .send(Ok(LlmEvent::TextDelta("Expanded".into())))
        .await
        .unwrap();
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| {
        answer
            .borrow()
            .presentation
            .displayed()
            .is_some_and(|displayed| {
                displayed.text == "Expanded" && displayed.lifecycle == AnswerLifecycle::Completed
            })
    })
    .await;
    assert!(!answer.borrow().can_detail());
    for stale in [
        AnswerEdit::Clear,
        AnswerEdit::Freeze,
        AnswerEdit::Unfreeze,
        AnswerEdit::Detailed,
    ] {
        assert!(!coordinator.edit_displayed_answer(id, stale));
    }
    let detailed_id = GenerationId::from_uuid(detail.diagnostic_request_id);
    assert!(coordinator.edit_displayed_answer(detailed_id, AnswerEdit::Clear));
    assert!(answer.borrow().presentation.displayed().is_none());
    assert_eq!(coordinator.slices.transcript.borrow().segments.len(), 1);
    coordinator.stop().await;
    assert!(!coordinator.edit_displayed_answer(detailed_id, AnswerEdit::Detailed));
}

#[tokio::test]
async fn no_visible_text_before_a_terminal_event_or_disconnect_requires_explicit_retry() {
    for terminal in [
        None,
        Some(Err(LlmError::Xai(XaiError::Network))),
        Some(Ok(LlmEvent::Completed)),
    ] {
        let (provider, mut requests) = ControlledProvider::new();
        let cleanup = Gate::new();
        *provider.hold_cleanup.lock() = Some(cleanup.clone());
        let coordinator = session_fixture(
            MockCapture::new(false, false),
            Arc::new(MockScreen::default()),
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
        coordinator.answer_now("How should we order the requests?", false, false);
        let (first, events) = next_request(&mut requests).await;
        let first_id = GenerationId::from_uuid(first.diagnostic_request_id);

        let whitespace = " \n";
        events
            .send(Ok(LlmEvent::TextDelta(whitespace.into())))
            .await
            .unwrap();
        eventually(|| {
            coordinator
                .slices
                .answer
                .borrow()
                .presentation
                .displayed()
                .is_some_and(|answer| answer.text == whitespace)
        })
        .await;
        assert!(coordinator
            .slices
            .answer
            .borrow()
            .diagnostics
            .first_text_seconds
            .is_none());

        if let Some(terminal) = terminal {
            events.send(terminal).await.unwrap();
        }
        drop(events);
        cleanup.wait_until_entered().await;
        {
            let answer = coordinator.slices.answer.borrow();
            let displayed = answer.presentation.displayed().unwrap();
            assert_eq!(displayed.id(), first_id);
            assert_eq!(displayed.lifecycle, AnswerLifecycle::Failed);
            assert!(displayed.text.trim().is_empty());
            assert!(displayed.error.is_some());
            assert_eq!(answer.controls.retry, Some(AnswerRetry::Text(first_id)));
        }
        assert!(coordinator.retry_answer(first_id, None));
        assert!(!coordinator.retry_answer(first_id, None));
        assert!(requests.try_recv().is_err());
        cleanup.open();

        let (retry, _) = next_request(&mut requests).await;
        assert_ne!(first.diagnostic_request_id, retry.diagnostic_request_id);
        assert_eq!(first.selected_context, retry.selected_context);
        coordinator.stop().await;
    }
}

#[tokio::test]
async fn partial_answer_waits_for_explicit_retry_and_stop_is_generation_scoped() {
    let (provider, mut requests) = ControlledProvider::new();
    let cleanup = Gate::new();
    *provider.hold_cleanup.lock() = Some(cleanup.clone());
    let coordinator = session_fixture(
        MockCapture::new(false, false),
        Arc::new(MockScreen::default()),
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
    coordinator.answer_now("What does this diagram show?", false, false);
    let (first, events) = next_request(&mut requests).await;
    let first_id = GenerationId::from_uuid(first.diagnostic_request_id);
    assert!(first.image.is_none());
    assert_eq!(
        coordinator.slices.answer.borrow().controls.stop,
        Some(first_id)
    );
    events
        .send(Ok(LlmEvent::TextDelta("First visible fragment.".into())))
        .await
        .unwrap();
    events
        .send(Err(LlmError::Xai(XaiError::EarlyEof)))
        .await
        .unwrap();
    cleanup.wait_until_entered().await;
    {
        let answer = coordinator.slices.answer.borrow();
        let displayed = answer.presentation.displayed().unwrap();
        assert_eq!(displayed.text, "First visible fragment.");
        assert_eq!(displayed.lifecycle, AnswerLifecycle::Interrupted);
        assert_eq!(answer.controls.retry, Some(AnswerRetry::Text(first_id)));
    }
    assert!(requests.try_recv().is_err());

    // A newly enabled automatic screen route cannot change a text retry.
    coordinator.select_screen(screen("new-source"));
    coordinator.set_screen_mode(ScreenContextMode::Automatic);
    assert!(coordinator.retry_answer(first_id, None));
    assert!(!coordinator.retry_answer(first_id, None));
    assert!(requests.try_recv().is_err());
    cleanup.open();
    let (retry, events) = next_request(&mut requests).await;
    let retry_id = GenerationId::from_uuid(retry.diagnostic_request_id);
    assert_ne!(first_id, retry_id);
    assert_eq!(first.trusted_instructions, retry.trusted_instructions);
    assert_eq!(first.selected_context, retry.selected_context);
    assert!(retry.image.is_none());
    assert!(!coordinator.stop_answer(first_id));
    events
        .send(Ok(LlmEvent::TextDelta("Second visible fragment.".into())))
        .await
        .unwrap();
    eventually(|| {
        coordinator
            .slices
            .answer
            .borrow()
            .presentation
            .displayed()
            .is_some_and(|answer| answer.lifecycle == AnswerLifecycle::Streaming)
    })
    .await;
    assert!(coordinator.stop_answer(retry_id));
    let answer = coordinator.slices.answer.borrow().clone();
    let displayed = answer.presentation.displayed().unwrap();
    assert_eq!(displayed.text, "Second visible fragment.");
    assert_eq!(displayed.lifecycle, AnswerLifecycle::Cancelled);
    assert_eq!(answer.controls.retry, Some(AnswerRetry::Text(retry_id)));
    coordinator.stop().await;
    assert!(events.is_closed());
}

#[tokio::test]
async fn visual_retry_requires_a_new_committed_one_frame_consent() {
    let (provider, mut requests) = ControlledProvider::new();
    let native = Arc::new(MockScreen::default());
    let coordinator = session_fixture(
        MockCapture::new(false, false),
        native.clone(),
        provider.clone(),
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
    coordinator.select_screen(screen("first-source"));
    let used = coordinator.prepare_screen_consent(ScreenContextMode::Manual);
    assert!(coordinator.commit_screen_intent(used));
    coordinator.answer_now("Describe this diagram", true, false);
    let (first, events) = next_request(&mut requests).await;
    let generation = GenerationId::from_uuid(first.diagnostic_request_id);
    assert!(first.image.is_some());
    events
        .send(Err(LlmError::Xai(XaiError::EarlyEof)))
        .await
        .unwrap();
    eventually(|| {
        coordinator.slices.answer.borrow().controls.retry == Some(AnswerRetry::Screen(generation))
    })
    .await;
    assert!(coordinator.can_retry_answer_with_screen(generation));
    assert!(!coordinator.retry_answer(generation, None));
    assert!(!coordinator.retry_answer(generation, Some(used)));

    // A new protected preview revokes the previous frame and its derived answer.
    coordinator.select_screen(screen("fresh-source"));
    assert!(coordinator
        .slices
        .answer
        .borrow()
        .presentation
        .displayed()
        .is_none());
    let fresh = coordinator.prepare_screen_consent(ScreenContextMode::Manual);
    assert!(!coordinator.retry_answer(generation, Some(fresh)));
    assert!(requests.try_recv().is_err());
    assert!(coordinator.commit_screen_intent(fresh));
    assert!(coordinator.retry_answer(generation, Some(fresh)));
    assert!(!coordinator.retry_answer(generation, Some(fresh)));
    let (retried, events) = next_request(&mut requests).await;
    assert_ne!(retried.diagnostic_request_id, first.diagnostic_request_id);
    assert_eq!(retried.selected_context, first.selected_context);
    assert!(retried.image.is_some());
    assert_eq!(native.captures.load(Ordering::Relaxed), 2);
    assert_eq!(native.config.lock().1, screen("fresh-source"));

    let cleanup = Gate::new();
    *provider.hold_cleanup.lock() = Some(cleanup.clone());
    let retried_generation = GenerationId::from_uuid(retried.diagnostic_request_id);
    events
        .send(Err(LlmError::Xai(XaiError::EarlyEof)))
        .await
        .unwrap();
    cleanup.wait_until_entered().await;
    let queued = coordinator.prepare_screen_consent(ScreenContextMode::Manual);
    assert!(coordinator.commit_screen_intent(queued));
    assert!(coordinator.retry_answer(retried_generation, Some(queued)));
    // Reapproving the same selection changes only the consent revision.
    let replaced = coordinator.prepare_screen_consent(ScreenContextMode::Manual);
    assert!(coordinator.commit_screen_intent(replaced));
    cleanup.open();
    eventually(|| {
        matches!(
            coordinator.slices.answer.borrow().controls.retry,
            Some(AnswerRetry::Screen(next)) if next != retried_generation
        )
    })
    .await;
    assert!(requests.try_recv().is_err());
    assert_eq!(native.captures.load(Ordering::Relaxed), 2);
    coordinator.stop().await;
}

#[tokio::test]
async fn owned_visual_retry_preserves_the_question_and_rebinds_stop_to_the_fresh_review() {
    let (provider, mut requests) = ControlledProvider::new();
    let native = Arc::new(MockScreen::default());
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

    let first_review = VisualSnapshotId::new();
    coordinator.select_screen(screen("first-scope"));
    coordinator.set_screen_mode(ScreenContextMode::Manual);
    assert!(coordinator.answer_reviewed_screen_question("Describe this chart", first_review));
    let (first, events) = next_request(&mut requests).await;
    let failed = GenerationId::from_uuid(first.diagnostic_request_id);
    events
        .send(Err(LlmError::Xai(XaiError::EarlyEof)))
        .await
        .unwrap();
    eventually(|| coordinator.can_retry_answer_with_screen(failed)).await;
    assert!(first.image.is_some());

    // Closing or replacing the old source discards its derived answer,
    // while the child retains the exact retry intent for a fresh review.
    coordinator.select_screen(None);
    coordinator.select_screen(screen("fresh-scope"));
    let consent = coordinator.prepare_screen_consent(ScreenContextMode::Manual);
    let fresh_review = VisualSnapshotId::new();
    assert!(!coordinator.retry_reviewed_screen_answer(failed, consent, fresh_review));
    assert!(coordinator.commit_screen_intent(consent));
    assert!(!coordinator.retry_reviewed_screen_answer(GenerationId::new(), consent, fresh_review));
    assert!(!coordinator.retry_reviewed_screen_answer(failed, consent, first_review));
    assert!(!coordinator.retry_answer(failed, None));
    assert!(requests.try_recv().is_err());

    assert!(coordinator.retry_reviewed_screen_answer(failed, consent, fresh_review));
    assert!(!coordinator.retry_reviewed_screen_answer(failed, consent, fresh_review));
    let (retried, _events) = next_request(&mut requests).await;
    let generation = GenerationId::from_uuid(retried.diagnostic_request_id);
    assert_ne!(generation, failed);
    assert_eq!(retried.selected_context, first.selected_context);
    assert!(retried.image.is_some());
    assert_eq!(native.captures.load(Ordering::Relaxed), 2);
    let answer = coordinator.slices.answer.borrow().clone();
    let identity = answer.presentation.displayed().unwrap().identity;
    assert_eq!(answer.controls.stop, Some(generation));
    assert_eq!(identity.question_id.raw_value(), fresh_review.raw_value());
    assert!(!coordinator.stop_answer(failed));
    assert!(coordinator.stop_answer(generation));
    coordinator.stop().await;
}

#[tokio::test]
async fn active_meeting_keeps_its_preset_and_discards_notes_before_the_next_start() {
    let (provider, mut requests) = ControlledProvider::new();
    let coordinator = session_fixture(
        MockCapture::new(false, false),
        Arc::new(DisabledScreenCapture::default()),
        provider,
        silent_model(),
    );
    let mut settings = microphone_only();
    let preset = MeetingContextPreset::WorkMeeting;
    settings
        .save_meeting_preset(preset, "Initial meeting instructions.".into())
        .unwrap();
    settings
        .save_meeting_preset(
            MeetingContextPreset::Interview,
            "Other preset instructions.".into(),
        )
        .unwrap();
    settings.select_meeting_preset(preset).unwrap();
    coordinator.start(
        settings.clone(),
        "Notes for the first meeting.".into(),
        "Facts for the first meeting.".into(),
        false,
        false,
    );
    eventually(|| coordinator.phase() == SessionPhase::Running).await;
    settings
        .save_meeting_preset(preset, "Updated meeting instructions.".into())
        .unwrap();
    settings.ai.answer_language = "Russian".into();

    coordinator.answer_now("What is the next step?", false, false);
    let (initial, active_stream) = next_request(&mut requests).await;
    assert!(initial
        .selected_context
        .contains("Initial meeting instructions."));
    assert!(initial
        .selected_context
        .contains("Answer language: English"));
    assert!(initial
        .selected_context
        .contains("Notes for the first meeting."));
    assert!(initial
        .selected_context
        .contains("Facts for the first meeting."));
    assert!(!initial
        .selected_context
        .contains("Updated meeting instructions."));
    assert!(!initial
        .selected_context
        .contains("Other preset instructions."));
    coordinator.stop().await;
    assert!(active_stream.is_closed());

    coordinator.start(settings, String::new(), String::new(), false, false);
    eventually(|| coordinator.phase() == SessionPhase::Running).await;
    coordinator.answer_now("What is the next step?", false, false);
    let (next, active_stream) = next_request(&mut requests).await;
    assert!(next
        .selected_context
        .contains("Updated meeting instructions."));
    assert!(next.selected_context.contains("Answer language: Russian"));
    assert!(!next
        .selected_context
        .contains("Initial meeting instructions."));
    assert!(!next.selected_context.contains("Other preset instructions."));
    assert!(!next.selected_context.contains("for the first meeting."));
    coordinator.stop().await;
    assert!(active_stream.is_closed());
}

#[tokio::test]
async fn quick_actions_require_observed_conversation_and_use_distinct_trusted_directions() {
    let (provider, mut requests) = ControlledProvider::new();
    let slices = Arc::new(AppStateSlices::new());
    let screen_capture = Arc::new(MockScreen::default());
    let coordinator = SessionCoordinator::new(
        slices.clone(),
        MockCapture::new(false, false),
        screen_capture,
        Arc::new(SharedRequestBudget::default()),
        silent_model(),
        Arc::new(move |_, _, _| provider.clone()),
    );
    let mut prefs = microphone_only();
    prefs.audio.system_audio_enabled = true;
    prefs.audio.system_scope = SystemAudioScope::AllSystemAudio;
    prefs.ai.automatic_answers = false;
    prefs.ai.answer_language = "Russian".into();
    coordinator.start(
        prefs,
        "Do not include this private planning note in summaries.".into(),
        "Private fact outside the observed conversation.".into(),
        false,
        false,
    );
    eventually(|| {
        let status = slices.session_status.borrow();
        [AudioSource::LocalUser, AudioSource::SystemAudio]
            .iter()
            .all(|source| status.sources.get(source) == Some(&SourceStatus::Running))
    })
    .await;
    coordinator.quick_action(QuickAction::Summary);
    assert!(requests.try_recv().is_err());
    assert_eq!(
        slices.session_status.borrow().error.as_deref(),
        Some("There is not enough finalized conversation for this action yet."),
    );

    let source = AudioSource::LocalUser;
    let stream = coordinator.current_source_epoch(source);
    let mut segment = final_segment(
        source,
        stream,
        1,
        "We decided to review the dashboard first.",
    );
    segment.start_time = 0.0;
    segment.end_time = 0.000_001;
    coordinator.receive_event(
        TranscriptEvent::Insert(segment),
        source,
        coordinator.active_epoch(),
        stream,
    );
    let observed_question = "Which dashboard should we review first?";
    let source = AudioSource::SystemAudio;
    let stream = coordinator.current_source_epoch(source);
    let mut segment = final_segment(source, stream, 1, observed_question);
    segment.start_time = 0.000_001;
    segment.end_time = 0.000_002;
    coordinator.receive_event(
        TranscriptEvent::Insert(segment),
        source,
        coordinator.active_epoch(),
        stream,
    );
    eventually(|| {
        slices
            .transcript
            .borrow()
            .last_question
            .as_ref()
            .is_some_and(|question| question.text == observed_question)
    })
    .await;
    let selection = coordinator.prepare_screen_selection(screen("fixture"));
    assert!(coordinator.commit_screen_intent(selection));
    let mode = coordinator.prepare_screen_consent(ScreenContextMode::Automatic);
    assert!(coordinator.commit_screen_intent(mode));

    for (action, directions) in [
        (
            QuickAction::Hint,
            "Answer the current conversation question directly",
        ),
        (
            QuickAction::Say,
            "reply the user can say in the first person",
        ),
        (QuickAction::Clarify, "Suggest up to three short"),
        (
            QuickAction::Summary,
            "Decisions, Open questions, and Next steps",
        ),
    ] {
        coordinator.quick_action(action);
        let (request, events) = next_request(&mut requests).await;
        assert!(request.trusted_instructions.contains(directions));
        assert!(request
            .selected_context
            .contains("Answer language: Russian"));
        assert!(request.selected_context.contains("review the dashboard"));
        assert!(request.image.is_none());
        let expected_anchor = match action {
            QuickAction::Hint | QuickAction::Say => observed_question,
            QuickAction::Clarify => "Suggest questions I can ask to clarify.",
            QuickAction::Summary => "Summarize the selected meeting period.",
        };
        if action == QuickAction::Clarify {
            assert_eq!(
                request.selected_context.matches(observed_question).count(),
                1
            );
        }
        assert!(
            request
                .selected_context
                .ends_with(&format!("Current question:\n{expected_anchor}")),
            "{action:?} used the wrong request anchor"
        );
        if action == QuickAction::Summary {
            assert!(request.trusted_instructions.contains("00:00–"));
            assert!(!request.selected_context.contains("private planning note"));
            assert!(!request.selected_context.contains("Private fact"));
            assert!(slices.answer.borrow().completed_summary().is_none());
            events
                .send(Ok(LlmEvent::TextDelta("Решение по отчёту.".into())))
                .await
                .unwrap();
        }
        events.send(Ok(LlmEvent::Completed)).await.unwrap();
        if action == QuickAction::Summary {
            eventually(|| slices.answer.borrow().completed_summary().is_some()).await;
        }
    }
    let answer = slices.answer.borrow();
    let (period, text) = answer.completed_summary().expect("completed summary");
    assert!(period.label().starts_with("00:00–"));
    assert_eq!(text, "Решение по отчёту.");
    drop(answer);
    coordinator.pause_for_system_event().await;
    assert!(slices.answer.borrow().completed_summary().is_some());
    coordinator.pause_or_resume_if(true);
    assert!(slices.answer.borrow().completed_summary().is_some());
    coordinator.stop().await;
    assert!(slices.answer.borrow().completed_summary().is_none());
}

#[tokio::test]
async fn generation_coordinator_streams_and_respects_context_privacy_and_invalidation() {
    let slices = Arc::new(AppStateSlices::new());
    let conv = Arc::new(Mutex::new(ConversationEngine::default()));
    let epoch = SessionEpoch::new(1);
    let session_id = SessionId::new();
    conv.lock().begin(session_id, epoch, false);

    let seg = TranscriptSegment {
        id: SegmentId::new(),
        source: AudioSource::SystemAudio,
        stream_epoch: SourceEpoch::default(),
        sequence: 1,
        start_time: 1.0,
        end_time: 2.0,
        text: "Should we retry failed requests?".into(),
        confidence: None,
        finality: TranscriptFinality::Final,
        revision: 1,
    };
    let update = conv
        .lock()
        .apply(TranscriptEvent::Upsert(seg.clone()), epoch, 3.0);
    let q = update.new_question.expect("question");

    let provider = MockProvider::new(
        vec![
            LlmEvent::TextDelta("Retry with ".into()),
            LlmEvent::TextDelta("exponential backoff.".into()),
            LlmEvent::Completed,
        ],
        5,
    );

    let coord = GenerationCoordinator::new(
        Arc::clone(&conv),
        Arc::new(DisabledScreenCapture::default()),
        provider.clone(),
        Arc::new(SharedRequestBudget::default()),
        Arc::clone(&slices),
        epoch,
        session_id,
        0.0,
        AiPreferences::default(),
        None,
    );

    let mut selected = UserProfile::new("Selected");
    selected.role = "Systems engineer".into();
    coord.configure_context(
        Some(selected),
        "Focus on durability".into(),
        "No global locks".into(),
        AnswerStyle::Concise,
        "English".into(),
    );

    coord.request(q, true, false, false);

    for _ in 0..100 {
        let ans = slices.answer.borrow().clone();
        if ans
            .presentation
            .displayed()
            .is_some_and(|d| d.lifecycle == AnswerLifecycle::Completed)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let final_answer = slices.answer.borrow().clone();
    assert_eq!(
        final_answer.presentation.displayed().unwrap().text,
        "Retry with exponential backoff."
    );
    let sent = provider.requests.lock()[0].clone();
    assert!(sent.selected_context.contains("Systems engineer"));
    assert!(sent.selected_context.contains("Focus on durability"));
    assert!(!sent.selected_context.contains("UNSELECTED_PROFILE_SECRET"));

    // Context change must purge previous answer so deselected profile never lingers!
    coord.configure_context(
        None,
        String::new(),
        String::new(),
        AnswerStyle::Concise,
        "English".into(),
    );
    assert!(slices.answer.borrow().presentation.displayed().is_none());

    coord.stop().await;
    assert_eq!(coord.owned_task_count(), 0);
}

#[tokio::test]
async fn selected_context_correction_invalidates_active_generation() {
    let slices = Arc::new(AppStateSlices::new());
    let conv = Arc::new(Mutex::new(ConversationEngine::default()));
    let epoch = SessionEpoch::new(1);
    let session_id = SessionId::new();
    conv.lock().begin(session_id, epoch, false);

    let seg = TranscriptSegment {
        id: SegmentId::new(),
        source: AudioSource::SystemAudio,
        stream_epoch: SourceEpoch::default(),
        sequence: 1,
        start_time: 1.0,
        end_time: 2.0,
        text: "We should delete failed items.".into(),
        confidence: None,
        finality: TranscriptFinality::Final,
        revision: 1,
    };
    conv.lock()
        .apply(TranscriptEvent::Upsert(seg.clone()), epoch, 3.0);

    let provider = MockProvider::new(
        vec![
            LlmEvent::TextDelta("Deleting items ".into()),
            LlmEvent::TextDelta("is safe.".into()),
            LlmEvent::Completed,
        ],
        60,
    );

    let coord = GenerationCoordinator::new(
        Arc::clone(&conv),
        Arc::new(DisabledScreenCapture::default()),
        provider.clone(),
        Arc::new(SharedRequestBudget::default()),
        Arc::clone(&slices),
        epoch,
        session_id,
        0.0,
        AiPreferences::default(),
        None,
    );

    coord.request(
        QuestionState::manual("What did we decide?"),
        true,
        false,
        false,
    );
    eventually(|| !provider.requests.lock().is_empty()).await;

    // Material correction to the finalized segment invalidates the active context!
    let mut revised = seg;
    revised.revision = 2;
    revised.text = "We should NOT delete failed items.".into();
    let upd = conv
        .lock()
        .apply(TranscriptEvent::Revise(revised), epoch, 4.0);
    let invalidated_cid = upd
        .invalidated_context_id
        .expect("must invalidate active context");
    coord.context_invalidated(invalidated_cid);

    let ans = slices.answer.borrow().clone();
    assert!(ans.diagnostics.status.contains("corrected"));
    coord.stop().await;
}

#[tokio::test]
async fn speculation_buffers_until_confirmed_and_reuses_output() {
    let slices = Arc::new(AppStateSlices::new());
    let conv = Arc::new(Mutex::new(ConversationEngine::default()));
    let epoch = SessionEpoch::new(1);
    let session_id = SessionId::new();
    conv.lock().begin(session_id, epoch, false);

    let provider = MockProvider::new(
        vec![
            LlmEvent::TextDelta("Use an idempotency key.".into()),
            LlmEvent::Completed,
        ],
        5,
    );

    let ai = AiPreferences {
        experimental_speculation: true,
        ..AiPreferences::default()
    };

    let coord = GenerationCoordinator::new(
        Arc::clone(&conv),
        Arc::new(DisabledScreenCapture::default()),
        provider.clone(),
        Arc::new(SharedRequestBudget::default()),
        Arc::clone(&slices),
        epoch,
        session_id,
        0.0,
        ai,
        None,
    );

    let seg_id = SegmentId::new();
    let partial = TranscriptSegment {
        id: seg_id,
        source: AudioSource::SystemAudio,
        stream_epoch: SourceEpoch::default(),
        sequence: 1,
        start_time: 1.0,
        end_time: 2.0,
        text: "How would you make webhook delivery completely idempotent".into(),
        confidence: None,
        finality: TranscriptFinality::Partial,
        revision: 1,
    };
    let u1 = conv
        .lock()
        .apply(TranscriptEvent::Upsert(partial.clone()), epoch, 2.0);
    coord.observe_transcript(&u1, 2.0);
    let u2 = conv.lock().tick(2.4, Some(epoch));
    coord.observe_transcript(&u2, 2.4);

    eventually(|| coord.owned_task_count() == 0).await;
    // Before final confirmation, speculative text MUST NOT be visible in displayed answer!
    assert!(slices.answer.borrow().presentation.displayed().is_none());
    assert_eq!(coord.speculation_diagnostics().requests, 1);

    // Now finalize the same material text -> speculation confirms and displays immediately without a 2nd LLM call!
    let mut final_seg = partial;
    final_seg.revision = 2;
    final_seg.finality = TranscriptFinality::Final;
    let u3 = conv
        .lock()
        .apply(TranscriptEvent::Finalize(final_seg), epoch, 3.0);
    let q = u3.new_question.expect("final question");
    coord.request(q, false, false, false);

    assert_eq!(coord.speculation_diagnostics().reused, 1);
    assert_eq!(provider.requests.lock().len(), 1);
    assert_eq!(
        slices
            .answer
            .borrow()
            .presentation
            .displayed()
            .unwrap()
            .text,
        "Use an idempotency key."
    );
    coord.stop().await;
}

#[tokio::test]
async fn session_coordinator_independent_source_failure_and_narrow_slice_isolation() {
    let slices = Arc::new(AppStateSlices::new());
    let mut answer_rx = slices.subscribe_answer();
    let mut metrics_rx = slices.subscribe_source_metrics();
    let _ = answer_rx.borrow_and_update();
    let _ = metrics_rx.borrow_and_update();

    let capture = MockCapture::new(false, true); // Mic succeeds, System fails!
    let coordinator = SessionCoordinator::new(
        Arc::clone(&slices),
        capture,
        Arc::new(DisabledScreenCapture::default()),
        Arc::new(SharedRequestBudget::default()),
        Arc::new(|_, _, _| {
            Box::pin(async { Ok(Arc::new(SilentTranscriber) as Arc<dyn SpeechTranscribing>) })
        }),
        Arc::new(|_, _, _| MockProvider::new(vec![LlmEvent::Completed], 0)),
    );

    let mut prefs = AppPreferences::default();
    prefs.audio.system_scope = SystemAudioScope::AllSystemAudio;
    coordinator.start(prefs, String::new(), String::new(), true, false);

    for _ in 0..100 {
        if coordinator.phase() == SessionPhase::Running {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(coordinator.phase(), SessionPhase::Running);

    // Wait for a 100ms metrics monitor tick -> SourceMetricsSlice MUST change,
    // while AnswerSlice MUST NOT be notified!
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        metrics_rx.has_changed().unwrap(),
        "metrics slice should receive monitor tick"
    );
    assert!(
        !answer_rx.has_changed().unwrap(),
        "metrics ticks must NEVER invalidate AnswerSlice!"
    );

    coordinator.stop().await;
    assert_eq!(coordinator.phase(), SessionPhase::Idle);
    assert_eq!(coordinator.owned_task_count(), 0);
}

struct StreamingFixture {
    opened: Semaphore,
    closed: Semaphore,
}

impl StreamingSpeechTranscribing for StreamingFixture {
    fn open(
        &self,
        _source: StreamingSpeechSource,
        io: StreamingSpeechIo,
    ) -> SpeechStreamFuture<'_> {
        Box::pin(async move {
            struct NotifyOnDrop<'a>(&'a Semaphore);
            impl Drop for NotifyOnDrop<'_> {
                fn drop(&mut self) {
                    self.0.add_permits(1);
                }
            }
            let _io = io;
            let _notify_closed = NotifyOnDrop(&self.closed);
            self.opened.add_permits(1);
            std::future::pending().await
        })
    }
}

#[tokio::test]
async fn cloud_speech_grant_matches_sources_and_revocation_closes_transport_without_fallback() {
    let capture = MockCapture::new(false, false);
    let coordinator = SessionCoordinator::new(
        Arc::new(AppStateSlices::new()),
        capture.clone(),
        Arc::new(DisabledScreenCapture::default()),
        Arc::new(SharedRequestBudget::default()),
        Arc::new(|_, _, _| panic!("cloud speech must not fall back to a local model")),
        Arc::new(|_, _, _| MockProvider::new(vec![LlmEvent::Completed], 0)),
    );
    let recognizer = Arc::new(StreamingFixture {
        opened: Semaphore::new(0),
        closed: Semaphore::new(0),
    });
    let recipient = CloudSpeechRecipient {
        provider: "Synthetic speech fixture".into(),
        region: "Test".into(),
        endpoint: "wss://example.invalid/listen".into(),
        model_id: "fixture-model".into(),
    };
    let mut prefs = AppPreferences::default();
    prefs.audio.microphone_device_uid = Some("approved-mic".into());
    prefs.audio.system_audio_enabled = false;
    let mut changed = prefs.clone();
    changed.audio.microphone_device_uid = Some("different-mic".into());
    changed.audio.system_audio_enabled = true;
    changed.audio.system_scope = SystemAudioScope::AllSystemAudio;
    let unmodified_grant = || {
        CloudSpeechRoute::new(recipient.clone(), recognizer.clone()).confirm(prefs.audio.clone())
    };

    assert!(!coordinator.start_with_cloud_speech(
        changed.clone(),
        String::new(),
        String::new(),
        true,
        false,
        unmodified_grant(),
    ));
    assert_eq!(coordinator.phase(), SessionPhase::Idle);
    assert!(capture.mic_starts.lock().is_empty());

    assert!(coordinator.start_with_cloud_speech(
        prefs.clone(),
        String::new(),
        String::new(),
        true,
        false,
        unmodified_grant(),
    ));
    tokio::time::timeout(Duration::from_secs(1), recognizer.opened.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    assert_eq!(coordinator.cloud_speech_recipient(), Some(recipient));
    coordinator.update_source_settings(&changed.audio);
    coordinator.toggle_source(AudioSource::SystemAudio);
    assert!(capture.sys_starts.lock().is_empty());

    let ingress = capture.mic_ingress.lock().clone().unwrap();
    assert!(coordinator.revoke_cloud_speech());
    assert!(!ingress.is_accepting());
    assert_eq!(coordinator.cloud_speech_recipient(), None);
    tokio::time::timeout(Duration::from_secs(1), recognizer.closed.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    coordinator.pause_or_resume();
    assert_eq!(coordinator.phase(), SessionPhase::Paused);
    coordinator.stop().await;
    assert_eq!(
        capture.mic_starts.lock().as_slice(),
        &[Some("approved-mic".into())]
    );
    assert!(capture.sys_starts.lock().is_empty());
}

#[tokio::test]
async fn cloud_speech_revocation_acknowledges_both_sources_after_they_stop() {
    let capture = MockCapture::new(false, false);
    let coordinator = SessionCoordinator::new(
        Arc::new(AppStateSlices::new()),
        capture.clone(),
        Arc::new(DisabledScreenCapture::default()),
        Arc::new(SharedRequestBudget::default()),
        Arc::new(|_, _, _| panic!("cloud speech must not fall back to a local model")),
        Arc::new(|_, _, _| MockProvider::new(vec![LlmEvent::Completed], 0)),
    );
    let recognizer = Arc::new(StreamingFixture {
        opened: Semaphore::new(0),
        closed: Semaphore::new(0),
    });
    let mut prefs = AppPreferences::default();
    prefs.audio.application_bundle_id = Some("fixture-meeting".into());
    let grant = CloudSpeechRoute::new(
        CloudSpeechRecipient {
            provider: "Synthetic speech fixture".into(),
            region: "Test".into(),
            endpoint: "wss://example.invalid/listen".into(),
            model_id: "fixture-model".into(),
        },
        recognizer.clone(),
    )
    .confirm(prefs.audio.clone());
    let mut status = coordinator.slices.subscribe_session_status();
    assert!(coordinator.start_with_cloud_speech(
        prefs,
        String::new(),
        String::new(),
        true,
        false,
        grant,
    ));
    let timeout = Duration::from_secs(3);
    tokio::time::timeout(timeout, recognizer.opened.acquire_many(2))
        .await
        .unwrap()
        .unwrap()
        .forget();

    let mic_stop = Gate::new();
    let sys_stop = Gate::new();
    *capture.hold_mic_stop.lock() = Some(mic_stop.clone());
    *capture.hold_sys_stop.lock() = Some(sys_stop.clone());
    assert!(coordinator.revoke_cloud_speech());
    tokio::join!(mic_stop.wait_until_entered(), sys_stop.wait_until_entered());
    tokio::time::timeout(timeout, recognizer.closed.acquire_many(2))
        .await
        .unwrap()
        .unwrap()
        .forget();
    assert_eq!(status.borrow().phase, SessionPhase::Paused);
    assert!(!status.borrow().cloud_speech_revoked);

    mic_stop.open();
    {
        let state = tokio::time::timeout(
            timeout,
            status.wait_for(|status| {
                status.cloud_speech_revoked || capture.mic_ingress.lock().is_none()
            }),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(!state.cloud_speech_revoked);
    }
    assert!(capture.sys_ingress.lock().is_some());
    sys_stop.open();
    tokio::time::timeout(
        timeout,
        status.wait_for(|status| status.cloud_speech_revoked),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(capture.mic_ingress.lock().is_none());
    assert!(capture.sys_ingress.lock().is_none());

    coordinator.pause_or_resume();
    assert_eq!(status.borrow().phase, SessionPhase::Paused);
    assert!(status.borrow().cloud_speech_revoked);
    coordinator.stop().await;
    assert!(!status.borrow().cloud_speech_revoked);
}

#[tokio::test]
async fn cloud_speech_audio_admission_blocks_start_and_resume_after_signal() {
    let capture = MockCapture::new(false, false);
    let coordinator = SessionCoordinator::new(
        Arc::new(AppStateSlices::new()),
        capture.clone(),
        Arc::new(DisabledScreenCapture::default()),
        Arc::new(SharedRequestBudget::default()),
        Arc::new(|_, _, _| panic!("cloud speech must not fall back to a local model")),
        Arc::new(|_, _, _| MockProvider::new(vec![LlmEvent::Completed], 0)),
    );
    let recognizer = Arc::new(StreamingFixture {
        opened: Semaphore::new(0),
        closed: Semaphore::new(0),
    });
    let mut prefs = AppPreferences::default();
    prefs.audio.application_bundle_id = Some("fixture-meeting".into());
    let recipient = CloudSpeechRecipient {
        provider: "Synthetic speech fixture".into(),
        region: "Test".into(),
        endpoint: "wss://example.invalid/listen".into(),
        model_id: "fixture-model".into(),
    };
    let start = |revoked: Arc<AtomicBool>| {
        let grant = CloudSpeechRoute::new(recipient.clone(), recognizer.clone())
            .require_audio_admission(Arc::new(move || !revoked.load(Ordering::Acquire)))
            .confirm(prefs.audio.clone());
        coordinator.start_with_cloud_speech(
            prefs.clone(),
            String::new(),
            String::new(),
            true,
            false,
            grant,
        )
    };

    assert!(!start(Arc::new(AtomicBool::new(true))));
    assert_eq!(coordinator.phase(), SessionPhase::Idle);
    assert!(capture.mic_starts.lock().is_empty());
    assert!(capture.sys_starts.lock().is_empty());
    assert_eq!(recognizer.opened.available_permits(), 0);

    let revoked = Arc::new(AtomicBool::new(false));
    assert!(start(revoked.clone()));
    let timeout = Duration::from_secs(3);
    tokio::time::timeout(timeout, recognizer.opened.acquire_many(2))
        .await
        .unwrap()
        .unwrap()
        .forget();
    coordinator.pause_or_resume_if(false);
    tokio::time::timeout(timeout, recognizer.closed.acquire_many(2))
        .await
        .unwrap()
        .unwrap()
        .forget();
    let mut status = coordinator.slices.subscribe_session_status();
    tokio::time::timeout(
        timeout,
        status.wait_for(|status| {
            status.phase == SessionPhase::Paused
                && capture.mic_ingress.lock().is_none()
                && capture.sys_ingress.lock().is_none()
        }),
    )
    .await
    .unwrap()
    .unwrap();

    revoked.store(true, Ordering::Release);
    coordinator.pause_or_resume_if(true);
    assert_eq!(coordinator.phase(), SessionPhase::Paused);
    assert_eq!(coordinator.cloud_speech_recipient(), Some(recipient));
    assert!(!status.borrow().cloud_speech_revoked);
    coordinator.stop().await;
    assert_eq!(capture.mic_starts.lock().len(), 1);
    assert_eq!(capture.sys_starts.lock().len(), 1);
    assert_eq!(recognizer.opened.available_permits(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn supersession_keeps_latest_manual_intent_and_waits_for_provider_cleanup() {
    let (provider, mut requests) = ControlledProvider::new();
    let cleanup = Gate::new();
    *provider.hold_cleanup.lock() = Some(Arc::clone(&cleanup));
    let (coordinator, slices, _) = generation_fixture(provider, Arc::new(MockScreen::default()));
    coordinator.request(QuestionState::manual("First request"), true, false, false);
    let (_, first_events) = next_request(&mut requests).await;
    coordinator.request(QuestionState::manual("Middle request"), true, false, false);
    cleanup.wait_until_entered().await;

    coordinator.request(
        QuestionState::manual("Latest manual request"),
        true,
        false,
        true,
    );
    coordinator.request(
        QuestionState::manual("Automatic queue update"),
        false,
        false,
        false,
    );
    assert!(requests.try_recv().is_err());
    assert!(first_events
        .send(Ok(LlmEvent::TextDelta("retired output".into())))
        .await
        .is_err());
    assert_eq!(coordinator.owned_task_count(), 1);
    cleanup.open();

    let (latest, events) = next_request(&mut requests).await;
    assert!(latest.selected_context.contains("Latest manual request"));
    assert!(latest.detailed);
    events
        .send(Ok(LlmEvent::TextDelta("Current answer".into())))
        .await
        .unwrap();
    let usage = LlmUsage {
        input_tokens: Some(12),
        ..LlmUsage::default()
    };
    events.send(Ok(LlmEvent::Usage(usage))).await.unwrap();
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| coordinator.owned_task_count() == 0).await;
    let slice = slices.answer.borrow().clone();
    let answer = slice.presentation.displayed().unwrap();
    assert_eq!(answer.text, "Current answer");
    assert_eq!(answer.usage, None);
    assert_eq!(slice.diagnostics.usage, Some(usage));
    assert!(requests.try_recv().is_err());
    coordinator.stop().await;
}

#[tokio::test]
async fn manual_stream_finishes_before_latest_automatic_question() {
    let (provider, mut requests) = ControlledProvider::new();
    let (coordinator, _, _) = generation_fixture(provider, Arc::new(MockScreen::default()));
    coordinator.request(QuestionState::manual("Manual question"), true, false, false);
    let (_, manual) = next_request(&mut requests).await;
    coordinator.request(
        QuestionState::manual("Older automatic question"),
        false,
        false,
        false,
    );
    coordinator.request(
        QuestionState::manual("Latest automatic question"),
        false,
        false,
        false,
    );
    assert!(coordinator.has_pending_intent());
    assert!(!manual.is_closed());
    assert!(requests.try_recv().is_err());
    manual.send(Ok(LlmEvent::Completed)).await.unwrap();
    let (request, automatic) = next_request(&mut requests).await;
    assert!(request
        .selected_context
        .contains("Latest automatic question"));
    automatic.send(Ok(LlmEvent::Completed)).await.unwrap();
    coordinator.stop().await;
}

#[tokio::test]
async fn changed_speculative_prefix_is_discarded_without_retrying_same_turn() {
    let (provider, mut requests) = ControlledProvider::new();
    let slices = Arc::new(AppStateSlices::new());
    let conversation = Arc::new(Mutex::new(ConversationEngine::default()));
    let epoch = SessionEpoch::new(1);
    let session = SessionId::new();
    conversation.lock().begin(session, epoch, false);
    let options = AiPreferences {
        experimental_speculation: true,
        ..AiPreferences::default()
    };
    let coordinator = GenerationCoordinator::new(
        Arc::clone(&conversation),
        Arc::new(MockScreen::default()),
        provider,
        Arc::new(SharedRequestBudget::default()),
        Arc::clone(&slices),
        epoch,
        session,
        0.0,
        options,
        None,
    );
    let mut partial = final_segment(
        AudioSource::SystemAudio,
        SourceEpoch::default(),
        1,
        "How should we preserve durable request ordering",
    );
    partial.finality = TranscriptFinality::Partial;
    let update = conversation
        .lock()
        .apply(TranscriptEvent::Upsert(partial.clone()), epoch, 1.1);
    coordinator.observe_transcript(&update, 1.1);
    coordinator.observe_transcript(&update, 1.5);
    let (_, speculative) = next_request(&mut requests).await;
    speculative
        .send(Ok(LlmEvent::TextDelta("Unconfirmed output".into())))
        .await
        .unwrap();

    partial.revision = 2;
    partial.text = "How should we avoid preserving request ordering".into();
    let changed = conversation
        .lock()
        .apply(TranscriptEvent::Upsert(partial), epoch, 1.6);
    coordinator.observe_transcript(&changed, 1.6);
    eventually(|| coordinator.owned_task_count() == 0).await;
    coordinator.observe_transcript(&changed, 1.7);
    coordinator.observe_transcript(&changed, 2.1);
    assert!(requests.try_recv().is_err());
    assert!(slices.answer.borrow().presentation.displayed().is_none());
    assert_eq!(coordinator.speculation_diagnostics().discarded, 1);
    coordinator.stop().await;
    coordinator.observe_transcript(&changed, 2.2);
    assert_eq!(coordinator.owned_task_count(), 0);
}

#[tokio::test]
async fn manual_only_route_never_opens_background_requests_and_still_compacts_locally() {
    let (provider, requests) = ControlledProvider::new();
    let conversation = Arc::new(Mutex::new(ConversationEngine::default()));
    let epoch = SessionEpoch::new(1);
    let session = SessionId::new();
    conversation.lock().begin(session, epoch, false);
    let coordinator = GenerationCoordinator::new(
        Arc::clone(&conversation),
        Arc::new(MockScreen::default()),
        provider,
        Arc::new(SharedRequestBudget::default()),
        Arc::new(AppStateSlices::new()),
        epoch,
        session,
        0.0,
        AiPreferences {
            automatic_answers: false,
            experimental_speculation: true,
            ..AiPreferences::default()
        },
        None,
    );
    seed_summary(&conversation);
    let mut partial = final_segment(
        AudioSource::SystemAudio,
        SourceEpoch::default(),
        5,
        "How should we preserve durable request ordering",
    );
    partial.finality = TranscriptFinality::Partial;
    let update = conversation
        .lock()
        .apply(TranscriptEvent::Insert(partial), epoch, 5.1);
    coordinator.observe_transcript(&update, 5.1);
    coordinator.observe_transcript(&update, 5.5);
    coordinator.compact_if_needed(310.0);
    eventually(|| coordinator.owned_task_count() == 0 || !requests.is_empty()).await;
    assert!(requests.is_empty());
    assert_eq!(coordinator.speculation_diagnostics().requests, 0);
    let fresh = final_segment(
        AudioSource::SystemAudio,
        SourceEpoch::default(),
        650,
        "Later in the meeting",
    );
    conversation
        .lock()
        .apply(TranscriptEvent::Insert(fresh), epoch, 651.0);
    assert!(conversation
        .lock()
        .rolling_summary()
        .is_some_and(|summary| summary.is_extractive_fallback));
    coordinator.stop().await;
}

#[tokio::test]
async fn small_model_budget_keeps_the_question_and_bounds_background_summaries() {
    struct SmallModel(Arc<ControlledProvider>);
    impl LlmProviding for SmallModel {
        fn input_token_limit(&self, detailed: bool) -> usize {
            if detailed {
                1_700
            } else {
                3_500
            }
        }

        fn stream(
            &self,
            request: LlmRequest,
        ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
            self.0.stream(request)
        }

        fn cancel_all(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            self.0.cancel_all()
        }
    }
    let (provider, mut requests) = ControlledProvider::new();
    let (coordinator, slices, conversation) = generation_fixture(
        Arc::new(SmallModel(provider)),
        Arc::new(MockScreen::default()),
    );
    for sequence in 1..=10 {
        let segment = final_segment(
            if sequence % 2 == 0 {
                AudioSource::SystemAudio
            } else {
                AudioSource::LocalUser
            },
            SourceEpoch::default(),
            sequence,
            &format!("Decision {sequence}: {}", "notes ".repeat(100)),
        );
        conversation.lock().apply(
            TranscriptEvent::Insert(segment),
            SessionEpoch::new(1),
            sequence as f64 + 0.5,
        );
    }
    coordinator.request(
        QuestionState::manual("What did we decide?"),
        true,
        false,
        false,
    );
    let (request, events) = next_request(&mut requests).await;
    assert!(request.estimated_input_tokens <= 3_500);
    assert!(request.selected_context.contains("What did we decide?"));
    assert!(request.selected_context.contains("Decision"));
    events
        .send(Ok(LlmEvent::TextDelta("We agreed to wait.".into())))
        .await
        .unwrap();
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert!(!slices.answer.borrow().can_detail());
    coordinator.compact_if_needed(310.0);
    let (summary, _) = next_request(&mut requests).await;
    assert!(summary.estimated_input_tokens <= 3_500);
    assert!(summary.selected_context.contains("Decision 1:"));
    assert!(!summary.selected_context.contains("Decision 10:"));
    coordinator.stop().await;
}

#[tokio::test]
async fn withdrawn_transcript_never_opens_a_queued_background_summary_request() {
    let (provider, requests) = ControlledProvider::new();
    let (coordinator, _, conversation) =
        generation_fixture(provider, Arc::new(MockScreen::default()));
    seed_summary(&conversation);
    coordinator.compact_if_needed(310.0);
    // Revoke the selected statement before the spawned task first runs.
    {
        let mut engine = conversation.lock();
        let first = engine.current_update().segments[0].clone();
        engine.apply(
            TranscriptEvent::Retract {
                id: first.id,
                source: first.source,
                stream_epoch: first.stream_epoch,
                revision: first.revision + 1,
                sequence: Some(first.sequence),
            },
            SessionEpoch::new(1),
            311.0,
        );
    }
    eventually(|| coordinator.owned_task_count() == 0 || !requests.is_empty()).await;
    assert!(requests.is_empty());
    coordinator.stop().await;
}

#[tokio::test]
async fn foreground_cancels_background_summary_and_waits_for_same_provider_owner() {
    let (provider, mut requests) = ControlledProvider::new();
    let cleanup = Gate::new();
    *provider.hold_cleanup.lock() = Some(Arc::clone(&cleanup));
    let (coordinator, _, conversation) =
        generation_fixture(provider, Arc::new(MockScreen::default()));
    seed_summary(&conversation);
    coordinator.compact_if_needed(310.0);
    let (summary, summary_events) = next_request(&mut requests).await;
    assert!(summary.trusted_instructions.starts_with("Summarize"));

    coordinator.request(
        QuestionState::manual("Explain our queue"),
        true,
        false,
        false,
    );
    cleanup.wait_until_entered().await;
    assert!(requests.try_recv().is_err());
    assert!(summary_events.is_closed());
    cleanup.open();

    let (foreground, foreground_events) = next_request(&mut requests).await;
    assert!(foreground.selected_context.contains("Explain our queue"));
    foreground_events
        .send(Ok(LlmEvent::Completed))
        .await
        .unwrap();
    eventually(|| coordinator.owned_task_count() == 0).await;
    for now in 311..=350 {
        coordinator.compact_if_needed(f64::from(now));
    }
    assert!(requests.try_recv().is_err());
    coordinator.stop().await;
}

#[tokio::test]
async fn cancelled_summary_cannot_commit_after_its_provider_cleanup() {
    let (provider, mut requests) = ControlledProvider::new();
    let cleanup = Gate::new();
    *provider.hold_cleanup.lock() = Some(Arc::clone(&cleanup));
    let (coordinator, _, conversation) =
        generation_fixture(provider, Arc::new(MockScreen::default()));
    seed_summary(&conversation);
    coordinator.compact_if_needed(310.0);
    let (_, summary_events) = next_request(&mut requests).await;
    summary_events
        .send(Ok(LlmEvent::TextDelta("Cancelled provider summary".into())))
        .await
        .unwrap();
    summary_events.send(Ok(LlmEvent::Completed)).await.unwrap();
    cleanup.wait_until_entered().await;

    coordinator.request(
        QuestionState::manual("Ask about the queue"),
        true,
        false,
        false,
    );
    assert!(coordinator.has_pending_intent());
    coordinator.cancel_foreground();
    assert!(!coordinator.has_pending_intent());
    cleanup.open();

    eventually(|| coordinator.owned_task_count() == 0).await;
    assert!(conversation
        .lock()
        .rolling_summary()
        .is_some_and(|summary| summary.is_extractive_fallback));
    assert!(requests.try_recv().is_err());
    coordinator.stop().await;
}

#[tokio::test]
async fn changing_screen_selection_fences_capture_before_the_new_native_commit() {
    let (provider, mut requests) = ControlledProvider::new();
    let native = Arc::new(MockScreen::default());
    let capture = Gate::new();
    *native.held_capture.lock() = Some(Arc::clone(&capture));
    let (coordinator, _, _) = generation_fixture(provider, native.clone());
    coordinator.prepare_screen_selection(screen("old"));
    let old = coordinator.prepare_screen_mode(ScreenContextMode::Manual);
    assert!(coordinator.commit_screen_configuration(old));
    coordinator.request(
        QuestionState::manual("Describe the selected screen"),
        true,
        true,
        false,
    );
    capture.wait_until_entered().await;

    let current = coordinator.prepare_screen_selection(screen("current"));
    assert!(!coordinator.commit_screen_configuration(old));
    assert_eq!(native.config.lock().1, screen("old"));
    capture.open();
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert!(requests.try_recv().is_err());

    assert!(coordinator.commit_screen_configuration(current));
    assert_eq!(native.config.lock().0, ScreenContextMode::Off);
    grant_screen(&coordinator, ScreenContextMode::Manual);
    coordinator.request(
        QuestionState::manual("Describe the current selection"),
        true,
        true,
        false,
    );
    let (request, events) = next_request(&mut requests).await;
    assert!(request.image.is_some());
    assert_eq!(native.config.lock().1, screen("current"));
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    coordinator.stop().await;
}

#[tokio::test]
async fn manual_screen_confirmation_is_committed_and_consumed_once() {
    let (provider, mut requests) = ControlledProvider::new();
    let native = Arc::new(MockScreen::default());
    let (coordinator, slices, _) = generation_fixture(provider, native.clone());
    coordinator.prepare_screen_selection(screen("fixture"));
    let consent = coordinator.prepare_screen_mode(ScreenContextMode::Manual);
    coordinator.request(QuestionState::manual("Before approval"), true, true, false);
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert!(requests.try_recv().is_err());
    assert_eq!(native.captures.load(Ordering::Relaxed), 0);

    assert!(coordinator.commit_screen_configuration(consent));
    coordinator.request(
        QuestionState::manual("Approved question"),
        true,
        true,
        false,
    );
    let (first, events) = next_request(&mut requests).await;
    assert!(first.image.is_some());
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| coordinator.owned_task_count() == 0).await;

    // Replaying an acknowledged consent revision cannot issue a second grant.
    assert!(coordinator.commit_screen_configuration(consent));
    coordinator.request(QuestionState::manual("Second question"), true, true, false);
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert!(requests.try_recv().is_err());
    assert_eq!(native.captures.load(Ordering::Relaxed), 1);
    assert!(slices
        .answer
        .borrow()
        .presentation
        .displayed()
        .is_some_and(|answer| answer.lifecycle == AnswerLifecycle::Failed));

    grant_screen(&coordinator, ScreenContextMode::Manual);
    coordinator.request(QuestionState::manual("New approval"), true, true, false);
    let (second, events) = next_request(&mut requests).await;
    assert!(second.image.is_some());
    assert_eq!(native.captures.load(Ordering::Relaxed), 2);
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    coordinator.stop().await;
}

#[tokio::test]
async fn owned_capture_receives_the_generation_and_transfers_its_specific_upload_lease() {
    let (provider, mut requests) = ControlledProvider::new();
    let native = Arc::new(OwnedMockScreen::default());
    let (coordinator, slices, _) = generation_fixture(provider, native.clone());
    coordinator.prepare_screen_selection(screen("window"));
    let consent_revision = coordinator.prepare_screen_mode(ScreenContextMode::Automatic);

    coordinator.request(
        QuestionState::manual("Explain the screen"),
        true,
        false,
        false,
    );
    let (before_consent, events) = next_request(&mut requests).await;
    assert!(before_consent.image.is_none());
    assert_eq!(native.direct.captures.load(Ordering::Relaxed), 0);
    assert!(native.request.lock().is_none());
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| coordinator.owned_task_count() == 0).await;

    assert!(coordinator.commit_screen_configuration(consent_revision));
    coordinator.request(
        QuestionState::manual("Explain the screen"),
        true,
        false,
        false,
    );
    let (mut after_consent, events) = next_request(&mut requests).await;
    let identity = slices
        .answer
        .borrow()
        .presentation
        .displayed()
        .unwrap()
        .identity;
    assert_eq!(
        identity.generation_id.raw_value(),
        after_consent.diagnostic_request_id
    );
    assert_eq!(
        *native.request.lock(),
        Some(ScreenCaptureRequest {
            identity,
            manual: true,
            mode: ScreenContextMode::Automatic,
            consent_revision,
        }),
    );
    let upload_lease = native.upload_lease.lock().clone().unwrap();
    assert!(upload_lease.upgrade().is_some());
    drop(after_consent.image.take().unwrap());
    assert!(upload_lease.upgrade().is_none());
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    coordinator.stop().await;
}

#[tokio::test]
async fn changing_the_crop_requires_new_automatic_consent_and_purges_pinned_frames() {
    let (provider, mut requests) = ControlledProvider::new();
    let native = Arc::new(MockScreen::default());
    let (coordinator, slices, _) = generation_fixture(provider, native.clone());
    coordinator.prepare_screen_selection(screen("display"));
    grant_screen(&coordinator, ScreenContextMode::Automatic);
    coordinator.request(
        QuestionState::manual("Explain the screen"),
        true,
        false,
        false,
    );
    let (visual, events) = next_request(&mut requests).await;
    assert!(visual.image.is_some());
    events
        .send(Ok(LlmEvent::TextDelta("Private screen detail".into())))
        .await
        .unwrap();
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| coordinator.owned_task_count() == 0).await;
    coordinator.pin();

    let crop = coordinator.prepare_screen_selection(Some(ScreenSelection {
        source_id: "display".into(),
        display_crop: Some([0, 0, 100, 100]),
    }));
    assert!(slices.answer.borrow().presentation.displayed().is_none());
    assert!(!slices.answer.borrow().presentation.is_pinned());
    assert!(coordinator.commit_screen_configuration(crop));
    coordinator.request(
        QuestionState::manual("Describe the screen"),
        true,
        false,
        false,
    );
    let (text, events) = next_request(&mut requests).await;
    assert!(text.image.is_none());
    assert_eq!(native.captures.load(Ordering::Relaxed), 1);
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    coordinator.stop().await;
}

#[tokio::test]
async fn native_screen_loss_removes_streamed_visual_text_and_revokes_automatic_capture() {
    let (provider, mut requests) = ControlledProvider::new();
    let native = Arc::new(MockScreen::default());
    let (coordinator, slices, _) = generation_fixture(provider, native.clone());
    coordinator.prepare_screen_selection(screen("window"));
    grant_screen(&coordinator, ScreenContextMode::Automatic);
    coordinator.request(
        QuestionState::manual("Explain the screen"),
        true,
        false,
        false,
    );
    let (visual, events) = next_request(&mut requests).await;
    assert!(visual.image.is_some());
    events
        .send(Ok(LlmEvent::TextDelta("Private material".into())))
        .await
        .unwrap();
    eventually(|| {
        slices
            .answer
            .borrow()
            .presentation
            .displayed()
            .is_some_and(|answer| answer.text == "Private material")
    })
    .await;

    native.clear();
    drop(events);
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert!(slices.answer.borrow().presentation.displayed().is_none());
    coordinator.request(
        QuestionState::manual("Describe the screen"),
        true,
        false,
        false,
    );
    let (text, events) = next_request(&mut requests).await;
    assert!(text.image.is_none());
    assert_eq!(native.captures.load(Ordering::Relaxed), 1);
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    coordinator.stop().await;
}

fn seed_summary(conversation: &Mutex<ConversationEngine>) {
    let mut conversation = conversation.lock();
    for sequence in 1..=4 {
        let segment = final_segment(
            AudioSource::SystemAudio,
            SourceEpoch::default(),
            sequence,
            "The durable queue preserves order.",
        );
        conversation.apply(TranscriptEvent::Upsert(segment), SessionEpoch::new(1), 10.0);
    }
}

#[tokio::test]
async fn clear_releases_provider_and_offline_summary_falls_back_without_retrying() {
    let (provider, mut requests) = ControlledProvider::new();
    let (coordinator, slices, conversation) =
        generation_fixture(provider, Arc::new(MockScreen::default()));
    seed_summary(&conversation);
    coordinator.request(
        QuestionState::manual("Ask about the queue"),
        true,
        false,
        false,
    );
    let (_, events) = next_request(&mut requests).await;
    coordinator.clear();
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert!(slices.answer.borrow().presentation.displayed().is_none());
    assert!(events.is_closed());

    coordinator.compact_if_needed(310.0);
    let (summary, events) = next_request(&mut requests).await;
    assert!(summary.trusted_instructions.starts_with("Summarize"));
    events
        .send(Err(LlmError::Xai(XaiError::Offline)))
        .await
        .unwrap();
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert!(conversation
        .lock()
        .rolling_summary()
        .is_some_and(|summary| summary.is_extractive_fallback));
    for now in 311..=350 {
        coordinator.compact_if_needed(f64::from(now));
    }
    assert!(requests.try_recv().is_err());
    coordinator.stop().await;
}

#[tokio::test]
async fn deselection_during_capture_keeps_profile_and_derived_history_out_of_later_requests() {
    let (provider, mut requests) = ControlledProvider::new();
    let native = Arc::new(MockScreen::default());
    let capture = Gate::new();
    *native.held_capture.lock() = Some(Arc::clone(&capture));
    let (coordinator, _, conversation) = generation_fixture(provider, native);
    let mut selected = UserProfile::new("Synthetic profile");
    selected.role = "PRIVATE-PROFILE-CANARY".into();
    coordinator.configure_context(
        Some(selected),
        String::new(),
        String::new(),
        AnswerStyle::Concise,
        "English".into(),
    );
    conversation.lock().record_suggestion(
        QuestionState::manual("What did my profile say?"),
        "DERIVED-PROFILE-CANARY",
        SessionEpoch::new(1),
    );
    conversation.lock().apply(
        TranscriptEvent::Upsert(final_segment(
            AudioSource::SystemAudio,
            SourceEpoch::default(),
            1,
            "The test queue contains twenty items.",
        )),
        SessionEpoch::new(1),
        2.0,
    );
    coordinator.prepare_screen_selection(screen("fixture"));
    grant_screen(&coordinator, ScreenContextMode::Manual);
    coordinator.request(
        QuestionState::manual("Explain the current image"),
        true,
        true,
        false,
    );
    capture.wait_until_entered().await;

    coordinator.configure_context(
        None,
        String::new(),
        String::new(),
        AnswerStyle::Concise,
        "English".into(),
    );
    capture.open();
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert!(requests.try_recv().is_err());
    coordinator.request(
        QuestionState::manual("Continue without my profile"),
        true,
        false,
        false,
    );
    let (request, events) = next_request(&mut requests).await;
    assert!(!request.selected_context.contains("PROFILE-CANARY"));
    assert!(request
        .selected_context
        .contains("The test queue contains twenty items."));
    assert!(request.image.is_none());
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    coordinator.stop().await;
}

#[tokio::test]
async fn screen_revocation_rejects_late_visual_chunks_and_keeps_queued_text() {
    let (provider, mut requests) = ControlledProvider::new();
    let cleanup = Gate::new();
    *provider.hold_cleanup.lock() = Some(Arc::clone(&cleanup));
    let (coordinator, slices, _) = generation_fixture(provider, Arc::new(MockScreen::default()));
    coordinator.prepare_screen_selection(screen("fixture"));
    grant_screen(&coordinator, ScreenContextMode::Manual);
    coordinator.request(
        QuestionState::manual("Explain the slide"),
        true,
        true,
        false,
    );
    let (_, events) = next_request(&mut requests).await;
    events
        .send(Ok(LlmEvent::TextDelta("Private slide detail".into())))
        .await
        .unwrap();
    eventually(|| {
        slices
            .answer
            .borrow()
            .presentation
            .displayed()
            .is_some_and(|answer| answer.text == "Private slide detail")
    })
    .await;

    coordinator.request(
        QuestionState::manual("Text-only queued question"),
        true,
        false,
        false,
    );
    cleanup.wait_until_entered().await;
    coordinator.prepare_screen_mode(ScreenContextMode::Off);
    assert!(slices.answer.borrow().presentation.displayed().is_none());
    assert!(events
        .send(Ok(LlmEvent::TextDelta("Late visual content".into())))
        .await
        .is_err());
    cleanup.open();
    let (next, events) = next_request(&mut requests).await;
    assert!(next.selected_context.contains("Text-only queued question"));
    assert!(next.image.is_none());
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    coordinator.stop().await;
}

#[tokio::test]
async fn revoking_screen_consent_clears_pinned_visual_output_even_after_text_request() {
    let (provider, mut requests) = ControlledProvider::new();
    let native = Arc::new(MockScreen::default());
    let (coordinator, slices, _) = generation_fixture(provider, native);
    coordinator.prepare_screen_selection(screen("fixture"));
    grant_screen(&coordinator, ScreenContextMode::Manual);
    coordinator.request(
        QuestionState::manual("Explain the diagram"),
        true,
        true,
        false,
    );
    let (_, visual_events) = next_request(&mut requests).await;
    visual_events
        .send(Ok(LlmEvent::TextDelta("Private diagram detail".into())))
        .await
        .unwrap();
    visual_events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| coordinator.owned_task_count() == 0).await;
    coordinator.pin();

    coordinator.request(
        QuestionState::manual("Text-only follow-up"),
        true,
        false,
        false,
    );
    let (text, text_events) = next_request(&mut requests).await;
    assert!(text.image.is_none());
    coordinator.prepare_screen_mode(ScreenContextMode::Off);
    assert_ne!(
        slices
            .answer
            .borrow()
            .presentation
            .displayed()
            .unwrap()
            .text,
        "Private diagram detail"
    );
    text_events
        .send(Ok(LlmEvent::TextDelta("Text-only output".into())))
        .await
        .unwrap();
    text_events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert_eq!(
        slices
            .answer
            .borrow()
            .presentation
            .displayed()
            .unwrap()
            .text,
        "Text-only output"
    );
    coordinator.stop().await;
}

#[tokio::test]
async fn revoking_screen_consent_keeps_pinned_text_and_discards_visual_replacement() {
    let (provider, mut requests) = ControlledProvider::new();
    let (coordinator, slices, _) = generation_fixture(provider, Arc::new(MockScreen::default()));
    coordinator.request(QuestionState::manual("Text question"), true, false, false);
    let (_, text_events) = next_request(&mut requests).await;
    text_events
        .send(Ok(LlmEvent::TextDelta("Pinned text".into())))
        .await
        .unwrap();
    text_events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| coordinator.owned_task_count() == 0).await;
    coordinator.pin();

    coordinator.prepare_screen_selection(screen("fixture"));
    grant_screen(&coordinator, ScreenContextMode::Manual);
    coordinator.request(QuestionState::manual("Visual question"), true, true, false);
    let (request, visual_events) = next_request(&mut requests).await;
    assert!(request.image.is_some());
    visual_events
        .send(Ok(LlmEvent::TextDelta("Private chart".into())))
        .await
        .unwrap();
    visual_events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert!(slices.answer.borrow().controls.new_answer_available);
    assert!(slices
        .answer
        .borrow()
        .presentation
        .latest_replacement()
        .is_some_and(|answer| answer.text == "Private chart"));

    grant_screen(&coordinator, ScreenContextMode::Off);
    {
        let answer = slices.answer.borrow();
        assert!(answer.presentation.is_pinned());
        assert_eq!(answer.presentation.displayed().unwrap().text, "Pinned text");
        assert!(answer.presentation.latest_replacement().is_none());
        assert!(!answer.controls.new_answer_available);
        assert!(!answer.diagnostics.uses_visual);
    }
    coordinator.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repeated_session_stop_awaits_late_native_start_and_clears_all_slices() {
    let capture = MockCapture::new(false, false);
    let start = Gate::new();
    *capture.hold_mic_start.lock() = Some(Arc::clone(&start));
    let coordinator = session_fixture(
        capture.clone(),
        Arc::new(MockScreen::default()),
        MockProvider::new(vec![], 0),
        silent_model(),
    );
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
async fn latest_source_intent_waits_for_old_capture_then_uses_updated_device() {
    let capture = MockCapture::new(false, false);
    let stop = Gate::new();
    *capture.hold_mic_stop.lock() = Some(Arc::clone(&stop));
    let coordinator = session_fixture(
        capture.clone(),
        Arc::new(MockScreen::default()),
        MockProvider::new(vec![], 0),
        silent_model(),
    );
    let source = AudioSource::LocalUser;
    let mut preferences = microphone_only();
    preferences.audio.microphone_device_uid = Some("fixture-A".into());
    coordinator.start(
        preferences.clone(),
        String::new(),
        String::new(),
        true,
        false,
    );
    eventually(|| coordinator.phase() == SessionPhase::Running).await;
    let old_epoch = coordinator.current_source_epoch(source);
    let mut next = preferences.audio;
    next.microphone_device_uid = Some("fixture-B".into());
    coordinator.update_source_settings(&next);
    assert_eq!(
        coordinator
            .slices
            .settings
            .borrow()
            .preferences
            .audio
            .microphone_device_uid
            .as_deref(),
        Some("fixture-A")
    );

    coordinator.toggle_source(source);
    stop.wait_until_entered().await;
    let obsolete = final_segment(source, old_epoch, 2, "Stale capture must never appear");
    coordinator.receive_event(
        TranscriptEvent::Upsert(obsolete),
        source,
        coordinator.active_epoch(),
        old_epoch,
    );
    assert!(coordinator.slices.transcript.borrow().segments.is_empty());
    coordinator.update_source_settings(&next);
    coordinator.pause_or_resume();
    assert_eq!(capture.mic_starts.lock().len(), 1);
    stop.open();
    eventually(|| {
        coordinator
            .slices
            .session_status
            .borrow()
            .sources
            .get(&source)
            == Some(&SourceStatus::Running)
    })
    .await;
    assert_eq!(
        &*capture.mic_starts.lock(),
        &[Some("fixture-A".into()), Some("fixture-B".into())]
    );
    assert_ne!(coordinator.current_source_epoch(source), old_epoch);
    assert!(capture.mic_ingress.lock().is_some());
    assert_eq!(coordinator.slices.transcript.borrow().gaps.len(), 1);
    coordinator.stop().await;
}

#[tokio::test]
async fn pausing_retires_partial_speech_and_the_queued_text_retry_that_selected_it() {
    let (provider, mut requests) = ControlledProvider::new();
    let coordinator = session_fixture(
        MockCapture::new(false, false),
        Arc::new(DisabledScreenCapture::default()),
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
    let source = AudioSource::LocalUser;
    let stream = coordinator.current_source_epoch(source);
    let epoch = coordinator.active_epoch();
    let mut partial = final_segment(source, stream, 2, "Unconfirmed wording");
    partial.finality = TranscriptFinality::Partial;
    for segment in [
        final_segment(source, stream, 1, "Committed text"),
        partial.clone(),
    ] {
        coordinator.receive_event(TranscriptEvent::Insert(segment), source, epoch, stream);
    }
    coordinator.answer_now("Summarize this exchange", false, false);
    let (first, events) = next_request(&mut requests).await;
    assert!(first.selected_context.contains("Unconfirmed wording"));
    let generation = GenerationId::from_uuid(first.diagnostic_request_id);
    coordinator.pause_for_system_event().await;
    eventually(|| events.is_closed()).await;
    partial.finality = TranscriptFinality::Final;
    partial.revision += 1;
    coordinator.receive_event(TranscriptEvent::Finalize(partial), source, epoch, stream);
    {
        let transcript = coordinator.slices.transcript.borrow();
        assert_eq!(transcript.segments.len(), 1);
        assert_eq!(transcript.turns.len(), 1);
        assert_eq!(transcript.turns[0].text, "Committed text");
    }
    assert!(coordinator.slices.answer.borrow().controls.retry.is_none());
    coordinator.pause_or_resume_if(true);
    assert!(!coordinator.retry_answer(generation, None));
    coordinator.answer_now("Current exchange", false, false);
    let (new, _) = next_request(&mut requests).await;
    assert!(new.selected_context.contains("Committed text"));
    assert!(!new.selected_context.contains("Unconfirmed wording"));
    coordinator.stop().await;
}

#[tokio::test]
async fn global_resume_preserves_each_individual_pause_through_repeated_interruptions() {
    for paused in AudioSource::ALL {
        let capture = MockCapture::new(false, false);
        let coordinator = session_fixture(
            capture.clone(),
            Arc::new(DisabledScreenCapture::default()),
            MockProvider::new(vec![], 0),
            silent_model(),
        );
        let mut preferences = microphone_only();
        preferences.audio.system_audio_enabled = true;
        preferences.audio.system_scope = SystemAudioScope::AllSystemAudio;
        coordinator.start(preferences, String::new(), String::new(), true, false);
        eventually(|| coordinator.phase() == SessionPhase::Running).await;
        coordinator.toggle_source(paused);
        let other = if paused == AudioSource::LocalUser {
            AudioSource::SystemAudio
        } else {
            AudioSource::LocalUser
        };
        let status = &coordinator.slices.session_status;
        for system in [false, true] {
            if system {
                coordinator.pause_for_system_event().await;
                coordinator.pause_for_system_event().await;
            } else {
                coordinator.pause_or_resume_if(false);
            }
            assert_eq!(coordinator.phase(), SessionPhase::Paused);
            coordinator.pause_or_resume_if(true);
            eventually(|| status.borrow().sources[&other] == SourceStatus::Running).await;
            assert_eq!(status.borrow().sources[&paused], SourceStatus::Paused);
        }
        assert_eq!(
            capture.mic_starts.lock().len(),
            if paused == AudioSource::LocalUser {
                1
            } else {
                3
            }
        );
        assert_eq!(
            capture.sys_starts.lock().len(),
            if paused == AudioSource::SystemAudio {
                1
            } else {
                3
            }
        );
        coordinator.stop().await;
    }
}

#[tokio::test]
async fn interrupted_recovery_retries_a_failed_source_without_unmuting_the_other() {
    let capture = MockCapture::new(false, false);
    let coordinator = session_fixture(
        capture.clone(),
        Arc::new(DisabledScreenCapture::default()),
        MockProvider::new(vec![], 0),
        silent_model(),
    );
    let mut preferences = microphone_only();
    preferences.audio.system_audio_enabled = true;
    preferences.audio.system_scope = SystemAudioScope::AllSystemAudio;
    coordinator.start(preferences, String::new(), String::new(), true, false);
    eventually(|| coordinator.phase() == SessionPhase::Running).await;
    coordinator.toggle_source(AudioSource::LocalUser);
    capture
        .sys_ingress
        .lock()
        .as_ref()
        .unwrap()
        .fail("output lost");
    eventually(|| coordinator.phase() == SessionPhase::Recovering).await;
    coordinator.pause_for_system_event().await;
    coordinator.pause_or_resume_if(true);
    let status = &coordinator.slices.session_status;
    eventually(|| status.borrow().sources[&AudioSource::SystemAudio] == SourceStatus::Running)
        .await;
    assert_eq!(capture.sys_starts.lock().len(), 2);
    assert_eq!(capture.mic_starts.lock().len(), 1);
    assert_eq!(
        status.borrow().sources[&AudioSource::LocalUser],
        SourceStatus::Paused
    );
    coordinator.stop().await;
}

#[tokio::test]
async fn individual_controls_reject_duplicates_and_cannot_override_a_system_pause() {
    let capture = MockCapture::new(false, false);
    let coordinator = session_fixture(
        capture.clone(),
        Arc::new(DisabledScreenCapture::default()),
        MockProvider::new(vec![], 0),
        silent_model(),
    );
    coordinator.start(microphone_only(), String::new(), String::new(), true, false);
    eventually(|| coordinator.phase() == SessionPhase::Running).await;
    let mic = AudioSource::LocalUser;
    coordinator.toggle_source_if(AudioSource::SystemAudio, true);
    coordinator.toggle_source_if(mic, false);
    coordinator.toggle_source_if(mic, false);
    assert_eq!(coordinator.phase(), SessionPhase::Paused);
    coordinator.toggle_source_if(mic, true);
    eventually(|| capture.mic_starts.lock().len() == 2).await;
    coordinator.toggle_source_if(mic, true);
    assert_eq!(coordinator.phase(), SessionPhase::Running);
    coordinator.pause_for_system_event().await;
    coordinator.toggle_source_if(mic, true);
    assert_eq!(coordinator.phase(), SessionPhase::Paused);
    assert!(capture.mic_ingress.lock().is_none());
    assert!(capture.sys_starts.lock().is_empty());
    coordinator.stop().await;
}

#[tokio::test]
async fn system_pause_closes_the_current_input_and_answer_until_explicit_resume() {
    let capture = MockCapture::new(false, false);
    let (provider, mut requests) = ControlledProvider::new();
    let coordinator = session_fixture(
        Arc::clone(&capture),
        Arc::new(MockScreen::default()),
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
    let ingress = capture.mic_ingress.lock().clone().unwrap();
    coordinator.answer_now("What is the current topic?", false, false);
    let (_, answer) = next_request(&mut requests).await;

    coordinator.pause_for_system_event().await;
    let status = &coordinator.slices.session_status;
    let stale = status.borrow().interruption_revision;
    coordinator.pause_for_system_event().await;
    let current = status.borrow().interruption_revision;
    assert_ne!(stale, current);
    coordinator.pause_or_resume_if_current(true, stale);
    assert_eq!(coordinator.phase(), SessionPhase::Paused);
    assert!(coordinator.slices.session_status.borrow().system_paused);
    assert!(!ingress.is_accepting());
    assert!(capture.mic_ingress.lock().is_none());
    eventually(|| answer.is_closed()).await;
    coordinator.answer_now("Do not send this while paused", false, false);
    assert!(requests.try_recv().is_err());

    coordinator.pause_or_resume_if(false);
    assert_eq!(coordinator.phase(), SessionPhase::Paused);
    assert!(capture.mic_ingress.lock().is_none());
    coordinator.pause_or_resume_if_current(true, current);
    eventually(|| capture.mic_ingress.lock().is_some()).await;
    assert!(!coordinator.slices.session_status.borrow().system_paused);
    coordinator.toggle_source_if_current(AudioSource::LocalUser, false, stale);
    assert_eq!(coordinator.phase(), SessionPhase::Running);
    assert!(requests.try_recv().is_err());

    coordinator.pause_for_system_event().await;
    assert!(coordinator.slices.session_status.borrow().system_paused);
    assert!(capture.mic_ingress.lock().is_none());
    coordinator.toggle_source(AudioSource::LocalUser);
    eventually(|| capture.mic_ingress.lock().is_some()).await;
    assert!(!coordinator.slices.session_status.borrow().system_paused);

    coordinator.stop().await;
}

#[tokio::test]
async fn explicit_microphone_retry_preserves_its_uid_and_the_other_source() {
    let capture = MockCapture::new(false, false);
    let coordinator = session_fixture(
        capture.clone(),
        Arc::new(DisabledScreenCapture::default()),
        MockProvider::new(vec![LlmEvent::Completed], 0),
        silent_model(),
    );
    let source = AudioSource::LocalUser;
    let status = &coordinator.slices.session_status;
    let mut preferences = microphone_only();
    preferences.audio.microphone_device_uid = Some("selected-microphone".into());
    preferences.audio.system_audio_enabled = true;
    preferences.audio.system_scope = SystemAudioScope::AllSystemAudio;
    coordinator.start(preferences, String::new(), String::new(), true, false);
    eventually(|| {
        AudioSource::ALL
            .iter()
            .all(|source| status.borrow().sources.get(source) == Some(&SourceStatus::Running))
    })
    .await;

    let microphone = capture.mic_ingress.lock().as_ref().unwrap().clone();
    let system_audio = capture.sys_ingress.lock().as_ref().unwrap().clone();
    coordinator.resume_failed_source(source);
    microphone.fail("microphone disconnected");
    eventually(|| {
        matches!(
            status.borrow().sources.get(&source),
            Some(SourceStatus::Failed(_))
        )
    })
    .await;
    assert_eq!(
        *capture.mic_starts.lock(),
        [Some("selected-microphone".into())]
    );
    assert_eq!(
        status.borrow().sources.get(&AudioSource::SystemAudio),
        Some(&SourceStatus::Running)
    );

    let revision = status.borrow().interruption_revision;
    let failed_epoch = coordinator.current_source_epoch(source);
    coordinator.resume_failed_source_if_current(source, revision.wrapping_sub(1));
    assert_eq!(coordinator.current_source_epoch(source), failed_epoch);
    coordinator.resume_failed_source_if_current(source, revision);
    coordinator.resume_failed_source_if_current(source, revision);
    eventually(|| status.borrow().sources.get(&source) == Some(&SourceStatus::Running)).await;
    assert_eq!(
        *capture.mic_starts.lock(),
        [
            Some("selected-microphone".into()),
            Some("selected-microphone".into())
        ],
    );
    assert_eq!(capture.sys_starts.lock().len(), 1);
    assert!(Arc::ptr_eq(
        &system_audio,
        capture.sys_ingress.lock().as_ref().unwrap()
    ));
    assert!(!microphone.is_accepting());
    coordinator.stop().await;
}

#[tokio::test]
async fn application_audio_retry_waits_for_release_and_preserves_the_healthy_microphone() {
    let capture = MockCapture::new(false, false);
    let coordinator = session_fixture(
        capture.clone(),
        Arc::new(DisabledScreenCapture::default()),
        MockProvider::new(vec![LlmEvent::Completed], 0),
        silent_model(),
    );
    let source = AudioSource::SystemAudio;
    let status = &coordinator.slices.session_status;
    let selected = "C:/meeting/meeting.exe".to_owned();
    let mut preferences = microphone_only();
    preferences.audio.system_audio_enabled = true;
    preferences.audio.system_scope = SystemAudioScope::Application;
    preferences.audio.application_bundle_id = Some(selected.clone());
    coordinator.start(preferences, String::new(), String::new(), true, false);
    eventually(|| {
        AudioSource::ALL
            .iter()
            .all(|source| status.borrow().sources.get(source) == Some(&SourceStatus::Running))
    })
    .await;

    let old = capture.sys_ingress.lock().as_ref().unwrap().clone();
    let mic = capture.mic_ingress.lock().as_ref().unwrap().clone();
    let mic_epoch = coordinator.current_source_epoch(AudioSource::LocalUser);
    let stop_gate = Gate::new();
    *capture.hold_sys_stop.lock() = Some(stop_gate.clone());
    old.fail("selected application exited");
    stop_gate.wait_until_entered().await;
    assert!(matches!(
        status.borrow().sources.get(&source),
        Some(SourceStatus::Failed(_))
    ));
    coordinator.resume_failed_source(source);
    coordinator.resume_failed_source(source);
    assert_eq!(capture.sys_starts.lock().len(), 1);
    assert!(!old.is_accepting());

    stop_gate.open();
    eventually(|| status.borrow().sources.get(&source) == Some(&SourceStatus::Running)).await;
    let expected = SystemAudioSelection::Application {
        bundle_id: selected,
    };
    assert_eq!(*capture.sys_starts.lock(), [expected.clone(), expected]);
    assert_eq!(capture.mic_starts.lock().len(), 1);
    assert_eq!(
        coordinator.current_source_epoch(AudioSource::LocalUser),
        mic_epoch
    );
    assert!(Arc::ptr_eq(
        &mic,
        capture.mic_ingress.lock().as_ref().unwrap()
    ));
    assert!(mic.is_accepting());
    coordinator.stop().await;
}

#[tokio::test]
async fn active_input_levels_follow_their_own_capture_and_clear_on_pause() {
    let capture = MockCapture::new(false, false);
    let coordinator = session_fixture(
        capture.clone(),
        Arc::new(DisabledScreenCapture::default()),
        MockProvider::new(vec![LlmEvent::Completed], 0),
        silent_model(),
    );
    let status = &coordinator.slices.session_status;
    assert!(status.borrow().input_levels.is_empty());
    assert!(capture.mic_starts.lock().is_empty());
    assert!(capture.sys_starts.lock().is_empty());

    let mut preferences = microphone_only();
    preferences.audio.system_audio_enabled = true;
    preferences.audio.system_scope = SystemAudioScope::AllSystemAudio;
    coordinator.start(preferences, String::new(), String::new(), true, false);
    eventually(|| coordinator.phase() == SessionPhase::Running).await;
    assert!(status
        .borrow()
        .input_levels
        .contains_key(&AudioSource::SystemAudio));
    capture.mic_ingress.lock().as_ref().unwrap().offer(
        &[0.1; 320],
        16_000.0,
        freely_audio::monotonic_uptime_seconds(),
    );
    eventually(|| {
        status.borrow().input_levels.get(&AudioSource::LocalUser) == Some(&AudioInputLevel::Medium)
    })
    .await;
    assert_ne!(
        status.borrow().input_levels[&AudioSource::SystemAudio],
        AudioInputLevel::Medium,
    );

    coordinator.toggle_source(AudioSource::LocalUser);
    {
        let snapshot = status.borrow();
        assert_eq!(
            snapshot.sources[&AudioSource::LocalUser],
            SourceStatus::Paused
        );
        assert!(!snapshot.input_levels.contains_key(&AudioSource::LocalUser));
        assert!(snapshot
            .input_levels
            .contains_key(&AudioSource::SystemAudio));
    }
    coordinator.stop().await;
    assert!(status.borrow().input_levels.is_empty());
}

#[tokio::test]
async fn successful_capture_acknowledgement_survives_end_and_resets_on_new_start() {
    let capture = MockCapture::new(false, false);
    let coordinator = session_fixture(
        capture.clone(),
        Arc::new(MockScreen::default()),
        MockProvider::new(vec![], 0),
        silent_model(),
    );
    for _ in 0..2 {
        let pending_capture = Gate::new();
        *capture.hold_mic_start.lock() = Some(pending_capture.clone());
        coordinator.start(microphone_only(), String::new(), String::new(), true, false);
        pending_capture.wait_until_entered().await;
        assert!(!coordinator.slices.session_status.borrow().capture_started);
        pending_capture.open();
        eventually(|| coordinator.slices.session_status.borrow().capture_started).await;
        coordinator.stop().await;
        let stopped = coordinator.slices.session_status.borrow();
        assert_eq!(stopped.phase, SessionPhase::Idle);
        assert!(stopped.capture_started);
    }
}

#[tokio::test]
async fn stop_during_source_transition_drops_queued_resume() {
    let capture = MockCapture::new(false, false);
    let release = Gate::new();
    *capture.hold_mic_stop.lock() = Some(Arc::clone(&release));
    let coordinator = session_fixture(
        capture.clone(),
        Arc::new(MockScreen::default()),
        MockProvider::new(vec![], 0),
        silent_model(),
    );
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
async fn missing_application_scope_never_widens_and_recovers_only_after_explicit_change() {
    let capture = MockCapture::new(false, false);
    let coordinator = session_fixture(
        capture.clone(),
        Arc::new(MockScreen::default()),
        MockProvider::new(vec![], 0),
        silent_model(),
    );
    let mut preferences = microphone_only();
    preferences.audio.system_audio_enabled = true;
    preferences.audio.system_scope = SystemAudioScope::Application;
    preferences.audio.application_bundle_id = None;
    coordinator.start(
        preferences.clone(),
        String::new(),
        String::new(),
        true,
        false,
    );
    eventually(|| coordinator.phase() == SessionPhase::Running).await;
    assert!(matches!(
        coordinator
            .slices
            .session_status
            .borrow()
            .sources
            .get(&AudioSource::SystemAudio),
        Some(SourceStatus::Failed(_))
    ));
    assert!(capture.sys_starts.lock().is_empty());
    let epoch = coordinator.active_epoch();
    preferences.audio.system_scope = SystemAudioScope::AllSystemAudio;
    coordinator.update_source_settings(&preferences.audio);
    coordinator.toggle_source(AudioSource::SystemAudio);
    eventually(|| {
        coordinator
            .slices
            .session_status
            .borrow()
            .sources
            .get(&AudioSource::SystemAudio)
            == Some(&SourceStatus::Running)
    })
    .await;
    assert_eq!(
        &*capture.sys_starts.lock(),
        &[SystemAudioSelection::AllSystemAudio]
    );
    assert_eq!(coordinator.active_epoch(), epoch);
    assert_eq!(capture.mic_starts.lock().len(), 1);
    coordinator.stop().await;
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
    let coordinator = session_fixture(
        capture.clone(),
        Arc::new(MockScreen::default()),
        MockProvider::new(vec![], 0),
        factory,
    );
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
    let coordinator = session_fixture(
        capture.clone(),
        Arc::new(MockScreen::default()),
        MockProvider::new(vec![], 0),
        factory,
    );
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
