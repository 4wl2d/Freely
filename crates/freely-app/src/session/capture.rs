//! One reconciliation task per input owns every native start, release and retry.
//! A new intent closes ingress and advances that input's epoch immediately.
//! Its existing task finishes cleanup, then reads the latest desired state.

use super::{ActiveCapture, InputMeter, SessionCoordinator, SessionSpeech, SessionState};
use freely_audio::ingress::AudioAdmission;
use freely_audio::{
    monotonic_uptime_seconds, AudioCaptureError, AudioIngress, SourcePipeline, SpeechTranscribing,
    StreamingSpeechTranscribing, LOCAL_QUEUE_SECONDS,
};
use freely_core::{
    AppError, AppErrorCategory, AppErrorDomain, AudioDiscontinuity, AudioSource,
    DiscontinuityCause, ReconciliationResult, SessionEpoch, SessionPhase, SourceEpoch,
    SourceStatus, TranscriptEvent,
};
use freely_diag::{
    DiagnosticField, DiagnosticLevel, DiagnosticName, DiagnosticScope, DiagnosticValue,
};
use freely_storage::{AudioPreferences, SystemAudioScope};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tokio::task::JoinHandle;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemAudioSelection {
    Application { bundle_id: String },
    AllSystemAudio,
}

impl SystemAudioSelection {
    fn from_settings(audio: &AudioPreferences) -> Result<Self, AudioCaptureError> {
        match audio.system_scope {
            SystemAudioScope::AllSystemAudio => Ok(Self::AllSystemAudio),
            SystemAudioScope::Application => audio
                .application_bundle_id
                .as_ref()
                .filter(|id| !id.is_empty())
                .map(|id| Self::Application {
                    bundle_id: id.clone(),
                })
                .ok_or(AudioCaptureError::NoApplication),
        }
    }
}

/// A native capture implementation must tolerate stop after a failed start.
/// The two inputs may run concurrently. Starts for the same input never overlap.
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

enum SourceRecognizer {
    Local(Arc<dyn SpeechTranscribing>),
    Cloud {
        transcriber: Arc<dyn StreamingSpeechTranscribing>,
        admission: AudioAdmission,
    },
}

impl SourceRecognizer {
    // Pair each cloud adapter with the same revocation check as its route.
    fn ingress(&self) -> AudioIngress {
        match self {
            Self::Local(_) => AudioIngress::new(LOCAL_QUEUE_SECONDS),
            Self::Cloud { admission, .. } => AudioIngress::with_admission(Arc::clone(admission)),
        }
    }

    fn retire(self) {
        if let Self::Local(transcriber) = self {
            transcriber.stop();
        }
    }
}

