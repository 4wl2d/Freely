//! Local speech engines and their shared scheduling and model lifecycle.
//! Platform crates supply native runners. The audio pipeline sends partial or
//! final windows through [`SingleModelWorker`] with one epoch per source.

pub mod installer;
pub mod tdt;
#[cfg(feature = "whisper")]
pub mod whisper_cpp;
pub mod whisper_models;
pub mod worker;
pub mod worker_protocol;

use std::sync::atomic::{AtomicBool, Ordering};
use thiserror::Error;

pub use installer::{
    ModelInstallError, ModelInstallProgress, ModelInstaller, ModelManifest, ModelManifestFile,
};
pub use tdt::{EncodedFrames, JointDecision, TdtConfig, TdtLstmState, TdtRunner, TdtVocabulary};
pub use worker::{SingleModelWorker, WorkerRequestHandle, WorkerStats};

/// Mono PCM input rate shared by the local engines and voice activity detector.
pub const LOCAL_SAMPLE_RATE: usize = 16_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SttSource {
    LocalUser,
    SystemAudio,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeechDecodeIntent {
    Partial,
    Final,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SpeechHypothesis {
    pub text: String,
    pub confidence: Option<f32>,
    pub token_count: usize,
    pub processing_ms: f64,
}

/// A cloud transcription failure. Its text reaches the user when a source
/// stops, so it names the service as the panels do and says what to try.
/// The panels translate it with `cloud_speech::failure_copy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, Error)]
#[serde(rename_all = "camelCase")]
pub enum CloudSpeechError {
    #[error(
        "The cloud transcription settings are not valid. Check the region, model and language."
    )]
    Configuration,
    #[error("The cloud transcription service refused the credentials. Check them in the cloud transcription settings.")]
    Authentication,
    #[error(
        "The cloud transcription service limited this connection. Wait a moment, then try again."
    )]
    RateLimited,
    #[error("The cloud transcription service rejected the request. Check the model, language and account.")]
    Rejected,
    #[error(
        "The cloud transcription service redirected the connection. Check the server address."
    )]
    RedirectDenied,
    #[error("The cloud transcription service is unavailable. Wait a moment, then try again.")]
    Unavailable,
    #[error("The cloud transcription service did not answer in time. Check your internet connection, then try again.")]
    TimedOut,
    #[error("The connection to the cloud transcription service closed. Check your internet connection, then try again.")]
    Disconnected,
    #[error("The cloud transcription service could not read the audio. Try again.")]
    InvalidAudio,
    #[error("The cloud transcription service sent an unexpected response. Try again.")]
    Protocol,
}

impl CloudSpeechError {
    pub const ALL: [Self; 10] = [
        Self::Configuration,
        Self::Authentication,
        Self::RateLimited,
        Self::Rejected,
        Self::RedirectDenied,
        Self::Unavailable,
        Self::TimedOut,
        Self::Disconnected,
        Self::InvalidAudio,
        Self::Protocol,
    ];

    /// The failure a session reported as text.
    pub fn from_message(message: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|error| error.to_string() == message)
    }
}

#[derive(Debug, Error)]
pub enum SttError {
    #[error("speech model is not loaded")]
    NotLoaded,
    #[error("invalid analysis window ({0})")]
    InvalidWindow(String),
    #[error("inference cancelled")]
    Cancelled,
    #[error("invalid model manifest or vocabulary: {0}")]
    InvalidManifest(String),
    #[error("model load failed: {0}")]
    LoadFailed(String),
    #[error("inference failed: {0}")]
    InferenceFailed(String),
    /// Local decoder transport broke before delivering a hypothesis.
    #[error("local speech worker disconnected during inference")]
    WorkerDisconnected,
    /// The local worker reached its decode deadline and its cleanup was confirmed.
    #[error("local speech worker timed out during inference")]
    WorkerTimedOut,
    #[error(transparent)]
    CloudSpeech(#[from] CloudSpeechError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

pub trait SpeechEngine: Send + Sync {
    fn ensure_loaded(&self) -> Result<(), SttError>;
    fn ensure_loaded_with_cancel(&self, cancel: &AtomicBool) -> Result<(), SttError> {
        if cancel.load(Ordering::Acquire) {
            return Err(SttError::Cancelled);
        }
        self.ensure_loaded()
    }
    fn unload(&self);
    fn is_loaded(&self) -> bool;
    fn backend_name(&self) -> &'static str;
    fn transcribe(
        &self,
        samples: &[f32],
        cancel: &AtomicBool,
    ) -> Result<SpeechHypothesis, SttError>;

    fn transcribe_with_intent(
        &self,
        samples: &[f32],
        cancel: &AtomicBool,
        _intent: SpeechDecodeIntent,
    ) -> Result<SpeechHypothesis, SttError> {
        self.transcribe(samples, cancel)
    }
}
