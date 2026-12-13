use crate::ingress::{AudioCaptureError, AudioIngress, AudioIngressBatch};
use crate::resampler::AudioNormalizer;
use crate::vad::SpeechWindow;
use freely_core::{
    AudioDiscontinuity, AudioSource, DiscontinuityCause, SegmentId, SourceEpoch, TranscriptEvent,
    TranscriptFinality, TranscriptSegment,
};
use freely_diag::{
    ClassifiedFailure, DiagnosticField, DiagnosticLevel, DiagnosticName, DiagnosticScope,
    DiagnosticValue,
};
use freely_stt::{
    CloudSpeechError, SingleModelWorker, SpeechDecodeIntent, SpeechHypothesis, SttError, SttSource,
};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use tokio::sync::Notify;
use uuid::Uuid;

mod streaming;

pub use streaming::{
    SpeechStreamFuture, StreamingSpeechInput, StreamingSpeechIo, StreamingSpeechOutput,
    StreamingSpeechSource, StreamingSpeechTranscribing,
};

static MONOTONIC_EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Monotonic process uptime in seconds (consistent across audio capture and SourcePipeline).
pub fn monotonic_uptime_seconds() -> f64 {
    MONOTONIC_EPOCH.elapsed().as_secs_f64() + 1_000.0
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceProcessingMetrics {
    pub source: AudioSource,
    pub queued_seconds: f64,
    pub retained_batch_seconds: f64,
    pub dropped_seconds: f64,
    pub received_frames: u64,
    pub peak: f32,
    pub sample_rate: f64,
    pub analysis_seconds: f64,
    pub processing_seconds: f64,
    pub real_time_factor: f64,
    pub last_inference_seconds: f64,
    pub window_processing_delay: Option<f64>,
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
            window_processing_delay: None,
            finalization_latency: None,
            last_audio_at: None,
            failure: None,
            cloud_failure: None,
        }
    }
}

/// Parent-process clock readings for a completed windowed decode in a speech benchmark.
#[cfg(feature = "speech-benchmark")]
#[derive(Debug, Clone, Copy)]
pub struct BenchmarkDecodeTiming {
    pub source: AudioSource,
    pub stream_epoch: SourceEpoch,
    pub segment_id: SegmentId,
    pub represented_start_uptime_seconds: f64,
    pub represented_end_uptime_seconds: f64,
    pub submitted_uptime_seconds: f64,
    pub returned_uptime_seconds: f64,
    pub inference_milliseconds: f64,
    pub emitted_revision: Option<u64>,
    pub is_final: bool,
}

pub trait SpeechTranscribing: Send + Sync {
    fn transcribe(
        &self,
        samples: &[f32],
        cancel: &AtomicBool,
    ) -> Result<SpeechHypothesis, SttError>;

    fn transcribe_shared(
        &self,
        samples: Arc<Vec<f32>>,
        cancel: &AtomicBool,
    ) -> Result<SpeechHypothesis, SttError> {
        self.transcribe(&samples, cancel)
    }

    fn transcribe_shared_with_intent(
        &self,
        samples: Arc<Vec<f32>>,
        cancel: &AtomicBool,
        _intent: SpeechDecodeIntent,
    ) -> Result<SpeechHypothesis, SttError> {
        self.transcribe_shared(samples, cancel)
    }

    fn stop(&self) {}

    /// Observes a successful decode, including text that will not become a revision.
    #[cfg(feature = "speech-benchmark")]
    fn observe_benchmark_decode(&self, _timing: BenchmarkDecodeTiming, _hypothesis: &str) {}
}

/// Bridges a `SourcePipeline` onto the shared `SingleModelWorker` (one model for both sources!).
pub struct WorkerTranscriberAdapter {
    worker: Arc<SingleModelWorker>,
    source: SttSource,
    epoch: u64,
}

impl WorkerTranscriberAdapter {
    pub fn new(worker: Arc<SingleModelWorker>, source: AudioSource, epoch: u64) -> Self {
        let stt_src = match source {
            AudioSource::LocalUser => SttSource::LocalUser,
            AudioSource::SystemAudio => SttSource::SystemAudio,
        };
        Self {
            worker,
            source: stt_src,
            epoch,
        }
    }
}

impl SpeechTranscribing for WorkerTranscriberAdapter {
    fn transcribe(
        &self,
        samples: &[f32],
        cancel: &AtomicBool,
    ) -> Result<SpeechHypothesis, SttError> {
        self.transcribe_shared(Arc::new(samples.to_vec()), cancel)
    }