impl SessionCoordinator {
    /// An operation owns the old capture until both native and inference work quiesce.
    /// Later requests update its desired epoch and let the same owner finish cleanup.
    pub(super) fn request_source_locked(
        self: &Arc<Self>,
        st: &mut SessionState,
        source: AudioSource,
        running: bool,
    ) {
        let epoch = st.lifecycle.epoch();
        st.source_mut(source).desired_running = running;
        self.retire_source_locked(st, source, epoch, true);
        if !running {
            let elapsed = (monotonic_uptime_seconds() - st.session_origin).max(0.0);
            st.source_mut(source).paused_at.get_or_insert(elapsed);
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

    /// Retire a source that failed or whose meeting ended, together with the
    /// words that its recognizer had not finished.
    pub(super) fn advance_source_locked(
        &self,
        st: &mut SessionState,
        source: AudioSource,
        epoch: SessionEpoch,
    ) {
        self.retire_source_locked(st, source, epoch, false);
    }

    fn retire_source_locked(
        &self,
        st: &mut SessionState,
        source: AudioSource,
        epoch: SessionEpoch,
        keep_live_words: bool,
    ) {
        let capture = st.source_mut(source);
        capture.epoch = SourceEpoch::new(capture.epoch.raw_value().wrapping_add(1));
        if let Some(ingress) = &capture.ingress {
            ingress.close();
        }
        if let Some(active) = &capture.active {
            active
                .pipeline
                .cancel_token()
                .store(true, Ordering::Release);
        }
        let mut conversation = self.conversation.lock();
        let update = if keep_live_words {
            conversation.pause_source_epoch(capture.epoch, source, epoch)
        } else {
            conversation.set_source_epoch(capture.epoch, source, epoch)
        };
        drop(conversation);
        if update.result == ReconciliationResult::Accepted {
            // Publish retirements even while paused, without triggering new
            // automatic requests while a capture source is being torn down.
            self.apply_conversation_update_locked(st, update, None);
        }
    }

    fn launch_source_operation_locked(
        self: &Arc<Self>,
        st: &mut SessionState,
        source: AudioSource,
    ) {
        let epoch = st.lifecycle.epoch();
        st.source_mut(source).operation.get_or_insert_with(|| {
            let me = Arc::clone(self);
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
                let capture = &st.sources[&source];
                (capture.epoch, capture.desired_running)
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
                        if st.accepts_source(epoch, source, source_epoch) {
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
            if st.sources[&source].epoch != source_epoch {
                continue;
            }
            st.source_mut(source).operation = None;
            self.refresh_phase_locked(&mut st, epoch);
            self.publish_status_locked(&st);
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
            if !st.accepts_source(epoch, source, source_epoch) {
                return None;
            }
            match &st.speech {
                SessionSpeech::Cloud(route) => {
                    return Some(Ok(SourceRecognizer::Cloud {
                        transcriber: Arc::clone(&route.recognizer),
                        admission: Arc::clone(&route.audio_admission),
                    }));
                }
                SessionSpeech::Revoked => return None,
                SessionSpeech::Local => {}
            }
        }

        // Both capture sources acquire adapters from one session-owned local model.
        let _acquisition = self.transcriber_acquisition.lock().await;
        if self
            .inner
            .lock()
            .accepts_source(epoch, source, source_epoch)
        {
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
        let (ingress, audio) = {
            let mut st = self.inner.lock();
            if !st.accepts_source(epoch, source, source_epoch) {
                // Stopping a local model may block. Keep the session responsive.
                drop(st);
                recognizer.retire();
                return;
            }
            let ingress = Arc::new(recognizer.ingress());
            st.source_mut(source).ingress = Some(Arc::clone(&ingress));
            (ingress, st.preferences.audio.clone())
        };
        let result = match source {
            AudioSource::LocalUser => {
                self.capture
                    .start_microphone(audio.microphone_device_uid, Arc::clone(&ingress))
                    .await
            }
            AudioSource::SystemAudio => match SystemAudioSelection::from_settings(&audio) {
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
            if result.is_ok() && st.accepts_source(epoch, source, source_epoch) {
                self.attach_pipeline(&mut st, source, epoch, source_epoch, ingress, recognizer);
                return;
            }
        }

        // A start may acknowledge after pause/stop. Its owner closes it before any
        // newer request starts on this backend.
        ingress.close();
        self.stop_native(source).await;
        recognizer.retire();
        let mut st = self.inner.lock();
        st.source_mut(source).ingress = None;
        if let Err(error) = result {
            if st.accepts_source(epoch, source, source_epoch) {
                self.set_source_failure_locked(&mut st, source, error.to_string(), epoch);
            }
        }
    }

    fn attach_pipeline(
        self: &Arc<Self>,
        st: &mut SessionState,
        source: AudioSource,
        epoch: SessionEpoch,
        source_epoch: SourceEpoch,
        ingress: Arc<AudioIngress>,
        recognizer: SourceRecognizer,
    ) {
        let session_id = st
            .lifecycle
            .session_id()
            .expect("active meeting")
            .raw_value();
        let origin = st.session_origin;
        let pipeline = Arc::new(match recognizer {
            SourceRecognizer::Local(transcriber) => SourcePipeline::new(
                source,
                source_epoch,
                ingress,
                transcriber,
                origin,
                Some(session_id),
            ),
            SourceRecognizer::Cloud { transcriber, .. } => SourcePipeline::new_streaming(
                source,
                source_epoch,
                ingress,
                transcriber,
                origin,
                Some(session_id),
            ),
        });
        st.lifecycle
            .set_source(source, SourceStatus::Running, epoch);
        let now = (monotonic_uptime_seconds() - origin).max(0.0);
        st.capture_started = true;
        if let Some(paused_at) = st.source_mut(source).paused_at.take() {
            self.receive_event_locked(
                st,
                TranscriptEvent::Gap(AudioDiscontinuity {
                    source,
                    stream_epoch: source_epoch,
                    start_time: paused_at,
                    end_time: now.max(paused_at),
                    cause: DiscontinuityCause::Paused,
                    lost_duration: None,
                }),
                source,
                epoch,
                source_epoch,
            );
        }
        let me = Arc::clone(self);
        let worker_pipeline = Arc::clone(&pipeline);
        let worker = tokio::spawn(async move {
            worker_pipeline
                .run(|event| me.receive_event(event, source, epoch, source_epoch))
                .await;
            if let Some(failure) = worker_pipeline.snapshot().failure {
                me.pipeline_failed(source, epoch, source_epoch, failure);
            }
        });
        st.source_mut(source).active = Some(ActiveCapture {
            pipeline,
            worker,
            meter: InputMeter::new(now),
        });
    }

    fn pipeline_failed(
        self: &Arc<Self>,
        source: AudioSource,
        epoch: SessionEpoch,
        source_epoch: SourceEpoch,
        failure: String,
    ) {
        let mut st = self.inner.lock();
        if !st.accepts_source(epoch, source, source_epoch) {
            return;
        }
        self.advance_source_locked(&mut st, source, epoch);
        self.set_source_failure_locked(&mut st, source, failure, epoch);
        self.refresh_phase_locked(&mut st, epoch);
        self.publish_status_locked(&st);
        self.launch_source_operation_locked(&mut st, source);
    }

    pub(super) async fn quiesce_source(
        &self,
        source: AudioSource,
        operation: Option<JoinHandle<()>>,
    ) {
        if let Some(operation) = operation {
            let _ = operation.await;
        }
        self.release_source(source).await;
    }

    async fn release_source(&self, source: AudioSource) {
        let (ingress, active) = {
            let mut st = self.inner.lock();
            let capture = st.source_mut(source);
            (capture.ingress.take(), capture.active.take())
        };
        if let Some(ingress) = ingress {
            ingress.close();
            self.stop_native(source).await;
        }
        if let Some(active) = active {
            // Blocking inference must return before resetting its adapter.
            let _ = active.worker.await;
            active.pipeline.stop();
        }
    }

    async fn stop_native(&self, source: AudioSource) {
        match source {
            AudioSource::LocalUser => self.capture.stop_microphone().await,
            AudioSource::SystemAudio => self.capture.stop_system().await,
        }
    }

    fn set_source_failure_locked(
        &self,
        st: &mut SessionState,
        source: AudioSource,
        message: String,
        epoch: SessionEpoch,
    ) {
        // Startup failures and runtime failures both require explicit retry.
        // A failed input must not keep the meeting running when its peer pauses.
        st.source_mut(source).desired_running = false;
        let error = AppError::new(
            AppErrorDomain::Audio,
            AppErrorCategory::Unavailable,
            message.clone(),
            "source_unavailable",
        );
        st.lifecycle
            .set_source(source, SourceStatus::Failed(error), epoch);
        self.slices
            .push_error(format!("{}: {message}", source.label()));
    }

    fn refresh_phase_locked(&self, st: &mut SessionState, epoch: SessionEpoch) {
        let running = st
            .lifecycle
            .sources()
            .values()
            .filter(|status| **status == SourceStatus::Running)
            .count();
        let settled = !st.has_source_operations();
        if st.lifecycle.phase() == SessionPhase::Preparing && settled {
            st.lifecycle.ready(epoch);
            freely_diag::record(
                DiagnosticName::SessionReady,
                DiagnosticLevel::Info,
                DiagnosticScope {
                    session: st.lifecycle.session_id().map(|id| id.raw_value()),
                    request: None,
                    source: None,
                },
                &[(DiagnosticField::Count, DiagnosticValue::int(running))],
                Some((monotonic_uptime_seconds() - st.session_origin).max(0.0)),
            );
        }
        if running > 0 && st.lifecycle.phase() == SessionPhase::Recovering {
            st.lifecycle.ready(epoch);
        } else if running == 0 && settled {
            st.lifecycle.recovering(epoch);
        }
    }
}
