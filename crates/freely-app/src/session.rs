//! Coordinate a meeting without owning any UI. Native hosts supply capture,
//! speech and answer adapters. The session owns their lifetime and publishes
//! snapshots through [`AppStateSlices`].
//!
//! Use the session epoch to reject callbacks from an earlier meeting. Each
//! source also has an epoch because either input can restart independently.

mod answers;
mod capture;
mod cloud_speech;
mod controls;
mod transcript;

pub use answers::{QuickAction, ScreenIntentToken};
pub use capture::{AudioCaptureBackend, SystemAudioSelection, TranscriberFactory};
pub use cloud_speech::{CloudSpeechGrant, CloudSpeechRecipient, CloudSpeechRoute};

use self::cloud_speech::SessionSpeech;
use crate::generation::{GenerationCoordinator, ScreenCapturing, ScreenSelection};
use crate::input_meter::{AudioInputLevel, InputMeter};
use crate::slices::{
    AnswerSlice, AppStateSlices, SessionStatusSlice, SourceMetricsSlice, TranscriptSlice,
};
use freely_audio::{monotonic_uptime_seconds, AudioIngress, SourcePipeline};
use freely_core::{
    AudioSource, ConversationEngine, QuestionState, SessionEpoch, SessionId, SessionLifecycle,
    SessionPhase, SourceEpoch, SourceStatus,
};
use freely_diag::{
    DiagnosticField, DiagnosticLevel, DiagnosticName, DiagnosticScope, DiagnosticValue,
};
use freely_llm::{LlmProviding, SharedRequestBudget};
use freely_storage::{AiPreferences, AppPreferences};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
#[cfg(feature = "speech-benchmark")]
use std::sync::OnceLock;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use uuid::Uuid;

/// Build an answer provider only for meetings that request answers.
pub type ProviderFactory = Arc<
    dyn Fn(&AiPreferences, Arc<SharedRequestBudget>, bool) -> Arc<dyn LlmProviding> + Send + Sync,
>;

/// A source can own ingress during native startup. The pipeline and meter
/// exist together only after capture starts successfully.
#[derive(Default)]
struct CaptureSource {
    epoch: SourceEpoch,
    desired_running: bool,
    paused_at: Option<f64>,
    operation: Option<JoinHandle<()>>,
    ingress: Option<Arc<AudioIngress>>,
    active: Option<ActiveCapture>,
}

struct ActiveCapture {
    pipeline: Arc<SourcePipeline>,
    worker: JoinHandle<()>,
    meter: InputMeter,
}

struct SessionState {
    lifecycle: SessionLifecycle,
    capture_started: bool,
    system_paused: bool,
    interruption_revision: u64,
    preferences: AppPreferences,
    speech: SessionSpeech,
    sources: HashMap<AudioSource, CaptureSource>,
    paused_together: Vec<AudioSource>,
    monitor_task: Option<JoinHandle<()>>,
    shutdown: Option<watch::Receiver<bool>>,
    generation: Option<Arc<GenerationCoordinator>>,
    session_origin: f64,
    selected_screen: Option<ScreenSelection>,
    last_question: Option<QuestionState>,
}

impl SessionState {
    fn source_mut(&mut self, source: AudioSource) -> &mut CaptureSource {
        self.sources
            .get_mut(&source)
            .expect("both sources are registered")
    }

    fn has_source_operations(&self) -> bool {
        self.sources
            .values()
            .any(|source| source.operation.is_some())
    }

    fn input_levels(&self) -> HashMap<AudioSource, AudioInputLevel> {
        self.sources
            .iter()
            .filter_map(|(&source, capture)| {
                if !capture.desired_running
                    || self.lifecycle.sources().get(&source) != Some(&SourceStatus::Running)
                {
                    return None;
                }
                Some((source, capture.active.as_ref()?.meter.displayed()))
            })
            .collect()
    }

    fn source_enabled(&self, source: AudioSource) -> bool {
        self.speech.admits_audio()
            && match source {
                AudioSource::LocalUser => self.preferences.audio.microphone_enabled,
                AudioSource::SystemAudio => self.preferences.audio.system_audio_enabled,
            }
    }

    fn accepts_source(
        &self,
        epoch: SessionEpoch,
        source: AudioSource,
        source_epoch: SourceEpoch,
    ) -> bool {
        let capture = &self.sources[&source];
        self.lifecycle.accepts(epoch)
            && self.speech.admits_audio()
            && capture.desired_running
            && capture.epoch == source_epoch
    }

    fn source_error(&self) -> Option<String> {
        AudioSource::ALL
            .iter()
            .find_map(|&source| match self.lifecycle.sources().get(&source) {
                Some(SourceStatus::Failed(error)) => {
                    Some(format!("{}: {}", source.label(), error.user_action))
                }
                _ => None,
            })
    }

