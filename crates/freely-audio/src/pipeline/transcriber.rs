//! The local recognizer contract and bridge to the shared inference worker.

use freely_core::AudioSource;
#[cfg(feature = "speech-benchmark")]
use freely_core::{SegmentId, SourceEpoch};
use freely_stt::{SingleModelWorker, SpeechDecodeIntent, SpeechHypothesis, SttError, SttSource};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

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

/// Binds one source epoch to the model shared by the microphone and system audio.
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
        self.worker
            .submit_shared_with_intent(self.source, self.epoch, samples, intent)
            .recv_with_cancel(cancel)
    }

    fn stop(&self) {
        self.worker.retire_source(self.source, self.epoch);
    }
}
