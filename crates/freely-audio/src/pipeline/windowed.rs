//! Local transcription of one source. A window owns its transcript identity
//! until a final, a loss, or a failed decode closes it. Worker recovery belongs
//! to the source and therefore survives a window reset.

mod decode;

use super::capture::{CaptureStep, CaptureTimeline};
use super::{CaptureStop, SourcePipeline, SpeechTranscribing, CAPTURE_POLL_INTERVAL};
use crate::{AudioCaptureError, AudioIngressBatch, AudioNormalizer, SpeechWindow};
use decode::PendingPartial;
use freely_core::{AudioSource, DiscontinuityCause, SegmentId, TranscriptEvent};
use freely_diag::{
    ClassifiedFailure, DiagnosticField, DiagnosticLevel, DiagnosticName, DiagnosticScope,
    DiagnosticValue,
};
use freely_stt::{SpeechDecodeIntent, SttError};
use std::sync::Arc;

const PARTIAL_INTERVAL: f64 = 0.32;
const VAD_CHUNK_SAMPLES: usize = freely_stt::LOCAL_SAMPLE_RATE / 50; // 20 ms

enum PipelineError {
    Cancelled,
    SourceUnavailable(String),
    Capture(AudioCaptureError),
    Stt(SttError),
}

struct WindowedDecoder<'a> {
    pipeline: &'a SourcePipeline,
    transcriber: &'a Arc<dyn SpeechTranscribing>,
    window: SpeechWindow,
    id: SegmentId,
    sequence: u64,
    revision: u64,
    last_text: String,
    last_decode_end: f64,
    recovering_worker: bool,
    pending: Option<PendingPartial>,
    spare_samples: Vec<f32>,
}

impl SourcePipeline {
    pub(super) async fn run_windowed(
        &self,
        transcriber: &Arc<dyn SpeechTranscribing>,
        on_event: &mut (impl FnMut(TranscriptEvent) + Send),
    ) {
        let mut decoder = WindowedDecoder {
            pipeline: self,
            transcriber,
            window: match self.source {
                AudioSource::SystemAudio => SpeechWindow::system_default(),
                AudioSource::LocalUser => SpeechWindow::local_default(),
            },
            id: SegmentId::new(),
            sequence: 0,
            revision: 0,
            last_text: String::new(),
            last_decode_end: 0.0,
            recovering_worker: false,
            pending: None,
            spare_samples: Vec::new(),
        };
        let mut timeline = CaptureTimeline::default();
        let outcome = {
            let decode = decoder.process(&mut timeline, on_event);
            tokio::pin!(decode);
            tokio::select! {
                biased;
                reason = self.wait_for_capture_stop() => {
                    // Closing a source can race a final waiting for its prefix.
                    // Signal the worker, then join it before retiring the epoch.
                    self.stop();
                    let _ = decode.await;
                    match reason {
                        CaptureStop::Closed => Ok(()),
                        CaptureStop::Failed(error) => Err(PipelineError::SourceUnavailable(error)),
                    }
                }
                result = &mut decode => result,
            }
        };
        if let Err(error) = outcome {
            decoder.fail(error, timeline.accounted_until(), on_event);
        }
        decoder.retire_partial().await;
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
}

impl WindowedDecoder<'_> {
    fn reset(&mut self) {
        self.window.reset();
        self.id = SegmentId::new();
        self.sequence = self.sequence.wrapping_add(1);
        self.revision = 0;
        self.last_text.clear();
        self.last_decode_end = 0.0;
    }

    fn retract_partial(&self, on_event: &mut impl FnMut(TranscriptEvent)) {
        if self.revision > 0 {
            on_event(TranscriptEvent::Retract {
                id: self.id,
                source: self.pipeline.source,
                stream_epoch: self.pipeline.stream_epoch,
                revision: self.revision + 1,
                sequence: Some(self.sequence),
            });
        }
    }

    async fn process(
        &mut self,
        timeline: &mut CaptureTimeline,
        on_event: &mut impl FnMut(TranscriptEvent),
    ) -> Result<(), PipelineError> {
        let mut normalizer = AudioNormalizer::new();
        let mut batch = AudioIngressBatch::default();
        while !self.pipeline.is_cancelled() {
            if self.pending.as_ref().is_some_and(PendingPartial::ready) {
                self.finish_partial(on_event).await?;
            }
            for step in timeline.drain(self.pipeline, &mut batch) {
                if self.pipeline.is_cancelled() {
                    return Err(PipelineError::Cancelled);
                }
                match step.map_err(PipelineError::Capture)? {
                    CaptureStep::Break { report, .. } => {
                        self.finish_partial(on_event).await?;
                        self.retract_partial(on_event);
                        self.reset();
                        normalizer.reset();
                        if let Some(gap) = report {
                            on_event(TranscriptEvent::Gap(gap));
                        }
                    }
                    CaptureStep::Audio(frame) => {
                        let samples = normalizer
                            .convert_into_scratch(frame)
                            .map_err(PipelineError::Capture)?;
                        self.pipeline.record_frame(frame);
                        self.append(samples, frame.timestamp, on_event).await?;
                        self.pipeline.release_retained_audio(frame.duration());
                    }
                }
            }

            // A final in this batch may have occupied the worker for a whole
            // update interval. Let a queued endpoint overtake a stale partial.
            if self.pending.is_none()
                && self.window.can_decode()
                && self.window.represented_end() - self.last_decode_end >= PARTIAL_INTERVAL
                && self.pipeline.ingress.queued_seconds() < PARTIAL_INTERVAL
            {
                self.decode(SpeechDecodeIntent::Partial, on_event).await?;
            }

            if self.pipeline.ingress.queued_seconds() > 0.0 {
                tokio::task::yield_now().await;
            } else {
                tokio::time::sleep(CAPTURE_POLL_INTERVAL).await;
            }
        }
        Ok(())
    }