    fn status_error(&self) -> Option<String> {
        match self.lifecycle.phase() {
            SessionPhase::Stopping => None,
            SessionPhase::Paused if self.system_paused => Some(
                "Capture paused for sleep or screen lock. Resume explicitly when ready.".into(),
            ),
            _ => self.source_error(),
        }
    }
}

/// Receives a transcript event and its acceptance time in parent-process uptime seconds.
#[cfg(feature = "speech-benchmark")]
pub type BenchmarkTranscriptObserver = dyn Fn(freely_core::TranscriptEvent, f64) + Send + Sync;

/// Owns a meeting from preparation through source and provider cleanup.
/// Call [`Self::stop`] before dropping the last host reference.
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
    inner: Mutex<SessionState>,
}

impl SessionCoordinator {
    pub fn new(
        slices: Arc<AppStateSlices>,
        capture: Arc<dyn AudioCaptureBackend>,
        screen: Arc<dyn ScreenCapturing>,
        rate_budget: Arc<SharedRequestBudget>,
        make_transcriber: TranscriberFactory,
        make_provider: ProviderFactory,
    ) -> Arc<Self> {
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
            inner: Mutex::new(SessionState {
                lifecycle: SessionLifecycle::new(),
                capture_started: false,
                system_paused: false,
                interruption_revision: 0,
                preferences: AppPreferences::default(),
                speech: SessionSpeech::Local,
                sources: AudioSource::ALL
                    .into_iter()
                    .map(|source| (source, CaptureSource::default()))
                    .collect(),
                paused_together: Vec::new(),
                monitor_task: None,
                shutdown: None,
                generation: None,
                session_origin: 0.0,
                selected_screen: None,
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
        self.inner.lock().sources[&source].epoch
    }

    pub fn owned_task_count(&self) -> usize {
        let st = self.inner.lock();
        let source_tasks = st
            .sources
            .values()
            .map(|capture| {
                usize::from(capture.active.is_some()) + usize::from(capture.operation.is_some())
            })
            .sum::<usize>();
        source_tasks
            + usize::from(st.monitor_task.is_some())
            + usize::from(st.shutdown.as_ref().is_some_and(|done| !*done.borrow()))
            + st.generation.as_ref().map_or(0, |g| g.owned_task_count())
    }

    /// Start local transcription using the provided settings for this meeting.
    /// Transcription-only sessions never construct an answer provider.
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

    /// Consume a single-use grant only if the confirmed sources still match.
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
            .is_some_and(|grant| !grant.matches(&preferences.audio))
        {
            self.slices.session_status.send_modify(|status| {
                status.error =
                    Some("Confirm cloud transcription again for the current audio sources.".into());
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
        st.speech = grant.map_or(SessionSpeech::Local, CloudSpeechGrant::into_speech);
        st.session_origin = monotonic_uptime_seconds();
        st.last_question = None;
        if st.shutdown.take().is_some() {
            self.slices.answer.send_replace(AnswerSlice::default());
        }
        self.conversation.lock().begin(
            session_id,
            epoch,
            st.preferences.ai.local_speech_triggers_answers,
        );
        // Selecting transcription only must not open credentials for a saved connection.
        st.generation = if transcription_only {
            st.selected_screen = None;
            None
        } else {
            Some(self.create_generation(
                &st,
                session_id,
                session_notes,
                pinned_facts,
                use_grok_build,
            ))
        };
        self.slices.settings.send_modify(|settings| {
            settings.preferences = st.preferences.clone();
        });
        Self::trace_started(&st, session_id);
        for source in AudioSource::ALL {
            if st.source_enabled(source) {
                self.request_source_locked(&mut st, source, true);
            } else {
                st.lifecycle
                    .set_source(source, SourceStatus::Stopped, epoch);
            }
        }
        self.start_monitoring_locked(&mut st, epoch);
        self.publish_status_locked(&st);
        true
    }

    fn create_generation(
        &self,
        st: &SessionState,
        session_id: SessionId,
        session_notes: String,
        pinned_facts: String,
        use_grok_build: bool,
    ) -> Arc<GenerationCoordinator> {
        let ai = &st.preferences.ai;
        self.rate_budget.configure(ai.requests_per_minute);
        let provider = (self.make_provider)(ai, Arc::clone(&self.rate_budget), use_grok_build);
        let generator = GenerationCoordinator::new(
            Arc::clone(&self.conversation),
            Arc::clone(&self.screen),
            provider,
            Arc::clone(&self.rate_budget),
            Arc::clone(&self.slices),
            st.lifecycle.epoch(),
            session_id,
            st.session_origin,
            ai.clone(),
            st.selected_screen.clone(),
        );
        generator.configure_context(
            st.preferences.selected_profile().cloned(),
            session_notes,
            pinned_facts,
            ai.answer_style,
            ai.answer_language.clone(),
        );
        generator
    }

    fn trace_started(st: &SessionState, session_id: SessionId) {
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
                    DiagnosticValue::int(st.lifecycle.epoch().raw_value()),
                ),
                (
                    DiagnosticField::TranscriptionOnly,
                    DiagnosticValue::flag(st.generation.is_none()),
                ),
                (
                    DiagnosticField::CaptureClockSeconds,
                    DiagnosticValue::number(st.session_origin),
                ),
            ],
            None,
        );
    }

    /// Stopping advances the epoch synchronously. Any caller can await the
    /// same teardown without becoming its owner or aborting it on cancellation.
    pub async fn stop(self: &Arc<Self>) {
        let mut done = {
            let mut st = self.inner.lock();
            if let Some(done) = &st.shutdown {
                done.clone()
            } else {
                let Some(done) = self.begin_shutdown(&mut st) else {
                    return;
                };
                done
            }
        };
        let _ = done.wait_for(|done| *done).await;
    }

    fn begin_shutdown(self: &Arc<Self>, st: &mut SessionState) -> Option<watch::Receiver<bool>> {
        let session_id = st.lifecycle.session_id().map(|id| id.raw_value());
        let epoch = st.lifecycle.stop()?;
        st.speech.revoke();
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
            st.source_mut(source).desired_running = false;
            self.advance_source_locked(st, source, epoch);
        }
        st.paused_together.clear();
        let microphone = st.source_mut(AudioSource::LocalUser).operation.take();
        let system = st.source_mut(AudioSource::SystemAudio).operation.take();
        let monitor = st.monitor_task.take();
        if let Some(monitor) = &monitor {
            monitor.abort();
        }
        let generator = st.generation.take();
        self.publish_status_locked(st);

        let (complete, done) = watch::channel(false);
        st.shutdown = Some(done.clone());
        let me = Arc::clone(self);
        tokio::spawn(async move {
            let generation = async {
                if let Some(generator) = generator {
                    generator.stop().await;
                } else {
                    me.screen.clear();
                }
            };
            tokio::join!(
                me.quiesce_source(AudioSource::LocalUser, microphone),
                me.quiesce_source(AudioSource::SystemAudio, system),
                generation,
            );
            if let Some(monitor) = monitor {
                let _ = monitor.await;
            }
            me.finish_shutdown(epoch, session_id, stop_start, complete);
        });
        Some(done)
    }

