//! Keep at most one inference in flight for this source. Fast calls reuse the
//! original PCM allocation. A slow partial holds an immutable prefix while VAD
//! continues appending to the current window. Only this task publishes results.

#[cfg(feature = "speech-benchmark")]
use super::super::{monotonic_uptime_seconds, BenchmarkDecodeTiming};
use super::{PipelineError, WindowedDecoder, PARTIAL_INTERVAL};
use crate::SpeechWindow;
use freely_core::{TranscriptEvent, TranscriptFinality, TranscriptSegment};
use freely_diag::{
    DiagnosticField, DiagnosticLevel, DiagnosticName, DiagnosticScope, DiagnosticValue,
};
use freely_stt::{SpeechDecodeIntent, SpeechHypothesis, SttError};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::task::{JoinError, JoinHandle};

struct Submission {
    started: Instant,
    represented_end: f64,
    sample_count: usize,
    intent: SpeechDecodeIntent,
    #[cfg(feature = "speech-benchmark")]
    submitted_uptime_seconds: f64,
}

pub(super) struct PendingPartial {
    submission: Submission,
    task: JoinHandle<Result<SpeechHypothesis, SttError>>,
    samples: Arc<Vec<f32>>,
}

impl PendingPartial {
    pub(super) fn ready(&self) -> bool {
        self.task.is_finished()
    }
}

