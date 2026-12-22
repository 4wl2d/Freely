//! One capture source per session epoch. Both recognition paths drain the same
//! ordered capture timeline and retire their resources when the run future ends.
//! Local decoding lives in `windowed` and cloud transports use `streaming`.

use crate::ingress::AudioIngress;
use freely_core::{
    AudioDiscontinuity, AudioSource, DiscontinuityCause, SourceEpoch, TranscriptEvent,
};
use freely_diag::{
    DiagnosticField, DiagnosticLevel, DiagnosticName, DiagnosticScope, DiagnosticValue,
};
use freely_stt::CloudSpeechError;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use tokio::sync::Notify;
use uuid::Uuid;

mod capture;

/// What a source reports when its transcription stopped. The panels look
/// these up to show them in the user's language.
pub const STREAMING_FAILED: &str =
    "Streaming transcription failed. Resume this source to reconnect.";
pub const LOCAL_DECODER_FAILED: &str =
    "Local transcription failed. Resume this source to reload its decoder.";

mod streaming;
mod transcriber;
mod windowed;

pub use streaming::{
    SpeechStreamFuture, StreamingSpeechInput, StreamingSpeechIo, StreamingSpeechOutput,
    StreamingSpeechSource, StreamingSpeechTranscribing,
};
#[cfg(feature = "speech-benchmark")]
pub use transcriber::BenchmarkDecodeTiming;
pub use transcriber::{SpeechTranscribing, WorkerTranscriberAdapter};

const CAPTURE_POLL_INTERVAL: Duration = Duration::from_millis(20);

static MONOTONIC_EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Process-local clock shared by native capture and session orchestration.
/// The positive offset leaves room for pre-roll before the first clock read.
/// Subtract the session origin before comparing against transcript timestamps.
pub fn monotonic_uptime_seconds() -> f64 {
    MONOTONIC_EPOCH.elapsed().as_secs_f64() + 1_000.0
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceProcessingMetrics {
    pub source: AudioSource,
    /// Audio still waiting in the producer ring.
    pub queued_seconds: f64,
    /// Audio drained from the ring and still being processed by the consumer.
    pub retained_batch_seconds: f64,
    pub dropped_seconds: f64,
    pub received_frames: u64,
    pub peak: f32,
    pub sample_rate: f64,
    /// Unique window coverage. Repeated partials only add newly covered samples.
    pub analysis_seconds: f64,
    pub processing_seconds: f64,
    pub real_time_factor: f64,
    pub last_inference_seconds: f64,
    /// Longest wait from submission through result delivery, including the shared worker queue.
    pub max_inference_seconds: f64,
    /// Partial decodes still running when the next capture update was due.
    pub deferred_partials: u64,
    /// Seconds from the end of the represented window to a partial result.
    pub window_processing_delay: Option<f64>,
    /// Seconds from the last detected speech to a final result.
    pub finalization_latency: Option<f64>,
    pub last_audio_at: Option<f64>,
    pub failure: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cloud_failure: Option<CloudSpeechError>,
}

impl SourceProcessingMetrics {
    pub fn new(source: AudioSource) -> Self {
        Self {
            source,
            queued_seconds: 0.0,
            retained_batch_seconds: 0.0,
            dropped_seconds: 0.0,
            received_frames: 0,
            peak: 0.0,
            sample_rate: 0.0,
            analysis_seconds: 0.0,
            processing_seconds: 0.0,
            real_time_factor: 0.0,
            last_inference_seconds: 0.0,
            max_inference_seconds: 0.0,
            deferred_partials: 0,
            window_processing_delay: None,
            finalization_latency: None,
            last_audio_at: None,
            failure: None,
            cloud_failure: None,
        }
    }
}

struct PipelineInner {
    metrics: SourceProcessingMetrics,
    state: PipelineState,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PipelineState {
    Ready,
    Running,
    Stopped,
}

enum Recognizer {
    Windowed(Arc<dyn SpeechTranscribing>),
    Streaming {
        transcriber: Arc<dyn StreamingSpeechTranscribing>,
        finalize: Notify,
    },
}

/// A single-use source. Each new capture epoch gets a fresh ingress and recognizer.
pub struct SourcePipeline {
    pub source: AudioSource,
    pub stream_epoch: SourceEpoch,
    pub ingress: Arc<AudioIngress>,
    recognizer: Recognizer,
    session_origin: f64,
    session_id: Option<Uuid>,
    cancelled: Arc<AtomicBool>,
    inner: Mutex<PipelineInner>,
}

// Tokio can drop a pending task without returning from its last await. Make this
// the one exit path for completion, errors and cancellation of either recognizer.
struct RunningPipeline<'a>(&'a SourcePipeline);

// Revoking an admission closes ingress even if the owner's cancellation
// signal has not yet reached an in-flight provider request.
fn source_is_cancelled(cancelled: &AtomicBool, ingress: &AudioIngress) -> bool {
    cancelled.load(Ordering::Acquire) || !ingress.is_accepting()
}

impl Drop for RunningPipeline<'_> {
    fn drop(&mut self) {
        self.0.stop();
    }
}

/// Capture admission can close while a decoder or a network write is blocked.
enum CaptureStop {
    Closed,
    Failed(String),
}