    fn finish_shutdown(
        &self,
        epoch: SessionEpoch,
        session_id: Option<Uuid>,
        stop_start: f64,
        complete: watch::Sender<bool>,
    ) {
        let mut st = self.inner.lock();
        self.conversation.lock().stop(epoch);
        st.lifecycle.did_stop(epoch);
        for source in st.sources.values_mut() {
            source.paused_at = None;
        }
        st.last_question = None;
        st.selected_screen = None;
        let stop_clock = monotonic_uptime_seconds();
        let teardown = (stop_clock - stop_start).max(0.0);
        self.slices.session_status.send_replace(SessionStatusSlice {
            capture_started: st.capture_started,
            teardown_seconds: Some(teardown),
            ..Default::default()
        });
        self.slices
            .source_metrics
            .send_replace(SourceMetricsSlice::default());
        self.slices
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
    }

    fn publish_status_locked(&self, st: &SessionState) {
        let prep = (st.lifecycle.phase() == SessionPhase::Preparing)
            .then(|| "Preparing audio sources".to_string());
        let elapsed = if st.lifecycle.phase() == SessionPhase::Idle {
            0.0
        } else {
            (monotonic_uptime_seconds() - st.session_origin).max(0.0)
        };
        let next = SessionStatusSlice {
            session_id: st.lifecycle.session_id().map(|id| id.raw_value()),
            phase: st.lifecycle.phase(),
            capture_started: st.capture_started,
            system_paused: st.system_paused,
            interruption_revision: st.interruption_revision,
            // Source operations stay registered until capture and streaming workers quiesce.
            cloud_speech_revoked: matches!(st.speech, SessionSpeech::Revoked)
                && !st.has_source_operations(),
            refusal_revision: 0,
            preparation_stage: prep,
            sources: st.lifecycle.sources().clone(),
            input_levels: st.input_levels(),
            error: st.status_error(),
            elapsed_seconds: elapsed,
            teardown_seconds: None,
        };
        // Refusals are counted in the published status itself, and a caller
        // may count one at any moment. Keeping the count under the channel's
        // own lock means none is lost between a read and a replace.
        self.slices.session_status.send_modify(|status| {
            *status = SessionStatusSlice {
                refusal_revision: status.refusal_revision,
                ..next
            };
        });
    }
}