impl WindowedDecoder<'_> {
    // Allocate a second window only if capture outpaces a partial. Subsequent
    // slow calls rotate these two allocations instead of freeing a full-size
    // buffer on the worker thread for every overdue prefix.
    fn copy_prefix(&mut self, prefix: &[f32]) -> Vec<f32> {
        let mut next = std::mem::take(&mut self.spare_samples);
        debug_assert!(next.is_empty());
        next.reserve_exact(SpeechWindow::MAXIMUM_SAMPLES);
        next.extend_from_slice(prefix);
        next
    }

    /// Finish the previous prefix before publishing a final or crossing a gap.
    pub(super) async fn finish_partial(
        &mut self,
        on_event: &mut impl FnMut(TranscriptEvent),
    ) -> Result<(), PipelineError> {
        if let Some(pending) = self.pending.take() {
            let result = pending.task.await;
            if let Ok(mut previous) = Arc::try_unwrap(pending.samples) {
                previous.fill(0.0);
                previous.clear();
                self.spare_samples = previous;
            }
            self.accept(pending.submission, result, on_event)?;
        }
        Ok(())
    }

    pub(super) async fn retire_partial(&mut self) {
        if let Some(pending) = self.pending.take() {
            self.pipeline.stop();
            let _ = pending.task.await;
        }
    }

    pub(super) async fn decode(
        &mut self,
        intent: SpeechDecodeIntent,
        on_event: &mut impl FnMut(TranscriptEvent),
    ) -> Result<(), PipelineError> {
        let is_final = intent == SpeechDecodeIntent::Final;
        if !self.window.can_decode() {
            if is_final {
                self.retract_partial(on_event);
                self.reset();
            }
            return Ok(());
        }
        debug_assert!(self.pending.is_none());
        let submission = Submission {
            started: Instant::now(),
            represented_end: self.window.represented_end(),
            sample_count: self.window.samples.len(),
            intent,
            #[cfg(feature = "speech-benchmark")]
            submitted_uptime_seconds: monotonic_uptime_seconds(),
        };
        let transcriber = Arc::clone(self.transcriber);
        let cancel = self.pipeline.cancel_token();
        let samples = Arc::new(std::mem::take(&mut self.window.samples));
        let worker_samples = Arc::clone(&samples);
        let mut task = tokio::task::spawn_blocking(move || {
            transcriber.transcribe_shared_with_intent(worker_samples, &cancel, intent)
        });

        // Once another partial would be due, resume capture without launching
        // a second one. A final always completes before starting a new window.
        let result = if is_final {
            task.await
        } else {
            let interval = Duration::from_secs_f64(PARTIAL_INTERVAL);
            let Ok(result) = tokio::time::timeout(interval, &mut task).await else {
                self.window.samples = self.copy_prefix(&samples);
                self.pending = Some(PendingPartial {
                    submission,
                    task,
                    samples,
                });
                self.pipeline.inner.lock().metrics.deferred_partials += 1;
                return Ok(());
            };
            result
        };
        self.window.samples =
            Arc::try_unwrap(samples).unwrap_or_else(|prefix| self.copy_prefix(&prefix));
        self.accept(submission, result, on_event)
    }

    fn accept(
        &mut self,
        submission: Submission,
        result: Result<Result<SpeechHypothesis, SttError>, JoinError>,
        on_event: &mut impl FnMut(TranscriptEvent),
    ) -> Result<(), PipelineError> {
        let is_final = submission.intent == SpeechDecodeIntent::Final;
        let represented_end = submission.represented_end;
        #[cfg(feature = "speech-benchmark")]
        let returned_uptime_seconds = monotonic_uptime_seconds();
        if self.pipeline.is_cancelled() {
            return Err(PipelineError::Cancelled);
        }

        let hypothesis = match result {
            Ok(Ok(hypothesis)) => hypothesis,
            Ok(Err(SttError::Cancelled)) => return Err(PipelineError::Cancelled),
            Ok(Err(error)) => {
                return self.handle_decode_failure(error, submission.sample_count, on_event)
            }
            Err(error) if error.is_cancelled() => return Err(PipelineError::Cancelled),
            Err(_) => {
                return Err(PipelineError::Stt(SttError::InferenceFailed(
                    "speech worker terminated during inference".into(),
                )))
            }
        };
        self.recovering_worker = false;
        let empty = hypothesis.text.is_empty();
        self.record_decode(
            submission.started.elapsed().as_secs_f64(),
            represented_end,
            is_final,
            empty,
        );
        let emitted_revision = if empty || (!is_final && hypothesis.text == self.last_text) {
            None
        } else {
            Some(self.revision.wrapping_add(1))
        };
        #[cfg(feature = "speech-benchmark")]
        self.transcriber.observe_benchmark_decode(
            BenchmarkDecodeTiming {
                source: self.pipeline.source,
                stream_epoch: self.pipeline.stream_epoch,
                segment_id: self.id,
                represented_start_uptime_seconds: self.window.start_time()
                    + self.pipeline.session_origin,
                represented_end_uptime_seconds: represented_end + self.pipeline.session_origin,
                submitted_uptime_seconds: submission.submitted_uptime_seconds,
                returned_uptime_seconds,
                inference_milliseconds: hypothesis.processing_ms,
                emitted_revision,
                is_final,
            },
            &hypothesis.text,
        );

        if let Some(revision) = emitted_revision {
            self.revision = revision;
            on_event(self.transcript(hypothesis, represented_end, is_final));
        } else if is_final {
            self.retract_partial(on_event);
        }
        if is_final {
            self.reset();
        }
        Ok(())
    }

    fn record_decode(&mut self, inference: f64, captured_end: f64, is_final: bool, empty: bool) {
        let source = self.pipeline;
        freely_diag::record(
            DiagnosticName::DecodeCompleted,
            DiagnosticLevel::Debug,
            DiagnosticScope {
                session: source.session_id,
                request: None,
                source: Some(source.source),
            },
            &[
                (
                    DiagnosticField::SegmentId,
                    DiagnosticValue::id(self.id.raw_value()),
                ),
                (DiagnosticField::Final, DiagnosticValue::flag(is_final)),
                (DiagnosticField::Empty, DiagnosticValue::flag(empty)),
                (
                    DiagnosticField::Epoch,
                    DiagnosticValue::int(source.stream_epoch.raw_value()),
                ),
            ],
            Some(inference),
        );
        let newly_covered =
            (captured_end - self.window.start_time().max(self.last_decode_end)).max(0.0);
        self.last_decode_end = captured_end;
        let metrics = &mut source.inner.lock().metrics;
        metrics.last_inference_seconds = inference;
        metrics.max_inference_seconds = metrics.max_inference_seconds.max(inference);
        metrics.processing_seconds += inference;
        metrics.analysis_seconds += newly_covered;
        metrics.real_time_factor = metrics.processing_seconds / metrics.analysis_seconds.max(0.001);
        if is_final {
            metrics.finalization_latency =
                Some((source.elapsed() - self.window.speech_end()).max(0.0));
        } else {
            metrics.window_processing_delay = Some((source.elapsed() - captured_end).max(0.0));
        }
    }

    fn transcript(
        &mut self,
        hypothesis: SpeechHypothesis,
        represented_end: f64,
        is_final: bool,
    ) -> TranscriptEvent {
        if !is_final {
            self.last_text.clone_from(&hypothesis.text);
        }
        let start_time = self.window.start_time().max(0.0);
        let end_time = if is_final {
            self.window.speech_end()
        } else {
            represented_end
        };
        let segment = TranscriptSegment {
            id: self.id,
            source: self.pipeline.source,
            stream_epoch: self.pipeline.stream_epoch,
            sequence: self.sequence,
            start_time,
            end_time: end_time.max(start_time),
            text: hypothesis.text,
            confidence: hypothesis.confidence.map(f64::from),
            finality: if is_final {
                TranscriptFinality::Final
            } else {
                TranscriptFinality::Partial
            },
            revision: self.revision,
        };
        if is_final {
            TranscriptEvent::Finalize(segment)
        } else {
            TranscriptEvent::Upsert(segment)
        }
    }
}