    async fn append(
        &mut self,
        samples: &[f32],
        time: f64,
        on_event: &mut impl FnMut(TranscriptEvent),
    ) -> Result<(), PipelineError> {
        let mut offset = 0;
        while offset < samples.len() {
            if self.pipeline.is_cancelled() {
                return Err(PipelineError::Cancelled);
            }
            // Split on the exact window edge so the next utterance retains
            // every remaining sample, even for non-divisible device buffers.
            let remaining = SpeechWindow::MAXIMUM_SAMPLES - self.window.samples.len();
            let count = VAD_CHUNK_SAMPLES.min(samples.len() - offset).min(remaining);
            self.window.append(
                &samples[offset..offset + count],
                time + offset as f64 / SpeechWindow::SAMPLE_RATE,
            );
            offset += count;
            if self.window.should_finalize() {
                self.finish_partial(on_event).await?;
                // Removing a failed prefix can move a full window below the cap.
                if self.window.should_finalize() {
                    self.decode(SpeechDecodeIntent::Final, on_event).await?;
                }
            }
        }
        Ok(())
    }

    fn fail(
        &self,
        error: PipelineError,
        accounted_until: Option<f64>,
        on_event: &mut impl FnMut(TranscriptEvent),
    ) {
        let (message, cause) = match error {
            PipelineError::Cancelled => return,
            PipelineError::SourceUnavailable(message) => {
                (message, DiscontinuityCause::SourceUnavailable)
            }
            PipelineError::Capture(error) => {
                self.pipeline.record_decode_failure(
                    DiagnosticLevel::Error,
                    ClassifiedFailure::AudioConfiguration,
                );
                (error.to_string(), DiscontinuityCause::SourceUnavailable)
            }
            PipelineError::Stt(error) => {
                self.pipeline.record_decode_failure(
                    DiagnosticLevel::Error,
                    worker_failure(&error).unwrap_or(ClassifiedFailure::AudioConfiguration),
                );
                (
                    "Local transcription failed. Resume this source to reload its decoder.".into(),
                    DiscontinuityCause::DecodingFailure,
                )
            }
        };
        self.pipeline.inner.lock().metrics.failure = Some(message);
        // Invalidate the partial before the gap can affect subsequent answers.
        self.retract_partial(on_event);
        let now = self.pipeline.elapsed();
        let start = if self.window.active() {
            self.window.start_time()
        } else {
            accounted_until.unwrap_or(now)
        };
        on_event(TranscriptEvent::Gap(self.pipeline.gap(
            start.min(now),
            now.max(self.window.represented_end()),
            cause,
            None,
        )));
    }

    fn handle_decode_failure(
        &mut self,
        error: SttError,
        submitted_samples: usize,
        on_event: &mut impl FnMut(TranscriptEvent),
    ) -> Result<(), PipelineError> {
        // A lost worker can cold start on the next window. Only a successful
        // decode permits another recovery, even after a capture discontinuity.
        let Some(failure) = worker_failure(&error).filter(|_| !self.recovering_worker) else {
            return Err(PipelineError::Stt(error));
        };
        self.recovering_worker = true;
        self.pipeline
            .record_decode_failure(DiagnosticLevel::Warning, failure);
        // Only the submitted prefix was lost. Re-run VAD on any newer audio
        // as a fresh utterance, as if it had arrived after worker recovery.
        let tail = self.window.samples.split_off(submitted_samples);
        let failed_until =
            self.window.start_time() + submitted_samples as f64 / SpeechWindow::SAMPLE_RATE;
        self.retract_partial(on_event);
        on_event(TranscriptEvent::Gap(self.pipeline.gap(
            self.window.start_time(),
            failed_until,
            DiscontinuityCause::DecodingFailure,
            None,
        )));
        self.reset();
        for (index, chunk) in tail.chunks(VAD_CHUNK_SAMPLES).enumerate() {
            let offset = (index * VAD_CHUNK_SAMPLES) as f64 / SpeechWindow::SAMPLE_RATE;
            self.window.append(chunk, failed_until + offset);
        }
        Ok(())
    }
}

fn worker_failure(error: &SttError) -> Option<ClassifiedFailure> {
    match error {
        SttError::WorkerDisconnected => Some(ClassifiedFailure::SpeechWorkerDisconnected),
        SttError::WorkerTimedOut => Some(ClassifiedFailure::SpeechWorkerTimedOut),
        _ => None,
    }
}