    fn transcribe_shared(
        &self,
        samples: Arc<Vec<f32>>,
        cancel: &AtomicBool,
    ) -> Result<SpeechHypothesis, SttError> {
        self.transcribe_shared_with_intent(samples, cancel, SpeechDecodeIntent::Final)
    }

    fn transcribe_shared_with_intent(
        &self,
        samples: Arc<Vec<f32>>,
        cancel: &AtomicBool,
        intent: SpeechDecodeIntent,
    ) -> Result<SpeechHypothesis, SttError> {
        if cancel.load(Ordering::Acquire) {
            return Err(SttError::Cancelled);
        }
        let handle =
            self.worker
                .submit_shared_with_intent(self.source, self.epoch, samples, intent);
        // Poll receiver briefly so external cancel flag propagates immediately to the worker handle.
        loop {
            match handle.receiver.recv_timeout(Duration::from_millis(5)) {
                Ok(res) => {
                    if cancel.load(Ordering::Acquire) {
                        return Err(SttError::Cancelled);
                    }
                    return res;
                }
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    if cancel.load(Ordering::Acquire) {
                        handle.cancel();
                        let _ = handle.recv();
                        return Err(SttError::Cancelled);
                    }
                }
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                    return Err(SttError::Cancelled);
                }
            }
        }
    }

    fn stop(&self) {
        self.worker.retire_source(self.source, self.epoch);
    }
}

struct PipelineInner {
    metrics: SourceProcessingMetrics,
    summary_recorded: bool,
}

enum Recognizer {
    Windowed(Arc<dyn SpeechTranscribing>),
    Streaming {
        transcriber: Arc<dyn StreamingSpeechTranscribing>,
        finalize: Notify,
    },
}

enum WindowDecode {
    Continue,
    DiscardWindow,
}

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

