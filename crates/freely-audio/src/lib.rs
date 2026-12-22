//! Native capture callbacks push mono frames into [`AudioIngress`]. One
//! [`SourcePipeline`] per source epoch drains it outside the callback. Local
//! engines receive bounded speech windows, while streaming adapters receive
//! only newly captured in-session frames through [`StreamingSpeechIo`].

pub mod ingress;
pub mod pipeline;
pub mod resampler;
pub mod vad;

pub use ingress::{
    mixdown_f32_interleaved, mixdown_f32_planar, mixdown_i16_interleaved, mixdown_i32_interleaved,
    AudioCaptureError, AudioIngress, AudioIngressBatch, AudioIngressSnapshot, CapturedAudio,
    CapturedAudioLoss, RealtimeCaptureFailure, LOCAL_QUEUE_SECONDS,
};
#[cfg(feature = "speech-benchmark")]
pub use pipeline::BenchmarkDecodeTiming;
pub use pipeline::{
    monotonic_uptime_seconds, SourcePipeline, SourceProcessingMetrics, SpeechStreamFuture,
    SpeechTranscribing, StreamingSpeechInput, StreamingSpeechIo, StreamingSpeechOutput,
    StreamingSpeechSource, StreamingSpeechTranscribing, WorkerTranscriberAdapter,
};
pub use resampler::AudioNormalizer;
pub use vad::SpeechWindow;
