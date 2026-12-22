//! Coordinator integration tests with scripted capture, speech and provider boundaries.
//! Run all cases with `cargo test -p freely-app --test coordinator_tests`, or
//! append a module filter such as `answers::screen` or `meeting::pause`.

use freely_app::*;
use freely_audio::{
    AudioCaptureError, AudioIngress, SpeechStreamFuture, SpeechTranscribing, StreamingSpeechIo,
    StreamingSpeechSource, StreamingSpeechTranscribing, LOCAL_QUEUE_SECONDS,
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

mod answers {
    mod budgets;
    mod context;
    mod controls;
    mod revocation;
    mod scheduling;
    mod screen;
    mod speculation;
    mod summary;
}

mod meeting {
    mod capture;
    mod cloud_speech;
    mod lifecycle;
    mod pause;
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

/// Hold a native or provider callback at an exact boundary without timing a sleep.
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

    fn is_current(&self, selection_revision: u64) -> bool {
        let config = self.config.lock();
        config.0 != ScreenContextMode::Off && selection_revision == config.2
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
    image_allocation: AtomicUsize,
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
            self.image_allocation
                .store(frame.png.as_ptr().addr(), Ordering::Relaxed);
            *self.request.lock() = Some(request);
            let upload = Arc::new(AtomicBool::new(true));
            *self.upload_lease.lock() = Some(Arc::downgrade(&upload));
            Ok(ScreenCapture {
                frame,
                upload_admission: Some(Arc::new(move || upload.load(Ordering::Acquire))),
            })
        })
    }

    fn is_current(&self, selection_revision: u64) -> bool {
        self.direct.is_current(selection_revision)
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

type GenerationFixture = (
    Arc<GenerationCoordinator>,
    Arc<AppStateSlices>,
    Arc<Mutex<ConversationEngine>>,
);

fn generation_fixture(
    provider: Arc<dyn LlmProviding>,
    screen: Arc<dyn ScreenCapturing>,
) -> GenerationFixture {
    generation_with_options(provider, screen, AiPreferences::default())
}

fn generation_with_options(
    provider: Arc<dyn LlmProviding>,
    screen: Arc<dyn ScreenCapturing>,
    options: AiPreferences,
) -> GenerationFixture {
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
        options,
        None,
    );
    (coordinator, slices, conversation)
}

fn transcription_fixture(
    capture: Arc<MockCapture>,
    factory: TranscriberFactory,
) -> Arc<SessionCoordinator> {
    SessionCoordinator::new(
        Arc::new(AppStateSlices::new()),
        capture,
        Arc::new(DisabledScreenCapture::default()),
        Arc::new(SharedRequestBudget::default()),
        factory,
        Arc::new(|_, _, _| panic!("transcription-only cannot open an answer provider")),
    )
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