impl SourcePipeline {
    async fn wait_for_capture_stop(&self) -> CaptureStop {
        loop {
            if self.is_cancelled() {
                return CaptureStop::Closed;
            }
            if let Some(failure) = self.ingress.snapshot().failure {
                return CaptureStop::Failed(failure);
            }
            tokio::time::sleep(CAPTURE_POLL_INTERVAL).await;
        }
    }
    pub fn new(
        source: AudioSource,
        stream_epoch: SourceEpoch,
        ingress: Arc<AudioIngress>,
        transcriber: Arc<dyn SpeechTranscribing>,
        session_origin: f64,
        session_id: Option<Uuid>,
    ) -> Self {
        Self::with_recognizer(
            source,
            stream_epoch,
            ingress,
            Recognizer::Windowed(transcriber),
            session_origin,
            session_id,
        )
    }

    /// The session owner must authorize the streaming destination before starting this pipeline.
    pub fn new_streaming(
        source: AudioSource,
        stream_epoch: SourceEpoch,
        ingress: Arc<AudioIngress>,
        transcriber: Arc<dyn StreamingSpeechTranscribing>,
        session_origin: f64,
        session_id: Option<Uuid>,
    ) -> Self {
        Self::with_recognizer(
            source,
            stream_epoch,
            ingress,
            Recognizer::Streaming {
                transcriber,
                finalize: Notify::new(),
            },
            session_origin,
            session_id,
        )
    }

    fn with_recognizer(
        source: AudioSource,
        stream_epoch: SourceEpoch,
        ingress: Arc<AudioIngress>,
        recognizer: Recognizer,
        session_origin: f64,
        session_id: Option<Uuid>,
    ) -> Self {
        Self {
            source,
            stream_epoch,
            ingress,
            recognizer,
            session_origin,
            session_id,
            cancelled: Arc::new(AtomicBool::new(false)),
            inner: Mutex::new(PipelineInner {
                metrics: SourceProcessingMetrics::new(source),
                state: PipelineState::Ready,
            }),
        }
    }

    pub fn cancel_token(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancelled)
    }

    /// Requests finalization after the currently buffered capture has been sent.
    /// Returns false when the source has stopped or uses local VAD/windowing.
    pub fn finalize_utterance(&self) -> bool {
        let Recognizer::Streaming { finalize, .. } = &self.recognizer else {
            return false;
        };
        if self.is_cancelled() {
            return false;
        }
        finalize.notify_one();
        true
    }

    pub fn snapshot(&self) -> SourceProcessingMetrics {
        let mut metrics = self.inner.lock().metrics.clone();
        let capture = self.ingress.snapshot();
        metrics.queued_seconds = capture.queued_seconds;
        metrics.dropped_seconds = capture.dropped_seconds;
        metrics.received_frames = capture.received_frames;
        metrics.peak = capture.peak;
        metrics
    }

    fn elapsed(&self) -> f64 {
        monotonic_uptime_seconds() - self.session_origin
    }

    fn is_cancelled(&self) -> bool {
        source_is_cancelled(&self.cancelled, &self.ingress)
    }

    /// Drive the sole consumer of this source. Repeated starts cannot open
    /// another cloud connection or race a second decoder against the first.
    pub async fn run<F>(&self, mut on_event: F)
    where
        F: FnMut(TranscriptEvent) + Send,
    {
        {
            let mut inner = self.inner.lock();
            if inner.state != PipelineState::Ready {
                return;
            }
            inner.state = PipelineState::Running;
        }
        let _run = RunningPipeline(self);
        if self.is_cancelled() {
            return;
        }
        match &self.recognizer {
            Recognizer::Windowed(transcriber) => {
                self.run_windowed(transcriber, &mut on_event).await;
            }
            Recognizer::Streaming {
                transcriber,
                finalize,
            } => {
                self.run_streaming(transcriber.as_ref(), finalize, &mut on_event)
                    .await;
            }
        }
    }

    fn gap(
        &self,
        start: f64,
        end: f64,
        cause: DiscontinuityCause,
        lost_duration: Option<f64>,
    ) -> AudioDiscontinuity {
        let start_time = start.max(0.0);
        let end_time = end.max(start_time);
        AudioDiscontinuity {
            source: self.source,
            stream_epoch: self.stream_epoch,
            start_time,
            end_time,
            cause,
            lost_duration: lost_duration.map(|duration| duration.min(end_time - start_time)),
        }
    }

    pub fn stop(&self) {
        self.cancelled.store(true, Ordering::Release);
        let first_stop = {
            let mut guard = self.inner.lock();
            if guard.state == PipelineState::Stopped {
                false
            } else {
                guard.state = PipelineState::Stopped;
                true
            }
        };
        if first_stop {
            if let Recognizer::Windowed(transcriber) = &self.recognizer {
                transcriber.stop();
            }
            let final_snap = self.snapshot();
            freely_diag::record(
                DiagnosticName::SourceSummary,
                DiagnosticLevel::Info,
                DiagnosticScope {
                    session: self.session_id,
                    request: None,
                    source: Some(self.source),
                },
                &[
                    (
                        DiagnosticField::Epoch,
                        DiagnosticValue::int(self.stream_epoch.raw_value()),
                    ),
                    (
                        DiagnosticField::Frames,
                        DiagnosticValue::int(final_snap.received_frames),
                    ),
                    (
                        DiagnosticField::QueuedSeconds,
                        DiagnosticValue::number(final_snap.queued_seconds),
                    ),
                    (
                        DiagnosticField::DroppedSeconds,
                        DiagnosticValue::number(final_snap.dropped_seconds),
                    ),
                    (
                        DiagnosticField::RealTimeFactor,
                        DiagnosticValue::number(final_snap.real_time_factor),
                    ),
                ],
                None,
            );
        }
        self.ingress.close();
        self.inner.lock().metrics.retained_batch_seconds = 0.0;
    }
}
