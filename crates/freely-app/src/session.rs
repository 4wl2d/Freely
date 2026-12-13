use crate::generation::{AnswerEdit, GenerationCoordinator, ScreenCapturing, ScreenSelection};
use crate::input_meter::{AudioInputLevel, InputMeter};
use crate::slices::{
    AnswerSlice, AppStateSlices, SessionStatusSlice, SourceMetricsSlice, TranscriptSlice,
};
use freely_audio::ingress::AudioAdmission;
use freely_audio::{
    monotonic_uptime_seconds, AudioCaptureError, AudioIngress, SourcePipeline, SpeechTranscribing,
    StreamingSpeechTranscribing,
};
use freely_core::{
    AnswerStyle, AppError, AppErrorCategory, AppErrorDomain, AudioDiscontinuity, AudioSource,
    ContextTask, ConversationEngine, ConversationUpdate, DiscontinuityCause, GenerationId,
    MeetingPeriod, QuestionId, QuestionState, QuestionTrigger, ReconciliationResult,
    ScreenContextMode, SessionEpoch, SessionId, SessionLifecycle, SessionPhase, SourceEpoch,
    SourceStatus, TranscriptEvent, TranscriptFinality, VisualSnapshotId,
};
use freely_diag::{
    DiagnosticField, DiagnosticLevel, DiagnosticName, DiagnosticScope, DiagnosticValue,
};
use freely_llm::{LlmProviding, SharedRequestBudget};
use freely_storage::{
    AiPreferences, AppPreferences, AudioPreferences, SystemAudioScope, UserProfile,
};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
#[cfg(feature = "speech-benchmark")]
use std::sync::OnceLock;
use std::time::Duration;
use tokio::sync::watch;
use tokio::task::JoinHandle;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemAudioSelection {
    Application { bundle_id: String },
    AllSystemAudio,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickAction {
    Hint,
    Say,
    Clarify,
    Summary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenIntentToken {
    session_epoch: SessionEpoch,
    revision: u64,
}

pub trait AudioCaptureBackend: Send + Sync {
    fn start_microphone(
        &self,
        device_uid: Option<String>,
        ingress: Arc<AudioIngress>,
    ) -> Pin<Box<dyn Future<Output = Result<(), AudioCaptureError>> + Send + '_>>;
    fn stop_microphone(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;

    fn start_system(
        &self,
        selection: SystemAudioSelection,
        ingress: Arc<AudioIngress>,
    ) -> Pin<Box<dyn Future<Output = Result<(), AudioCaptureError>> + Send + '_>>;
    fn stop_system(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

/// Acquires a source adapter for `source_epoch` from the model shared by `session_epoch`.
pub type TranscriberFactory = Arc<
    dyn Fn(
            AudioSource,
            SessionEpoch,
            SourceEpoch,
        )
            -> Pin<Box<dyn Future<Output = Result<Arc<dyn SpeechTranscribing>, String>> + Send>>
        + Send
        + Sync,
>;

pub type ProviderFactory = Arc<
    dyn Fn(&AiPreferences, Arc<SharedRequestBudget>, bool) -> Arc<dyn LlmProviding> + Send + Sync,
>;

/// The recipient and model shown to the user before they confirm audio sharing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudSpeechRecipient {
    pub provider: String,
    pub region: String,
    pub endpoint: String,
    pub model_id: String,
}

pub struct CloudSpeechRoute {
    recipient: CloudSpeechRecipient,
    recognizer: Arc<dyn StreamingSpeechTranscribing>,
    audio_revoked: Arc<AtomicBool>,
    audio_admission: AudioAdmission,
}

impl CloudSpeechRoute {
    pub fn new(
        recipient: CloudSpeechRecipient,
        recognizer: Arc<dyn StreamingSpeechTranscribing>,
    ) -> Self {
        let audio_revoked = Arc::new(AtomicBool::new(false));
        let revoked = Arc::clone(&audio_revoked);
        Self {
            recipient,
            recognizer,
            audio_revoked,
            audio_admission: Arc::new(move || !revoked.load(Ordering::Acquire)),
        }
    }

    pub fn recipient(&self) -> &CloudSpeechRecipient {
        &self.recipient
    }

    /// Add a nonblocking, irreversible consent check, such as a remote owner's signal.
    pub fn require_audio_admission(mut self, check: AudioAdmission) -> Self {
        let admission = self.audio_admission;
        self.audio_admission = Arc::new(move || admission() && check());
        self
    }

    fn admits_audio(&self) -> bool {
        (self.audio_admission)()
    }

    fn revoke_audio(&self) {
        self.audio_revoked.store(true, Ordering::Release);
    }

    /// Call only after the user confirms this recipient and the exact audio selection.
    /// The grant is consumed by starting one meeting.
    pub fn confirm(self, audio: AudioPreferences) -> CloudSpeechGrant {
        CloudSpeechGrant { route: self, audio }
    }
}

pub struct CloudSpeechGrant {
    route: CloudSpeechRoute,
    audio: AudioPreferences,
}

enum SessionSpeech {
    Local,
    Cloud(CloudSpeechRoute),
    Revoked,
}

impl SessionSpeech {
    fn admits_audio(&self) -> bool {
        match self {
            Self::Local => true,
            Self::Cloud(route) => route.admits_audio(),
            Self::Revoked => false,
        }
    }
}

enum SourceRecognizer {
    Local(Arc<dyn SpeechTranscribing>),
    Cloud(Arc<dyn StreamingSpeechTranscribing>),
}

impl SourceRecognizer {
    fn retire(&self) {
        if let Self::Local(transcriber) = self {
            transcriber.stop();
        }
    }
}

struct CoordinatorInner {
    lifecycle: SessionLifecycle,
    capture_started: bool,
    system_paused: bool,
    interruption_revision: u64,
    preferences: AppPreferences,
    speech: SessionSpeech,
    source_epochs: HashMap<AudioSource, u64>,
    desired_running: HashMap<AudioSource, bool>,
    paused_together: Vec<AudioSource>,
    ingresses: HashMap<AudioSource, Arc<AudioIngress>>,
    pipelines: HashMap<AudioSource, Arc<SourcePipeline>>,
    input_meters: HashMap<AudioSource, InputMeter>,
    workers: HashMap<AudioSource, JoinHandle<()>>,
    source_operations: HashMap<AudioSource, JoinHandle<()>>,
    monitor_task: Option<JoinHandle<()>>,
    shutdown: Option<watch::Receiver<bool>>,
    generation: Option<Arc<GenerationCoordinator>>,
    session_origin: f64,
    selected_screen: Option<ScreenSelection>,
    paused_at: HashMap<AudioSource, f64>,
    last_question: Option<QuestionState>,
}

impl CoordinatorInner {
    fn input_levels(&self) -> HashMap<AudioSource, AudioInputLevel> {
        self.input_meters
            .iter()
            .filter(|(source, _)| {
                self.lifecycle.sources().get(source) == Some(&SourceStatus::Running)
            })
            .map(|(&source, meter)| (source, meter.displayed()))
            .collect()
    }
}

/// Receives a transcript event and its acceptance time in parent-process uptime seconds.
#[cfg(feature = "speech-benchmark")]
pub type BenchmarkTranscriptObserver = dyn Fn(TranscriptEvent, f64) + Send + Sync;

/// Owns session lifecycle, per-source audio pipelines, and generation coordination.
/// Publishes processing telemetry separately from changes to displayed input levels.
pub struct SessionCoordinator {
    pub conversation: Arc<Mutex<ConversationEngine>>,
    pub slices: Arc<AppStateSlices>,
    capture: Arc<dyn AudioCaptureBackend>,
    screen: Arc<dyn ScreenCapturing>,
    rate_budget: Arc<SharedRequestBudget>,
    make_transcriber: TranscriberFactory,
    make_provider: ProviderFactory,
    transcriber_acquisition: tokio::sync::Mutex<()>,
    #[cfg(feature = "speech-benchmark")]
    benchmark_transcript_observer: OnceLock<Arc<BenchmarkTranscriptObserver>>,
    inner: Mutex<CoordinatorInner>,
}

impl SessionCoordinator {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        slices: Arc<AppStateSlices>,
        capture: Arc<dyn AudioCaptureBackend>,
        screen: Arc<dyn ScreenCapturing>,
        rate_budget: Arc<SharedRequestBudget>,
        make_transcriber: TranscriberFactory,
        make_provider: ProviderFactory,
    ) -> Arc<Self> {
        let mut source_epochs = HashMap::new();
        source_epochs.insert(AudioSource::LocalUser, 0);
        source_epochs.insert(AudioSource::SystemAudio, 0);
        Arc::new(Self {
            conversation: Arc::new(Mutex::new(ConversationEngine::default())),
            slices,
            capture,
            screen,
            rate_budget,
            make_transcriber,
            make_provider,
            transcriber_acquisition: tokio::sync::Mutex::new(()),
            #[cfg(feature = "speech-benchmark")]
            benchmark_transcript_observer: OnceLock::new(),
            inner: Mutex::new(CoordinatorInner {
                lifecycle: SessionLifecycle::new(),
                capture_started: false,
                system_paused: false,
                interruption_revision: 0,
                preferences: AppPreferences::default(),
                speech: SessionSpeech::Local,
                source_epochs,
                desired_running: HashMap::new(),
                paused_together: Vec::new(),
                ingresses: HashMap::new(),
                pipelines: HashMap::new(),
                input_meters: HashMap::new(),
                workers: HashMap::new(),
                source_operations: HashMap::new(),
                monitor_task: None,
                shutdown: None,
                generation: None,
                session_origin: 0.0,
                selected_screen: None,
                paused_at: HashMap::new(),
                last_question: None,
            }),
        })
    }

    /// Registers an inline benchmark observer before starting the session.
    /// Use a nonblocking observer independent of the coordinator.
    #[cfg(feature = "speech-benchmark")]
    pub fn set_benchmark_transcript_observer(
        &self,
        observer: Arc<BenchmarkTranscriptObserver>,
    ) -> bool {
        self.benchmark_transcript_observer.set(observer).is_ok()
    }

    pub fn phase(&self) -> SessionPhase {
        self.inner.lock().lifecycle.phase()
    }

    pub fn active_epoch(&self) -> SessionEpoch {
        self.inner.lock().lifecycle.epoch()
    }

    pub fn is_active(&self) -> bool {
        let p = self.phase();
        p != SessionPhase::Idle && p != SessionPhase::Stopping
    }

    pub fn current_source_epoch(&self, source: AudioSource) -> SourceEpoch {
        SourceEpoch::new(self.inner.lock().source_epochs[&source])
    }

    pub fn owned_task_count(&self) -> usize {
        let st = self.inner.lock();
        st.workers.len()
            + st.source_operations.len()
            + usize::from(st.monitor_task.is_some())
            + usize::from(st.shutdown.as_ref().is_some_and(|done| !*done.borrow()))
            + st.generation.as_ref().map_or(0, |g| g.owned_task_count())
    }

    pub fn start(
        self: &Arc<Self>,
        preferences: AppPreferences,
        session_notes: String,
        pinned_facts: String,
        transcription_only: bool,
        use_grok_build: bool,
    ) {
        self.start_with_speech(
            preferences,
            session_notes,
            pinned_facts,
            transcription_only,
            use_grok_build,
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_with_cloud_speech(
        self: &Arc<Self>,
        preferences: AppPreferences,
        session_notes: String,
        pinned_facts: String,
        transcription_only: bool,
        use_grok_build: bool,
        grant: CloudSpeechGrant,
    ) -> bool {
        self.start_with_speech(
            preferences,
            session_notes,
            pinned_facts,
            transcription_only,
            use_grok_build,
            Some(grant),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn start_with_speech(
        self: &Arc<Self>,
        preferences: AppPreferences,
        session_notes: String,
        pinned_facts: String,
        transcription_only: bool,
        use_grok_build: bool,
        grant: Option<CloudSpeechGrant>,
    ) -> bool {
        let mut st = self.inner.lock();
        if st.lifecycle.phase() != SessionPhase::Idle {
            return false;
        }
        if !preferences.audio.microphone_enabled && !preferences.audio.system_audio_enabled {
            self.slices.session_status.send_modify(|status| {
                status.error =
                    Some("Select at least one audio source before starting.".to_string());
            });
            return false;
        }
        if grant
            .as_ref()
            .is_some_and(|grant| grant.audio != preferences.audio || !grant.route.admits_audio())
        {
            self.slices.session_status.send_modify(|status| {
                status.error =
                    Some("Confirm cloud speech again for the current audio sources.".into());
            });
            return false;
        }
        let Some(epoch) = st.lifecycle.start() else {
            return false;
        };
        st.capture_started = false;
        st.system_paused = false;
        let session_id = st
            .lifecycle
            .session_id()
            .expect("started session has an ID");
        st.preferences = preferences;
        st.speech = grant.map_or(SessionSpeech::Local, |grant| {
            SessionSpeech::Cloud(grant.route)
        });
        st.session_origin = monotonic_uptime_seconds();
        st.input_meters.clear();
        st.last_question = None;
        st.paused_at.clear();
        if st.shutdown.take().is_some() {
            self.slices.answer.send_replace(AnswerSlice::default());
        }
        self.conversation.lock().begin(
            session_id,
            epoch,
            st.preferences.ai.local_speech_triggers_answers,
        );
        // This meeting's choice is independent of the saved answer connection
        // and of the exact audio grant checked above. The factory can acquire
        // credentials, so transcription-only meetings skip construction.
        if transcription_only {
            st.selected_screen = None;
            st.generation = None;
        } else {
            self.rate_budget
                .configure(st.preferences.ai.requests_per_minute);
            let provider = (self.make_provider)(
                &st.preferences.ai,
                Arc::clone(&self.rate_budget),
                use_grok_build,
            );
            let generator = GenerationCoordinator::new(
                Arc::clone(&self.conversation),
                Arc::clone(&self.screen),
                provider,
                Arc::clone(&self.rate_budget),
                Arc::clone(&self.slices),
                epoch,
                session_id,
                st.session_origin,
                st.preferences.ai.clone(),
                st.selected_screen.clone(),
            );
            generator.configure_context(
                st.preferences.selected_profile().cloned(),
                session_notes,
                pinned_facts,
                st.preferences.ai.answer_style,
                st.preferences.ai.answer_language.clone(),
            );
            st.generation = Some(generator);
        }
        self.slices.settings.send_modify(|settings| {
            settings.preferences = st.preferences.clone();
        });
        freely_diag::record(
            DiagnosticName::SessionStarted,
            DiagnosticLevel::Info,
            DiagnosticScope {
                session: Some(session_id.raw_value()),
                request: None,
                source: None,
            },
            &[
                (
                    DiagnosticField::Epoch,
                    DiagnosticValue::int(epoch.raw_value()),
                ),
                (
                    DiagnosticField::TranscriptionOnly,
                    DiagnosticValue::flag(transcription_only),
                ),
                (
                    DiagnosticField::CaptureClockSeconds,
                    DiagnosticValue::number(st.session_origin),
                ),
            ],
            None,
        );
        for source in AudioSource::ALL {
            if Self::source_enabled(&st, source) {
                self.request_source_locked(&mut st, source, true);
            } else {
                st.lifecycle
                    .set_source(source, SourceStatus::Stopped, epoch);
            }
        }
        self.start_monitoring_locked(&mut st, epoch);
        self.publish_status_locked(&st, Some("Preparing audio sources".to_string()), None);
        true
    }

    pub fn cloud_speech_recipient(&self) -> Option<CloudSpeechRecipient> {
        match &self.inner.lock().speech {
            SessionSpeech::Cloud(route) => Some(route.recipient.clone()),
            SessionSpeech::Local | SessionSpeech::Revoked => None,
        }
    }

    pub fn revoke_cloud_speech(self: &Arc<Self>) -> bool {
        let mut st = self.inner.lock();
        let SessionSpeech::Cloud(route) = &st.speech else {
            return false;
        };
        route.revoke_audio();
        st.speech = SessionSpeech::Revoked;
        self.pause_all_locked(&mut st);
        self.publish_status_locked(&st, None, self.source_error(&st));
        true
    }

    /// An operation owns the old capture until both native and inference work quiesce.
    /// Later requests update its desired epoch and let the same owner finish cleanup.
    fn request_source_locked(
        self: &Arc<Self>,
        st: &mut CoordinatorInner,
        source: AudioSource,
        running: bool,
    ) {
        let epoch = st.lifecycle.epoch();
        st.desired_running.insert(source, running);
        self.advance_source_locked(st, source, epoch);
        if !running {
            st.paused_at
                .entry(source)
                .or_insert((monotonic_uptime_seconds() - st.session_origin).max(0.0));
        }
        st.lifecycle.set_source(
            source,
            if running {
                SourceStatus::Preparing
            } else {
                SourceStatus::Paused
            },
            epoch,
        );
        self.launch_source_operation_locked(st, source);
    }

    fn advance_source_locked(
        &self,
        st: &mut CoordinatorInner,
        source: AudioSource,
        epoch: SessionEpoch,
    ) {
        st.input_meters.remove(&source);
        let raw = st
            .source_epochs
            .get_mut(&source)
            .expect("all sources have an epoch");
        *raw = raw.wrapping_add(1);
        if let Some(ingress) = st.ingresses.get(&source) {
            ingress.close();
        }
        if let Some(pipeline) = st.pipelines.get(&source) {
            pipeline.cancel_token().store(true, Ordering::Release);
        }
        let update =
            self.conversation
                .lock()
                .set_source_epoch(SourceEpoch::new(*raw), source, epoch);
        if update.result == ReconciliationResult::Accepted {
            // Publish retirements even while paused, without triggering new
            // automatic requests while a capture source is being torn down.
            self.apply_conversation_update_locked(st, update, None);
        }
    }

    fn launch_source_operation_locked(
        self: &Arc<Self>,
        st: &mut CoordinatorInner,
        source: AudioSource,
    ) {
        let epoch = st.lifecycle.epoch();
        let me = Arc::clone(self);
        st.source_operations.entry(source).or_insert_with(|| {
            tokio::spawn(async move {
                me.reconcile_source(source, epoch).await;
            })
        });
    }

    async fn reconcile_source(self: &Arc<Self>, source: AudioSource, epoch: SessionEpoch) {
        loop {
            let (source_epoch, running) = {
                let st = self.inner.lock();
                if st.lifecycle.epoch() != epoch {
                    return;
                }
                (
                    SourceEpoch::new(st.source_epochs[&source]),
                    st.desired_running.get(&source) == Some(&true),
                )
            };
            self.release_source(source).await;
            if running {
                match self.acquire_recognizer(source, epoch, source_epoch).await {
                    Some(Ok(recognizer)) => {
                        self.start_source(source, recognizer, epoch, source_epoch)
                            .await
                    }
                    Some(Err(error)) => {
                        let mut st = self.inner.lock();
                        if Self::accepts_source_locked(&st, epoch, source, source_epoch) {
                            self.set_source_failure_locked(&mut st, source, error, epoch);
                        }
                    }
                    None => {}
                }
            }
            let mut st = self.inner.lock();
            if st.lifecycle.epoch() != epoch {
                return;
            }
            if st.source_epochs[&source] != source_epoch.raw_value() {
                continue;
            }
            st.source_operations.remove(&source);
            self.refresh_phase_locked(&mut st, epoch);
            self.publish_status_locked(&st, self.preparation_stage(&st), self.source_error(&st));
            return;
        }
    }

    async fn acquire_recognizer(
        &self,
        source: AudioSource,
        epoch: SessionEpoch,
        source_epoch: SourceEpoch,
    ) -> Option<Result<SourceRecognizer, String>> {
        {
            let st = self.inner.lock();
            if !Self::accepts_source_locked(&st, epoch, source, source_epoch) {
                return None;
            }
            match &st.speech {
                SessionSpeech::Cloud(route) => {
                    return Some(Ok(SourceRecognizer::Cloud(Arc::clone(&route.recognizer))));
                }
                SessionSpeech::Revoked => return None,
                SessionSpeech::Local => {}
            }
        }

        // Both capture sources acquire adapters from one session-owned local model.
        let _acquisition = self.transcriber_acquisition.lock().await;
        if self.accepts_source(epoch, source, source_epoch) {
            Some(
                (self.make_transcriber)(source, epoch, source_epoch)
                    .await
                    .map(SourceRecognizer::Local),
            )
        } else {
            None
        }
    }

    async fn start_source(
        self: &Arc<Self>,
        source: AudioSource,
        recognizer: SourceRecognizer,
        epoch: SessionEpoch,
        source_epoch: SourceEpoch,
    ) {
        let (ingress, mic_uid, system_selection, session_id, origin) = {
            let mut st = self.inner.lock();
            if !Self::accepts_source_locked(&st, epoch, source, source_epoch) {
                recognizer.retire();
                return;
            }
            let ingress = Arc::new(match &st.speech {
                SessionSpeech::Cloud(route) => {
                    AudioIngress::with_admission(Arc::clone(&route.audio_admission))
                }
                SessionSpeech::Local | SessionSpeech::Revoked => AudioIngress::default(),
            });
            st.ingresses.insert(source, Arc::clone(&ingress));
            let selection = match st.preferences.audio.system_scope {
                SystemAudioScope::AllSystemAudio => Ok(SystemAudioSelection::AllSystemAudio),
                SystemAudioScope::Application => st
                    .preferences
                    .audio
                    .application_bundle_id
                    .clone()
                    .filter(|id| !id.is_empty())
                    .map(|bundle_id| SystemAudioSelection::Application { bundle_id })
                    .ok_or(AudioCaptureError::NoApplication),
            };
            (
                ingress,
                st.preferences.audio.microphone_device_uid.clone(),
                selection,
                st.lifecycle
                    .session_id()
                    .expect("active session has an ID")
                    .raw_value(),
                st.session_origin,
            )
        };
        let result = match source {
            AudioSource::LocalUser => {
                self.capture
                    .start_microphone(mic_uid, Arc::clone(&ingress))
                    .await
            }
            AudioSource::SystemAudio => match system_selection {
                Ok(selection) => {
                    self.capture
                        .start_system(selection, Arc::clone(&ingress))
                        .await
                }
                Err(error) => Err(error),
            },
        };

        {
            let mut st = self.inner.lock();
            if result.is_ok() && Self::accepts_source_locked(&st, epoch, source, source_epoch) {
                let pipeline = Arc::new(match recognizer {
                    SourceRecognizer::Local(transcriber) => SourcePipeline::new(
                        source,
                        source_epoch,
                        ingress,
                        transcriber,
                        origin,
                        Some(session_id),
                    ),
                    SourceRecognizer::Cloud(transcriber) => SourcePipeline::new_streaming(
                        source,
                        source_epoch,
                        ingress,
                        transcriber,
                        origin,
                        Some(session_id),
                    ),
                });
                st.pipelines.insert(source, Arc::clone(&pipeline));
                st.lifecycle
                    .set_source(source, SourceStatus::Running, epoch);
                let now = (monotonic_uptime_seconds() - origin).max(0.0);
                st.input_meters.insert(source, InputMeter::new(now));
                st.capture_started = true;
                if let Some(paused_at) = st.paused_at.remove(&source) {
                    self.receive_event_locked(
                        &mut st,
                        TranscriptEvent::Gap(AudioDiscontinuity {
                            source,
                            stream_epoch: source_epoch,
                            start_time: paused_at,
                            end_time: (monotonic_uptime_seconds() - origin).max(paused_at),
                            cause: DiscontinuityCause::Paused,
                            lost_duration: None,
                        }),
                        source,
                        epoch,
                        source_epoch,
                    );
                }
                let me = Arc::clone(self);
                let worker = tokio::spawn(async move {
                    pipeline
                        .run(|event| me.receive_event(event, source, epoch, source_epoch))
                        .await;
                    if let Some(failure) = pipeline.snapshot().failure {
                        let mut st = me.inner.lock();
                        if Self::accepts_source_locked(&st, epoch, source, source_epoch) {
                            st.desired_running.insert(source, false);
                            me.advance_source_locked(&mut st, source, epoch);
                            me.set_source_failure_locked(&mut st, source, failure, epoch);
                            me.refresh_phase_locked(&mut st, epoch);
                            me.publish_status_locked(
                                &st,
                                me.preparation_stage(&st),
                                me.source_error(&st),
                            );
                            me.launch_source_operation_locked(&mut st, source);
                        }
                    }
                });
                st.workers.insert(source, worker);
                return;
            }
        }

        // A start may acknowledge after pause/stop. Its owner closes it before any
        // newer request starts on this backend.
        ingress.close();
        self.stop_native(source).await;
        recognizer.retire();
        let mut st = self.inner.lock();
        st.ingresses.remove(&source);
        if let Err(error) = result {
            if Self::accepts_source_locked(&st, epoch, source, source_epoch) {
                self.set_source_failure_locked(&mut st, source, error.to_string(), epoch);
            }
        }
    }

    async fn release_source(&self, source: AudioSource) {
        let (ingress, worker, pipeline) = {
            let mut st = self.inner.lock();
            (
                st.ingresses.remove(&source),
                st.workers.remove(&source),
                st.pipelines.remove(&source),
            )
        };
        if let Some(ingress) = ingress {
            ingress.close();
            self.stop_native(source).await;
        }
        if let Some(worker) = worker {
            let _ = worker.await;
        }
        if let Some(pipeline) = pipeline {
            // The pipeline's blocking inference must return before resetting its adapter.
            pipeline.stop();
        }
    }

    async fn stop_native(&self, source: AudioSource) {
        match source {
            AudioSource::LocalUser => self.capture.stop_microphone().await,
            AudioSource::SystemAudio => self.capture.stop_system().await,
        }
    }

    pub fn receive_event(
        &self,
        event: TranscriptEvent,
        source: AudioSource,
        epoch: SessionEpoch,
        source_epoch: SourceEpoch,
    ) {
        let mut st = self.inner.lock();
        self.receive_event_locked(&mut st, event, source, epoch, source_epoch);
    }

    fn receive_event_locked(
        &self,
        st: &mut CoordinatorInner,
        event: TranscriptEvent,
        source: AudioSource,
        epoch: SessionEpoch,
        source_epoch: SourceEpoch,
    ) {
        if !Self::accepts_source_locked(st, epoch, source, source_epoch)
            || st.lifecycle.sources().get(&source) != Some(&SourceStatus::Running)
        {
            return;
        }
        let session_id = st.lifecycle.session_id().map(|id| id.raw_value());

        let (ev_src, ev_ep) = match &event {
            TranscriptEvent::Upsert(s)
            | TranscriptEvent::Insert(s)
            | TranscriptEvent::Update(s)
            | TranscriptEvent::Finalize(s)
            | TranscriptEvent::Revise(s) => (s.source, s.stream_epoch),
            TranscriptEvent::Retract {
                source,
                stream_epoch,
                ..
            } => (*source, *stream_epoch),
            TranscriptEvent::Gap(g) => (g.source, g.stream_epoch),
        };
        if ev_src != source || ev_ep != source_epoch {
            return;
        }

        let revision = match &event {
            TranscriptEvent::Upsert(segment)
            | TranscriptEvent::Insert(segment)
            | TranscriptEvent::Update(segment)
            | TranscriptEvent::Finalize(segment)
            | TranscriptEvent::Revise(segment) => {
                let name = match segment.finality {
                    TranscriptFinality::Final => Some(DiagnosticName::TranscriptFinal),
                    TranscriptFinality::Partial if freely_diag::FREELY_LOG.is_verbose() => {
                        Some(DiagnosticName::TranscriptPartial)
                    }
                    TranscriptFinality::Partial => None,
                };
                name.map(|name| {
                    (
                        name,
                        segment.id.raw_value(),
                        segment.revision,
                        segment.end_time,
                    )
                })
            }
            _ => None,
        };
        let gap_info = match &event {
            TranscriptEvent::Gap(g) => Some((
                g.cause,
                g.dropped_duration(),
                (g.end_time - g.start_time).max(0.0),
            )),
            _ => None,
        };

        #[cfg(feature = "speech-benchmark")]
        let benchmark_event = self
            .benchmark_transcript_observer
            .get()
            .map(|observer| (observer, event.clone()));
        let received_at = monotonic_uptime_seconds();
        let now = (received_at - st.session_origin).max(0.0);
        let update = self.conversation.lock().apply(event, epoch, now);
        if update.result == ReconciliationResult::Accepted {
            #[cfg(feature = "speech-benchmark")]
            if let Some((observer, event)) = benchmark_event {
                observer(event, monotonic_uptime_seconds());
            }
            if let Some((name, seg_id, rev, end_time)) = revision {
                freely_diag::record(
                    name,
                    DiagnosticLevel::Debug,
                    DiagnosticScope {
                        session: session_id,
                        request: None,
                        source: Some(source),
                    },
                    &[
                        (DiagnosticField::SegmentId, DiagnosticValue::id(seg_id)),
                        (DiagnosticField::Revision, DiagnosticValue::int(rev)),
                        (
                            DiagnosticField::Epoch,
                            DiagnosticValue::int(source_epoch.raw_value()),
                        ),
                        (
                            DiagnosticField::CaptureClockSeconds,
                            DiagnosticValue::number(received_at),
                        ),
                        (
                            DiagnosticField::AudioEndSessionSeconds,
                            DiagnosticValue::number(end_time),
                        ),
                    ],
                    None,
                );
            }
            if let Some((cause, dropped, dur)) = gap_info {
                freely_diag::record(
                    DiagnosticName::AudioGap,
                    DiagnosticLevel::Warning,
                    DiagnosticScope {
                        session: session_id,
                        request: None,
                        source: Some(source),
                    },
                    &[
                        (DiagnosticField::Reason, DiagnosticValue::gap_cause(cause)),
                        (
                            DiagnosticField::DroppedSeconds,
                            DiagnosticValue::number(dropped),
                        ),
                    ],
                    Some(dur),
                );
            }
        }

        if update.result == ReconciliationResult::Accepted
            || update.invalidated_context_id.is_some()
        {
            self.apply_conversation_update_locked(st, update, Some(now));
        }
    }

    fn apply_conversation_update_locked(
        &self,
        st: &mut CoordinatorInner,
        update: ConversationUpdate,
        observation_time: Option<f64>,
    ) {
        if st
            .last_question
            .as_ref()
            .is_some_and(|question| update.invalidated_question_ids.contains(&question.id))
        {
            st.last_question = None;
        }
        if let Some(question) = &update.new_question {
            st.last_question = Some(question.clone());
        }

        if let Some(generator) = &st.generation {
            if let Some(context_id) = update.invalidated_context_id {
                generator.context_invalidated(context_id);
            }
            for id in &update.invalidated_question_ids {
                generator.question_invalidated(*id);
            }
            if let Some(now) = observation_time {
                generator.observe_transcript(&update, now);
                if let Some(question) = &update.new_question {
                    if st.preferences.ai.automatic_answers {
                        generator.request(question.clone(), false, false, false);
                    }
                }
            }
        }

        self.slices.transcript.send_if_modified(|slice| {
            if slice.segments == update.segments
                && slice.turns == update.turns
                && slice.context_limited == update.context_limited
                && slice.gaps == update.gaps
                && slice.last_question == st.last_question
            {
                return false;
            }
            slice.segments = update.segments;
            slice.turns = update.turns;
            slice.context_limited = update.context_limited;
            slice.gaps = update.gaps;
            slice.last_question = st.last_question.clone();
            true
        });
    }

    fn start_monitoring_locked(self: &Arc<Self>, st: &mut CoordinatorInner, epoch: SessionEpoch) {
        let me = Arc::clone(self);
        st.monitor_task = Some(tokio::spawn(async move {
            let mut last_summary_check = 0.0;
            loop {
                tokio::time::sleep(Duration::from_millis(100)).await;
                let mut st = me.inner.lock();
                if st.lifecycle.epoch() != epoch {
                    break;
                }
                let metrics = st
                    .pipelines
                    .iter()
                    .filter(|(source, _)| {
                        st.lifecycle.sources().get(source) == Some(&SourceStatus::Running)
                    })
                    .map(|(&source, pipeline)| (source, pipeline.snapshot()))
                    .collect::<HashMap<_, _>>();
                let now = (monotonic_uptime_seconds() - st.session_origin).max(0.0);
                for (source, capture) in &metrics {
                    if let Some(meter) = st.input_meters.get_mut(source) {
                        meter.observe(now, capture.received_frames, capture.peak);
                    }
                }
                if !metrics.is_empty() || !me.slices.source_metrics.borrow().metrics.is_empty() {
                    me.slices
                        .source_metrics
                        .send_replace(SourceMetricsSlice { metrics });
                }

                let input_levels = st.input_levels();
                me.slices.session_status.send_if_modified(|status| {
                    if status.elapsed_seconds as u64 == now as u64
                        && status.input_levels == input_levels
                    {
                        return false;
                    }
                    status.elapsed_seconds = now;
                    status.input_levels = input_levels;
                    true
                });
                if !matches!(
                    st.lifecycle.phase(),
                    SessionPhase::Running | SessionPhase::Recovering
                ) {
                    continue;
                }
                let update = me.conversation.lock().tick(now, Some(epoch));
                me.apply_conversation_update_locked(&mut st, update, Some(now));
                if now - last_summary_check < 1.0 {
                    continue;
                }
                last_summary_check = now;
                if let Some(generator) = &st.generation {
                    generator.compact_if_needed(now);
                }
                let summary_coverage = me
                    .conversation
                    .lock()
                    .rolling_summary()
                    .map(|summary| {
                        let mut coverage = summary
                            .covered_sequence_range
                            .as_ref()
                            .map(|range| format!("Sequences {}–{}", range.start(), range.end()))
                            .unwrap_or_else(|| "Incomplete".to_string());
                        if summary.is_extractive_fallback {
                            coverage.push_str(" · extractive fallback");
                        }
                        coverage
                    })
                    .unwrap_or_else(|| "None".to_string());
                me.slices.transcript.send_if_modified(|slice| {
                    if slice.summary_coverage == summary_coverage {
                        return false;
                    }
                    slice.summary_coverage = summary_coverage;
                    true
                });
            }
        }));
    }

    pub fn answer_now(&self, text: &str, capture_visual: bool, detailed: bool) {
        let st = self.inner.lock();
        if !self.can_request_answer(&st) {
            return;
        }
        let trimmed = text.trim();
        let question = if !trimmed.is_empty() {
            QuestionState::manual(trimmed)
        } else if let Some(last) = &st.last_question {
            last.clone()
        } else {
            let turns = self.slices.transcript.borrow().turns.clone();
            let tail_start = turns.len().saturating_sub(3);
            let latest = &turns[tail_start..];
            if latest.is_empty() && !capture_visual {
                self.slices.session_status.send_modify(|s| {
                    s.error = Some("Type a question or wait for conversation context.".to_string());
                });
                return;
            }
            QuestionState {
                id: freely_core::QuestionId::new(),
                revision: 1,
                supporting_turn_ids: latest.iter().map(|t| t.id).collect(),
                text: if capture_visual {
                    "Explain the selected screen and answer the current conversation question."
                        .to_string()
                } else {
                    "What is the most useful response to the current conversation?".to_string()
                },
                trigger_reason: QuestionTrigger::Manual,
                related_prior_question: None,
                antecedent: None,
                source: None,
            }
        };
        if let Some(g) = &st.generation {
            g.request(question, true, capture_visual, detailed);
        }
    }

    /// Bind an approved frame to the mirrored question for generation-specific Stop.
    pub fn answer_reviewed_screen_question(&self, text: &str, reviewed: VisualSnapshotId) -> bool {
        let trimmed = text.trim();
        let st = self.inner.lock();
        if trimmed.is_empty() || !self.can_request_answer(&st) {
            return false;
        }
        let Some(generation) = &st.generation else {
            return false;
        };
        let mut question = QuestionState::manual(trimmed);
        question.id = QuestionId::from_uuid(reviewed.raw_value());
        generation.request(question, true, true, false);
        true
    }

    pub fn quick_action(&self, action: QuickAction) {
        let st = self.inner.lock();
        if !self.can_request_answer(&st) {
            return;
        }
        let has_finalized_turn = self
            .slices
            .transcript
            .borrow()
            .turns
            .iter()
            .any(|turn| turn.is_final && !turn.text.trim().is_empty());
        if !has_finalized_turn {
            self.slices.session_status.send_modify(|status| {
                status.error = Some(freely_core::insufficient_conversation_context().user_action);
            });
            return;
        }
        let (task, fallback) = match action {
            QuickAction::Hint => (
                ContextTask::Hint,
                "Answer the current conversation question.",
            ),
            QuickAction::Say => (ContextTask::Say, "Suggest what I can say next."),
            QuickAction::Clarify => (
                ContextTask::Clarify,
                "Suggest questions I can ask to clarify.",
            ),
            QuickAction::Summary => {
                let elapsed = (monotonic_uptime_seconds() - st.session_origin).max(0.0);
                let period = MeetingPeriod::trailing(
                    Duration::from_secs_f64(elapsed),
                    Duration::from_secs(300),
                );
                (
                    ContextTask::Summary(period),
                    "Summarize the selected meeting period.",
                )
            }
        };
        let question = match task {
            ContextTask::Clarify | ContextTask::Summary(_) => QuestionState::manual(fallback),
            _ => st
                .last_question
                .clone()
                .unwrap_or_else(|| QuestionState::manual(fallback)),
        };
        if let Some(generator) = &st.generation {
            self.publish_status_locked(&st, None, self.source_error(&st));
            generator.request_quick_action(question, task);
        }
    }

    pub fn cancel_answer(&self) {
        if let Some(generator) = &self.inner.lock().generation {
            generator.cancel_foreground();
        }
    }

    pub fn stop_answer(&self, generation: GenerationId) -> bool {
        self.inner
            .lock()
            .generation
            .as_ref()
            .is_some_and(|generator| generator.stop_answer(generation))
    }

    pub fn can_retry_answer_with_screen(&self, generation: GenerationId) -> bool {
        let st = self.inner.lock();
        matches!(
            st.lifecycle.phase(),
            SessionPhase::Running | SessionPhase::Recovering
        ) && st
            .generation
            .as_ref()
            .is_some_and(|generator| generator.can_retry_with_screen(generation))
    }

    pub fn retry_answer(
        &self,
        generation: GenerationId,
        screen: Option<ScreenIntentToken>,
    ) -> bool {
        self.retry_answer_with_review(generation, screen, None)
    }

    /// Retry the exact failed visual attempt, binding Stop to the newly reviewed frame.
    pub fn retry_reviewed_screen_answer(
        &self,
        generation: GenerationId,
        screen: ScreenIntentToken,
        reviewed: VisualSnapshotId,
    ) -> bool {
        self.retry_answer_with_review(generation, Some(screen), Some(reviewed))
    }

    fn retry_answer_with_review(
        &self,
        generation: GenerationId,
        screen: Option<ScreenIntentToken>,
        reviewed: Option<VisualSnapshotId>,
    ) -> bool {
        let st = self.inner.lock();
        if !self.can_request_answer(&st)
            || screen.is_some_and(|screen| screen.session_epoch != st.lifecycle.epoch())
        {
            return false;
        }
        st.generation.as_ref().is_some_and(|generator| {
            generator.retry_answer(generation, screen.map(|screen| screen.revision), reviewed)
        })
    }

    fn can_request_answer(&self, st: &CoordinatorInner) -> bool {
        if matches!(
            st.lifecycle.phase(),
            SessionPhase::Running | SessionPhase::Recovering
        ) {
            return st.generation.is_some();
        }
        self.slices.session_status.send_modify(|status| {
            status.error = Some(
                "Wait for session preparation, or start/resume a session before asking for an answer."
                    .to_string(),
            );
        });
        false
    }

    pub fn update_context(
        &self,
        profile: Option<UserProfile>,
        notes: String,
        pinned_facts: String,
        style: AnswerStyle,
        language: String,
    ) {
        if let Some(g) = self.inner.lock().generation.clone() {
            g.configure_context(profile, notes, pinned_facts, style, language);
        }
    }

    pub fn update_source_settings(&self, audio: &AudioPreferences) {
        let mut st = self.inner.lock();
        if !matches!(st.speech, SessionSpeech::Local) {
            return;
        }
        let previous = st.preferences.audio.clone();
        let mic_status = st.lifecycle.sources().get(&AudioSource::LocalUser).cloned();
        if !matches!(
            mic_status,
            Some(SourceStatus::Running | SourceStatus::Preparing)
        ) {
            st.preferences.audio.microphone_device_uid = audio.microphone_device_uid.clone();
            st.preferences.audio.microphone_enabled = audio.microphone_enabled;
        }
        let sys_status = st
            .lifecycle
            .sources()
            .get(&AudioSource::SystemAudio)
            .cloned();
        if !matches!(
            sys_status,
            Some(SourceStatus::Running | SourceStatus::Preparing)
        ) {
            st.preferences.audio.system_scope = audio.system_scope;
            st.preferences.audio.application_bundle_id = audio.application_bundle_id.clone();
            st.preferences.audio.system_audio_enabled = audio.system_audio_enabled;
        }
        if previous != st.preferences.audio {
            self.slices.settings.send_modify(|settings| {
                settings.preferences.audio = st.preferences.audio.clone();
            });
        }
    }

    pub fn screen_session_epoch(&self, session: SessionId) -> Option<SessionEpoch> {
        let st = self.inner.lock();
        Self::matches_screen_session(&st, session).then(|| st.lifecycle.epoch())
    }

    fn matches_screen_session(st: &CoordinatorInner, session: SessionId) -> bool {
        st.generation.is_some()
            && st.lifecycle.session_id() == Some(session)
            && matches!(
                st.lifecycle.phase(),
                SessionPhase::Running | SessionPhase::Recovering
            )
    }

    /// Commit a reviewed automatic source only within the session that approved it.
    pub fn commit_owned_automatic_screen(
        &self,
        session: SessionId,
        epoch: SessionEpoch,
        selection: ScreenSelection,
    ) -> bool {
        let mut st = self.inner.lock();
        if !Self::matches_screen_session(&st, session) || st.lifecycle.epoch() != epoch {
            return false;
        }
        let Some(generator) = &st.generation else {
            return false;
        };
        let revision = generator.prepare_screen_selection(Some(selection.clone()));
        if !generator.commit_screen_configuration(revision) {
            return false;
        }
        let revision = generator.prepare_screen_mode(ScreenContextMode::Automatic);
        if !generator.commit_screen_configuration(revision) {
            return false;
        }
        st.selected_screen = Some(selection);
        true
    }

    pub fn prepare_screen_consent(&self, mode: ScreenContextMode) -> ScreenIntentToken {
        let st = self.inner.lock();
        ScreenIntentToken {
            session_epoch: st.lifecycle.epoch(),
            revision: st
                .generation
                .as_ref()
                .map_or(0, |generator| generator.prepare_screen_mode(mode)),
        }
    }

    pub fn prepare_screen_selection(
        &self,
        selection: Option<ScreenSelection>,
    ) -> ScreenIntentToken {
        let mut st = self.inner.lock();
        if st.generation.is_some() || st.lifecycle.phase() == SessionPhase::Idle {
            st.selected_screen = selection.clone();
        }
        ScreenIntentToken {
            session_epoch: st.lifecycle.epoch(),
            revision: st
                .generation
                .as_ref()
                .map_or(0, |generator| generator.prepare_screen_selection(selection)),
        }
    }

    pub fn commit_screen_intent(&self, token: ScreenIntentToken) -> bool {
        let st = self.inner.lock();
        st.lifecycle.epoch() == token.session_epoch
            && st
                .generation
                .as_ref()
                .is_some_and(|generator| generator.commit_screen_configuration(token.revision))
    }

    pub fn set_screen_mode(&self, mode: ScreenContextMode) -> u64 {
        let token = self.prepare_screen_consent(mode);
        self.commit_screen_intent(token);
        token.revision
    }

    pub fn select_screen(&self, selection: Option<ScreenSelection>) -> u64 {
        let token = self.prepare_screen_selection(selection);
        self.commit_screen_intent(token);
        token.revision
    }

    pub fn pin_answer(&self, pinned: bool) {
        if let Some(g) = self.inner.lock().generation.clone() {
            if pinned {
                g.pin();
            } else {
                g.unpin();
            }
        }
    }

    pub fn clear_answer(&self) {
        if let Some(g) = self.inner.lock().generation.clone() {
            g.clear();
        }
    }

    pub fn edit_displayed_answer(&self, generation: GenerationId, edit: AnswerEdit) -> bool {
        let st = self.inner.lock();
        if !matches!(
            st.lifecycle.phase(),
            SessionPhase::Running | SessionPhase::Recovering
        ) {
            return false;
        }
        st.generation
            .as_ref()
            .is_some_and(|generator| generator.edit_displayed_answer(generation, edit))
    }

    pub fn toggle_source(self: &Arc<Self>, source: AudioSource) {
        self.toggle_source_checked(source, None, None);
    }

    /// Commit only the individual transition shown by the meeting controls.
    pub fn toggle_source_if(self: &Arc<Self>, source: AudioSource, was_paused: bool) {
        self.toggle_source_checked(source, Some(was_paused), None);
    }

    pub fn toggle_source_if_current(
        self: &Arc<Self>,
        source: AudioSource,
        was_paused: bool,
        interruption_revision: u64,
    ) {
        self.toggle_source_checked(source, Some(was_paused), Some(interruption_revision));
    }

    fn toggle_source_checked(
        self: &Arc<Self>,
        source: AudioSource,
        was_paused: Option<bool>,
        interruption_revision: Option<u64>,
    ) {
        let mut st = self.inner.lock();
        if interruption_revision.is_some_and(|revision| revision != st.interruption_revision) {
            return;
        }
        let phase = st.lifecycle.phase();
        if !matches!(
            phase,
            SessionPhase::Running | SessionPhase::Recovering | SessionPhase::Paused
        ) {
            return;
        }
        let status = st.lifecycle.sources().get(&source);
        if let Some(was_paused) = was_paused {
            if st.system_paused
                || !matches!(
                    (was_paused, status),
                    (true, Some(SourceStatus::Paused)) | (false, Some(SourceStatus::Running))
                )
            {
                return;
            }
        }
        let running = match status {
            Some(SourceStatus::Running | SourceStatus::Preparing) => false,
            _ => {
                if !Self::source_enabled(&st, source) {
                    return;
                }
                st.system_paused = false;
                st.paused_together.clear();
                st.lifecycle.resume();
                true
            }
        };
        self.request_source_locked(&mut st, source, running);
        if st.desired_running.values().all(|running| !running) {
            st.lifecycle.pause();
            if let Some(generator) = &st.generation {
                generator.cancel_foreground();
            }
        }
        self.publish_status_locked(&st, None, self.source_error(&st));
    }

    /// Retry only a failed, admitted source, preserving the other source's capture and consent.
    pub fn resume_failed_source(self: &Arc<Self>, source: AudioSource) {
        self.resume_failed_source_checked(source, None);
    }

    pub fn resume_failed_source_if_current(
        self: &Arc<Self>,
        source: AudioSource,
        interruption_revision: u64,
    ) {
        self.resume_failed_source_checked(source, Some(interruption_revision));
    }

    fn resume_failed_source_checked(
        self: &Arc<Self>,
        source: AudioSource,
        interruption_revision: Option<u64>,
    ) {
        let mut st = self.inner.lock();
        if interruption_revision.is_some_and(|revision| revision != st.interruption_revision) {
            return;
        }
        if !matches!(
            st.lifecycle.phase(),
            SessionPhase::Running | SessionPhase::Recovering
        ) || !matches!(
            st.lifecycle.sources().get(&source),
            Some(SourceStatus::Failed(_))
        ) || !Self::source_enabled(&st, source)
        {
            return;
        }
        self.request_source_locked(&mut st, source, true);
        self.publish_status_locked(&st, None, self.source_error(&st));
    }

    pub fn pause_or_resume(self: &Arc<Self>) {
        self.toggle_pause(None, None);
    }

    /// Apply a pause control only to the phase the user saw.
    pub fn pause_or_resume_if(self: &Arc<Self>, was_paused: bool) {
        self.toggle_pause(Some(was_paused), None);
    }

    /// A queued Resume must not acknowledge a newer interruption.
    pub fn pause_or_resume_if_current(
        self: &Arc<Self>,
        was_paused: bool,
        interruption_revision: u64,
    ) {
        self.toggle_pause(Some(was_paused), Some(interruption_revision));
    }

    fn toggle_pause(
        self: &Arc<Self>,
        was_paused: Option<bool>,
        interruption_revision: Option<u64>,
    ) {
        let mut st = self.inner.lock();
        if interruption_revision.is_some_and(|revision| revision != st.interruption_revision) {
            return;
        }
        let paused = st.lifecycle.phase() == SessionPhase::Paused;
        if was_paused.is_some_and(|expected| expected != paused) {
            return;
        }
        if matches!(
            st.lifecycle.phase(),
            SessionPhase::Idle | SessionPhase::Stopping
        ) {
            return;
        }
        if paused {
            // A failed source can be the only recovery route. Never unmute an
            // individually paused input to recover a different failed input.
            let mut sources = st.paused_together.clone();
            if sources.is_empty() {
                sources.extend(AudioSource::ALL.into_iter().filter(|source| {
                    matches!(
                        st.lifecycle.sources().get(source),
                        Some(SourceStatus::Failed(_))
                    )
                }));
                if sources.is_empty() {
                    // The user paused every source individually.
                    sources.extend(AudioSource::ALL);
                }
            }
            sources.retain(|&source| Self::source_enabled(&st, source));
            if !sources.is_empty() {
                st.system_paused = false;
                st.paused_together.clear();
                st.lifecycle.resume();
                for source in sources {
                    self.request_source_locked(&mut st, source, true);
                }
            }
        } else {
            self.pause_all_locked(&mut st);
        }
        self.publish_status_locked(&st, None, self.source_error(&st));
    }

    fn pause_all_locked(self: &Arc<Self>, st: &mut CoordinatorInner) {
        if st.lifecycle.phase() == SessionPhase::Preparing {
            let epoch = st.lifecycle.epoch();
            st.lifecycle.ready(epoch);
        }
        // Snapshot before lifecycle.pause changes Running to Paused. Repeated
        // sleep/lock events must retain the first pause's source selection.
        let active: Vec<_> = AudioSource::ALL
            .into_iter()
            .filter(|source| {
                matches!(
                    st.lifecycle.sources().get(source),
                    Some(SourceStatus::Running | SourceStatus::Preparing)
                )
            })
            .collect();
        if !st.lifecycle.pause() {
            return;
        }
        if let Some(generator) = &st.generation {
            generator.cancel_foreground();
        }
        for &source in &active {
            self.request_source_locked(st, source, false);
        }
        st.paused_together = active;
    }

    pub async fn pause_for_system_event(self: &Arc<Self>) {
        let mut status = self.slices.subscribe_session_status();
        let epoch = {
            let mut st = self.inner.lock();
            if matches!(
                st.lifecycle.phase(),
                SessionPhase::Idle | SessionPhase::Stopping
            ) {
                return;
            }
            st.interruption_revision = st.interruption_revision.wrapping_add(1);
            st.system_paused = true;
            self.pause_all_locked(&mut st);
            if st.lifecycle.phase() != SessionPhase::Paused {
                return;
            }
            if let Some(generator) = &st.generation {
                generator.cancel_background_summary();
            }
            self.publish_status_locked(
                &st,
                None,
                Some(
                    "Capture paused for sleep or screen lock. Resume explicitly when ready."
                        .to_string(),
                ),
            );
            st.lifecycle.epoch()
        };
        loop {
            let awaiting_pause = {
                let st = self.inner.lock();
                st.lifecycle.epoch() == epoch
                    && st.lifecycle.phase() == SessionPhase::Paused
                    && !st.source_operations.is_empty()
            };
            if !awaiting_pause || status.changed().await.is_err() {
                break;
            }
        }
        let st = self.inner.lock();
        if st.lifecycle.epoch() == epoch && st.lifecycle.phase() == SessionPhase::Paused {
            self.publish_status_locked(
                &st,
                None,
                Some(
                    "Capture paused for sleep or screen lock. Resume explicitly when ready."
                        .to_string(),
                ),
            );
        }
    }

    pub async fn stop(self: &Arc<Self>) {
        let mut done = {
            let mut st = self.inner.lock();
            if let Some(done) = st.shutdown.as_ref() {
                done.clone()
            } else {
                let session_id = st.lifecycle.session_id().map(|id| id.raw_value());
                let Some(epoch) = st.lifecycle.stop() else {
                    return;
                };
                if let SessionSpeech::Cloud(route) = &st.speech {
                    route.revoke_audio();
                }
                let stop_start = monotonic_uptime_seconds();
                freely_diag::record(
                    DiagnosticName::SessionStopping,
                    DiagnosticLevel::Info,
                    DiagnosticScope {
                        session: session_id,
                        request: None,
                        source: None,
                    },
                    &[],
                    None,
                );
                if let Some(generator) = &st.generation {
                    generator.invalidate_session();
                }
                st.speech = SessionSpeech::Local;
                for source in AudioSource::ALL {
                    self.advance_source_locked(&mut st, source, epoch);
                }
                st.desired_running.clear();
                st.paused_together.clear();
                let microphone = st.source_operations.remove(&AudioSource::LocalUser);
                let system = st.source_operations.remove(&AudioSource::SystemAudio);
                let monitor = st.monitor_task.take();
                if let Some(monitor) = &monitor {
                    monitor.abort();
                }
                let generator = st.generation.take();
                self.publish_status_locked(&st, None, None);
                let (complete, done) = watch::channel(false);
                st.shutdown = Some(done.clone());
                let me = Arc::clone(self);
                tokio::spawn(async move {
                    let release = |source, operation: Option<JoinHandle<()>>| {
                        let me = Arc::clone(&me);
                        async move {
                            if let Some(operation) = operation {
                                let _ = operation.await;
                            }
                            me.release_source(source).await;
                        }
                    };
                    let generation = async {
                        if let Some(generator) = generator {
                            generator.stop().await;
                        } else {
                            me.screen.clear();
                        }
                    };
                    tokio::join!(
                        release(AudioSource::LocalUser, microphone),
                        release(AudioSource::SystemAudio, system),
                        generation,
                    );
                    if let Some(monitor) = monitor {
                        let _ = monitor.await;
                    }
                    let mut st = me.inner.lock();
                    me.conversation.lock().stop(epoch);
                    st.lifecycle.did_stop(epoch);
                    st.paused_at.clear();
                    st.last_question = None;
                    st.selected_screen = None;
                    let stop_clock = monotonic_uptime_seconds();
                    let teardown = (stop_clock - stop_start).max(0.0);
                    me.slices.session_status.send_replace(SessionStatusSlice {
                        capture_started: st.capture_started,
                        teardown_seconds: Some(teardown),
                        ..Default::default()
                    });
                    me.slices
                        .source_metrics
                        .send_replace(SourceMetricsSlice::default());
                    me.slices
                        .transcript
                        .send_replace(TranscriptSlice::default());
                    freely_diag::record(
                        DiagnosticName::SessionStopped,
                        DiagnosticLevel::Info,
                        DiagnosticScope {
                            session: session_id,
                            request: None,
                            source: None,
                        },
                        &[(
                            DiagnosticField::CaptureClockSeconds,
                            DiagnosticValue::number(stop_clock),
                        )],
                        Some(teardown),
                    );
                    complete.send_replace(true);
                });
                done
            }
        };
        let _ = done.wait_for(|done| *done).await;
    }

    fn source_enabled(st: &CoordinatorInner, source: AudioSource) -> bool {
        if !st.speech.admits_audio() {
            return false;
        }
        match source {
            AudioSource::LocalUser => st.preferences.audio.microphone_enabled,
            AudioSource::SystemAudio => st.preferences.audio.system_audio_enabled,
        }
    }

    fn accepts_source(
        &self,
        epoch: SessionEpoch,
        source: AudioSource,
        source_epoch: SourceEpoch,
    ) -> bool {
        Self::accepts_source_locked(&self.inner.lock(), epoch, source, source_epoch)
    }

    fn accepts_source_locked(
        st: &CoordinatorInner,
        epoch: SessionEpoch,
        source: AudioSource,
        source_epoch: SourceEpoch,
    ) -> bool {
        st.lifecycle.accepts(epoch)
            && st.speech.admits_audio()
            && st.desired_running.get(&source) == Some(&true)
            && st.source_epochs[&source] == source_epoch.raw_value()
    }

    fn set_source_failure_locked(
        &self,
        st: &mut CoordinatorInner,
        source: AudioSource,
        message: String,
        epoch: SessionEpoch,
    ) {
        let error = AppError::new(
            AppErrorDomain::Audio,
            AppErrorCategory::Unavailable,
            message.clone(),
            "source_unavailable",
        );
        st.lifecycle
            .set_source(source, SourceStatus::Failed(error), epoch);
        st.input_meters.remove(&source);
        self.slices
            .push_error(format!("{}: {message}", source.label()));
    }

    fn refresh_phase_locked(&self, st: &mut CoordinatorInner, epoch: SessionEpoch) {
        let any_running = st
            .lifecycle
            .sources()
            .values()
            .any(|status| *status == SourceStatus::Running);
        if st.lifecycle.phase() == SessionPhase::Preparing && st.source_operations.is_empty() {
            st.lifecycle.ready(epoch);
            let count = st
                .lifecycle
                .sources()
                .values()
                .filter(|status| **status == SourceStatus::Running)
                .count();
            freely_diag::record(
                DiagnosticName::SessionReady,
                DiagnosticLevel::Info,
                DiagnosticScope {
                    session: st.lifecycle.session_id().map(|id| id.raw_value()),
                    request: None,
                    source: None,
                },
                &[(DiagnosticField::Count, DiagnosticValue::int(count))],
                Some((monotonic_uptime_seconds() - st.session_origin).max(0.0)),
            );
        }
        if any_running && st.lifecycle.phase() == SessionPhase::Recovering {
            st.lifecycle.ready(epoch);
        } else if !any_running && st.source_operations.is_empty() {
            st.lifecycle.recovering(epoch);
        }
    }

    fn source_error(&self, st: &CoordinatorInner) -> Option<String> {
        AudioSource::ALL
            .iter()
            .find_map(|&source| match st.lifecycle.sources().get(&source) {
                Some(SourceStatus::Failed(error)) => {
                    Some(format!("{}: {}", source.label(), error.user_action))
                }
                _ => None,
            })
    }

    fn preparation_stage(&self, st: &CoordinatorInner) -> Option<String> {
        (st.lifecycle.phase() == SessionPhase::Preparing)
            .then(|| "Preparing audio sources".to_string())
    }

    fn publish_status_locked(
        &self,
        st: &CoordinatorInner,
        prep: Option<String>,
        error: Option<String>,
    ) {
        let elapsed = if st.lifecycle.phase() == SessionPhase::Idle {
            0.0
        } else {
            (monotonic_uptime_seconds() - st.session_origin).max(0.0)
        };
        self.slices.session_status.send_replace(SessionStatusSlice {
            session_id: st.lifecycle.session_id().map(|id| id.raw_value()),
            phase: st.lifecycle.phase(),
            capture_started: st.capture_started,
            system_paused: st.system_paused,
            interruption_revision: st.interruption_revision,
            // Source operations stay registered until capture and streaming workers quiesce.
            cloud_speech_revoked: matches!(st.speech, SessionSpeech::Revoked)
                && st.source_operations.is_empty(),
            preparation_stage: prep,
            sources: st.lifecycle.sources().clone(),
            input_levels: st.input_levels(),
            error,
            elapsed_seconds: elapsed,
            teardown_seconds: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_audio::{SpeechStreamFuture, StreamingSpeechIo, StreamingSpeechSource};

    struct UnusedRecognizer;

    impl StreamingSpeechTranscribing for UnusedRecognizer {
        fn open(&self, _: StreamingSpeechSource, _: StreamingSpeechIo) -> SpeechStreamFuture<'_> {
            panic!("the test uses queued PCM without a provider connection")
        }
    }

    #[test]
    fn direct_cloud_revocation_withholds_queued_pcm_before_ingress_close() {
        let route = || {
            CloudSpeechRoute::new(
                CloudSpeechRecipient {
                    provider: "Fixture".into(),
                    region: "Test".into(),
                    endpoint: "https://example.invalid".into(),
                    model_id: "fixture".into(),
                },
                Arc::new(UnusedRecognizer),
            )
        };
        let active = route();
        let ingress = AudioIngress::with_admission(Arc::clone(&active.audio_admission));
        ingress.offer(&[0.5], 16_000.0, 1.0);
        assert!(ingress.snapshot().queued_seconds > 0.0);

        active.revoke_audio();
        drop(active);
        ingress.offer(&[0.75], 16_000.0, 1.01);
        assert_eq!(ingress.snapshot().received_frames, 1);
        assert!(ingress.drain_batch().frames.is_empty());
        assert!(route().admits_audio());
    }
}