impl SourcePipeline {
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
                summary_recorded: false,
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
        if self.streaming_cancelled() {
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

    pub async fn run<F>(&self, mut on_event: F)
    where
        F: FnMut(TranscriptEvent) + Send,
    {
        if let Recognizer::Streaming {
            transcriber,
            finalize,
        } = &self.recognizer
        {
            self.run_streaming(transcriber.as_ref(), finalize, &mut on_event)
                .await;
            return;
        }
        let mut window = match self.source {
            AudioSource::SystemAudio => SpeechWindow::system_default(),
            AudioSource::LocalUser => SpeechWindow::local_default(),
        };
        let mut normalizer = AudioNormalizer::new();
        let mut batch = AudioIngressBatch::default();
        let mut segment_id = SegmentId::new();
        let mut segment_sequence: u64 = 0;
        let mut revision: u64 = 0;
        let mut last_text = String::new();
        let mut last_decode_end: f64 = 0.0;
        let mut last_frame_end: Option<f64> = None;
        let mut last_frame_sequence: Option<u64> = None;
        let mut preceding_overflow: Option<(f64, f64)> = None;
        let mut last_sample_rate: Option<f64> = None;
        let mut recovering_worker = false;

        let reset_state = |window: &mut SpeechWindow,
                           segment_id: &mut SegmentId,
                           segment_sequence: &mut u64,
                           revision: &mut u64,
                           last_text: &mut String,
                           last_decode_end: &mut f64| {
            window.reset();
            *segment_id = SegmentId::new();
            *segment_sequence = segment_sequence.wrapping_add(1);
            *revision = 0;
            last_text.clear();
            *last_decode_end = 0.0;
        };

        let loop_res: Result<(), PipelineError> = async {
            while !self.cancelled.load(Ordering::Acquire) {
                let ingress_state = self.ingress.snapshot();
                {
                    let mut guard = self.inner.lock();
                    guard.metrics.queued_seconds = ingress_state.queued_seconds;
                    guard.metrics.dropped_seconds = ingress_state.dropped_seconds;
                    guard.metrics.peak = ingress_state.peak;
                    guard.metrics.received_frames = ingress_state.received_frames;
                }
                if let Some(failure) = ingress_state.failure {
                    self.inner.lock().metrics.failure = Some(failure);
                    return Err(PipelineError::SourceUnavailable);
                }

                self.ingress.drain_batch_into(&mut batch);
                let batch_dur: f64 = batch.frames.iter().map(|f| f.duration()).sum();
                self.inner.lock().metrics.retained_batch_seconds = batch_dur;

                let mut batch_overflow = None;
                for loss in &batch.losses {
                    let gap = AudioDiscontinuity {
                        source: self.source,
                        stream_epoch: self.stream_epoch,
                        start_time: (loss.start_time - self.session_origin).max(0.0),
                        end_time: (loss.end_time - self.session_origin).max(0.0),
                        cause: DiscontinuityCause::Overflow,
                        lost_duration: Some(loss.duration),
                    };
                    batch_overflow = Some((gap.start_time, gap.end_time));
                    on_event(TranscriptEvent::Gap(gap));
                }
                if !batch.losses.is_empty() {
                    if revision > 0 {
                        on_event(TranscriptEvent::Retract {
                            id: segment_id,
                            source: self.source,
                            stream_epoch: self.stream_epoch,
                            revision: revision + 1,
                            sequence: Some(segment_sequence),
                        });
                    }
                    reset_state(
                        &mut window,
                        &mut segment_id,
                        &mut segment_sequence,
                        &mut revision,
                        &mut last_text,
                        &mut last_decode_end,
                    );
                    normalizer.reset();
                }

                for frame in &batch.frames {
                    if self.cancelled.load(Ordering::Acquire) {
                        return Err(PipelineError::Cancelled);
                    }
                    let time = frame.timestamp - self.session_origin;
                    if !time.is_finite() || time < -1.0 || time > self.elapsed() + 1.0 {
                        return Err(PipelineError::Capture(AudioCaptureError::Configuration(
                            "The source clock does not match the session timeline. Resume the source."
                                .to_string(),
                        )));
                    }

                    let format_changed =
                        last_sample_rate.is_some_and(|sr| (sr - frame.sample_rate).abs() > 1e-6);
                    let skipped_frame =
                        last_frame_sequence.is_some_and(|seq| frame.sequence != seq.wrapping_add(1));

                    if let Some(prev_end) = last_frame_end {
                        if format_changed || skipped_frame || (time - prev_end).abs() > 0.08 {
                            let mut unexplained_start = prev_end.min(time).max(0.0);
                            let unexplained_end = prev_end.max(time).max(0.0);
                            if time >= prev_end {
                                // A drain may contain frames after the preceding loss and a
                                // newer loss after those frames. Account for them in timeline order.
                                for (start, end) in preceding_overflow.into_iter().chain(batch_overflow) {
                                    if start <= unexplained_start + 0.001 && end > unexplained_start
                                    {
                                        unexplained_start = unexplained_end.min(end);
                                    }
                                }
                            }
                            if format_changed || unexplained_end - unexplained_start > 0.08 {
                                on_event(TranscriptEvent::Gap(AudioDiscontinuity {
                                    source: self.source,
                                    stream_epoch: self.stream_epoch,
                                    start_time: unexplained_start,
                                    end_time: unexplained_end,
                                    cause: DiscontinuityCause::DeviceChanged,
                                    lost_duration: None,
                                }));
                            }
                            if revision > 0 {
                                on_event(TranscriptEvent::Retract {
                                    id: segment_id,
                                    source: self.source,
                                    stream_epoch: self.stream_epoch,
                                    revision: revision + 1,
                                    sequence: Some(segment_sequence),
                                });
                            }
                            reset_state(
                                &mut window,
                                &mut segment_id,
                                &mut segment_sequence,
                                &mut revision,
                                &mut last_text,
                                &mut last_decode_end,
                            );
                            normalizer.reset();
                        }
                    }

                    let normalized = normalizer
                        .convert_into_scratch(frame)
                        .map_err(PipelineError::Capture)?;
                    {
                        let mut guard = self.inner.lock();
                        guard.metrics.sample_rate = frame.sample_rate;
                        guard.metrics.last_audio_at = Some(self.elapsed());
                    }
                    last_sample_rate = Some(frame.sample_rate);
                    last_frame_end = Some(time + frame.duration());
                    last_frame_sequence = Some(frame.sequence);

                    let mut offset = 0usize;
                    while offset < normalized.len() {
                        if self.cancelled.load(Ordering::Acquire) {
                            return Err(PipelineError::Cancelled);
                        }
                        let remaining_window =
                            SpeechWindow::MAXIMUM_SAMPLES.saturating_sub(window.samples.len());
                        if remaining_window == 0 {
                            self.decode_window(
                                true,
                                &mut window,
                                segment_id,
                                segment_sequence,
                                &mut revision,
                                &mut last_text,
                                &mut last_decode_end,
                                &mut recovering_worker,
                                &mut on_event,
                            )
                            .await?;
                            reset_state(
                                &mut window,
                                &mut segment_id,
                                &mut segment_sequence,
                                &mut revision,
                                &mut last_text,
                                &mut last_decode_end,
                            );
                            continue;
                        }
                        let count = 320usize
                            .min(normalized.len() - offset)
                            .min(remaining_window);
                        window.append(
                            &normalized[offset..offset + count],
                            time + (offset as f64) / 16_000.0,
                        );
                        offset += count;
                        if window.should_finalize() {
                            self.decode_window(
                                true,
                                &mut window,
                                segment_id,
                                segment_sequence,
                                &mut revision,
                                &mut last_text,
                                &mut last_decode_end,
                                &mut recovering_worker,
                                &mut on_event,
                            )
                            .await?;
                            reset_state(
                                &mut window,
                                &mut segment_id,
                                &mut segment_sequence,
                                &mut revision,
                                &mut last_text,
                                &mut last_decode_end,
                            );
                        }
                    }
                    let mut guard = self.inner.lock();
                    guard.metrics.retained_batch_seconds =
                        (guard.metrics.retained_batch_seconds - frame.duration()).max(0.0);
                }

                if let Some((start, end)) = batch_overflow {
                    preceding_overflow = Some(match preceding_overflow {
                        // Consecutive drains can report adjacent losses before another frame arrives.
                        Some((previous_start, previous_end))
                            if start <= previous_end + 0.001
                                && end >= previous_start
                                && last_frame_end.is_none_or(|frame_end| previous_end > frame_end) =>
                        {
                            (previous_start.min(start), previous_end.max(end))
                        }
                        _ => (start, end),
                    });
                }

                // A final earlier in this batch may have occupied the shared
                // worker for a whole update interval. Consume that audio first
                // so its endpoint can replace a now-obsolete partial decode.
                const PARTIAL_INTERVAL: f64 = 0.32;
                if window.can_decode()
                    && window.represented_end() - last_decode_end >= PARTIAL_INTERVAL
                    && self.ingress.queued_seconds() < PARTIAL_INTERVAL
                {
                    let outcome = self
                        .decode_window(
                            false,
                            &mut window,
                            segment_id,
                            segment_sequence,
                            &mut revision,
                            &mut last_text,
                            &mut last_decode_end,
                            &mut recovering_worker,
                            &mut on_event,
                        )
                        .await?;
                    if matches!(outcome, WindowDecode::DiscardWindow) {
                        reset_state(
                            &mut window,
                            &mut segment_id,
                            &mut segment_sequence,
                            &mut revision,
                            &mut last_text,
                            &mut last_decode_end,
                        );
                    }
                }

                // A slow decode can leave a full batch waiting. Drain it before
                // waiting for another capture tick, yielding to the other source.
                if self.ingress.queued_seconds() > 0.0 {
                    tokio::task::yield_now().await;
                } else {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
            Ok(())
        }
        .await;

        let cause = match loop_res {
            Ok(()) | Err(PipelineError::Cancelled) => None,
            Err(PipelineError::SourceUnavailable) => Some(DiscontinuityCause::SourceUnavailable),
            Err(PipelineError::Capture(error)) => {
                self.inner.lock().metrics.failure = Some(error.to_string());
                self.record_decode_failure(
                    DiagnosticLevel::Error,
                    ClassifiedFailure::AudioConfiguration,
                );
                Some(DiscontinuityCause::SourceUnavailable)
            }
            Err(PipelineError::Stt(error)) => {
                self.inner.lock().metrics.failure = Some(
                    "Local transcription failed. Resume this source to reload its decoder.".into(),
                );
                let failure = match error {
                    SttError::WorkerDisconnected => ClassifiedFailure::SpeechWorkerDisconnected,
                    SttError::WorkerTimedOut => ClassifiedFailure::SpeechWorkerTimedOut,
                    _ => ClassifiedFailure::AudioConfiguration,
                };
                self.record_decode_failure(DiagnosticLevel::Error, failure);
                Some(DiscontinuityCause::DecodingFailure)
            }
        };
        if let Some(cause) = cause {
            // No final will arrive for this segment. Invalidate its use in
            // answers before publishing the gap covering the discarded audio.
            if revision > 0 {
                on_event(TranscriptEvent::Retract {
                    id: segment_id,
                    source: self.source,
                    stream_epoch: self.stream_epoch,
                    revision: revision + 1,
                    sequence: Some(segment_sequence),
                });
            }
            let now = self.elapsed();
            let start = if window.active() {
                window.start_time()
            } else {
                last_frame_end.unwrap_or(now)
            };
            on_event(TranscriptEvent::Gap(AudioDiscontinuity {
                source: self.source,
                stream_epoch: self.stream_epoch,
                start_time: start.clamp(0.0, now.max(0.0)),
                end_time: now.max(window.represented_end()),
                cause,
                lost_duration: None,
            }));
        }

        self.stop();
        window.reset();
    }

    fn record_decode_failure(&self, level: DiagnosticLevel, failure: ClassifiedFailure) {
        freely_diag::record(
            DiagnosticName::DecodeFailed,
            level,
            DiagnosticScope {
                session: self.session_id,
                request: None,
                source: Some(self.source),
            },
            &[(DiagnosticField::Failure, DiagnosticValue::failure(failure))],
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    async fn decode_window<F>(
        &self,
        is_final: bool,
        window: &mut SpeechWindow,
        segment_id: SegmentId,
        segment_sequence: u64,
        revision: &mut u64,
        last_text: &mut String,
        last_decode_end: &mut f64,
        recovering_worker: &mut bool,
        on_event: &mut F,
    ) -> Result<WindowDecode, PipelineError>
    where
        F: FnMut(TranscriptEvent),
    {
        if !window.can_decode() {
            if is_final && *revision > 0 {
                on_event(TranscriptEvent::Retract {
                    id: segment_id,
                    source: self.source,
                    stream_epoch: self.stream_epoch,
                    revision: *revision + 1,
                    sequence: Some(segment_sequence),
                });
            }
            return Ok(WindowDecode::Continue);
        }

        let captured_start = window.start_time();
        let captured_end = window.represented_end();
        let speech_end = window.speech_end();
        let start = Instant::now();

        let Recognizer::Windowed(transcriber) = &self.recognizer else {
            unreachable!("window decoding requires a windowed recognizer");
        };
        let decode_transcriber = Arc::clone(transcriber);
        let cancel = Arc::clone(&self.cancelled);
        let samples = Arc::new(std::mem::take(&mut window.samples));
        let worker_samples = Arc::clone(&samples);
        let intent = if is_final {
            SpeechDecodeIntent::Final
        } else {
            SpeechDecodeIntent::Partial
        };
        #[cfg(feature = "speech-benchmark")]
        let submitted_uptime_seconds = monotonic_uptime_seconds();
        let result = tokio::task::spawn_blocking(move || {
            decode_transcriber.transcribe_shared_with_intent(worker_samples, &cancel, intent)
        })
        .await;
        #[cfg(feature = "speech-benchmark")]
        let returned_uptime_seconds = monotonic_uptime_seconds();
        window.samples = Arc::unwrap_or_clone(samples);
        if self.cancelled.load(Ordering::Acquire) {
            return Err(PipelineError::Cancelled);
        }
        let hypothesis = match result.map_err(|error| {
            if error.is_cancelled() {
                PipelineError::Cancelled
            } else {
                PipelineError::Stt(SttError::InferenceFailed(
                    "speech worker terminated during inference".to_owned(),
                ))
            }
        })? {
            Ok(hypothesis) => {
                *recovering_worker = false;
                hypothesis
            }
            Err(error @ (SttError::WorkerDisconnected | SttError::WorkerTimedOut))
                if !*recovering_worker =>
            {
                // The shared worker may need a cold start. Discard this failed window
                // and let the next new audio window use the normal worker admission.
                *recovering_worker = true;
                let failure = if matches!(error, SttError::WorkerTimedOut) {
                    ClassifiedFailure::SpeechWorkerTimedOut
                } else {
                    ClassifiedFailure::SpeechWorkerDisconnected
                };
                self.record_decode_failure(DiagnosticLevel::Warning, failure);
                if *revision > 0 {
                    on_event(TranscriptEvent::Retract {
                        id: segment_id,
                        source: self.source,
                        stream_epoch: self.stream_epoch,
                        revision: *revision + 1,
                        sequence: Some(segment_sequence),
                    });
                }
                on_event(TranscriptEvent::Gap(AudioDiscontinuity {
                    source: self.source,
                    stream_epoch: self.stream_epoch,
                    start_time: captured_start.max(0.0),
                    end_time: captured_end.max(0.0),
                    cause: DiscontinuityCause::DecodingFailure,
                    lost_duration: None,
                }));
                return Ok(WindowDecode::DiscardWindow);
            }
            Err(SttError::Cancelled) => return Err(PipelineError::Cancelled),
            Err(error) => return Err(PipelineError::Stt(error)),
        };

        let inference = start.elapsed().as_secs_f64();
        let empty = hypothesis.text.is_empty();
        freely_diag::record(
            DiagnosticName::DecodeCompleted,
            DiagnosticLevel::Debug,
            DiagnosticScope {
                session: self.session_id,
                request: None,
                source: Some(self.source),
            },
            &[
                (
                    DiagnosticField::SegmentId,
                    DiagnosticValue::id(segment_id.raw_value()),
                ),
                (DiagnosticField::Final, DiagnosticValue::flag(is_final)),
                (DiagnosticField::Empty, DiagnosticValue::flag(empty)),
                (
                    DiagnosticField::Epoch,
                    DiagnosticValue::int(self.stream_epoch.raw_value()),
                ),
            ],
            Some(inference),
        );

        let newly_covered = (captured_end - captured_start.max(*last_decode_end)).max(0.0);
        {
            let mut guard = self.inner.lock();
            guard.metrics.last_inference_seconds = inference;
            guard.metrics.processing_seconds += inference;
            guard.metrics.analysis_seconds += newly_covered;
            guard.metrics.real_time_factor =
                guard.metrics.processing_seconds / guard.metrics.analysis_seconds.max(0.001);
            if is_final {
                guard.metrics.finalization_latency = Some((self.elapsed() - speech_end).max(0.0));
            } else {
                guard.metrics.window_processing_delay =
                    Some((self.elapsed() - captured_end).max(0.0));
            }
        }
        *last_decode_end = captured_end;

        let emitted_revision = if empty || (!is_final && hypothesis.text == *last_text) {
            None
        } else {
            Some(revision.wrapping_add(1))
        };
        #[cfg(feature = "speech-benchmark")]
        transcriber.observe_benchmark_decode(
            BenchmarkDecodeTiming {
                source: self.source,
                stream_epoch: self.stream_epoch,
                segment_id,
                represented_start_uptime_seconds: captured_start + self.session_origin,
                represented_end_uptime_seconds: captured_end + self.session_origin,
                submitted_uptime_seconds,
                returned_uptime_seconds,
                inference_milliseconds: hypothesis.processing_ms,
                emitted_revision,
                is_final,
            },
            &hypothesis.text,
        );

        let Some(next_revision) = emitted_revision else {
            if empty && is_final && *revision > 0 {
                on_event(TranscriptEvent::Retract {
                    id: segment_id,
                    source: self.source,
                    stream_epoch: self.stream_epoch,
                    revision: *revision + 1,
                    sequence: Some(segment_sequence),
                });
            }
            return Ok(WindowDecode::Continue);
        };
        *revision = next_revision;
        *last_text = hypothesis.text.clone();

        let segment = TranscriptSegment {
            id: segment_id,
            source: self.source,
            stream_epoch: self.stream_epoch,
            sequence: segment_sequence,
            start_time: captured_start.max(0.0),
            end_time: if is_final {
                captured_start.max(speech_end)
            } else {
                captured_end
            },
            text: hypothesis.text,
            confidence: hypothesis.confidence.map(f64::from),
            finality: if is_final {
                TranscriptFinality::Final
            } else {
                TranscriptFinality::Partial
            },
            revision: *revision,
        };
        on_event(if is_final {
            TranscriptEvent::Finalize(segment)
        } else {
            TranscriptEvent::Upsert(segment)
        });
        Ok(WindowDecode::Continue)
    }

    pub fn stop(&self) {
        self.cancelled.store(true, Ordering::Release);
        let should_log = {
            let mut guard = self.inner.lock();
            if guard.summary_recorded {
                false
            } else {
                guard.summary_recorded = true;
                true
            }
        };
        if should_log {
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

enum PipelineError {
    Cancelled,
    SourceUnavailable,
    Capture(AudioCaptureError),
    Stt(SttError),
}
