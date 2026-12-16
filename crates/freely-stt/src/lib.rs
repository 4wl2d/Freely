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

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, Error)]
#[serde(rename_all = "camelCase")]
pub enum CloudSpeechError {
    #[error("The cloud speech configuration is invalid. Check the region, model and language.")]
    Configuration,
    #[error(
        "Cloud speech authentication failed. Verify the saved credentials in speech settings."
    )]
    Authentication,
    #[error(
        "The cloud speech provider limited this connection. Wait before resuming this source."
    )]
    RateLimited,
    #[error(
        "The cloud speech provider rejected the request. Check the model, language and account."
    )]
    Rejected,
    #[error("The cloud speech endpoint attempted a redirect. Check the connection settings.")]
    RedirectDenied,
    #[error("The cloud speech provider is unavailable. Resume this source to retry.")]
    Unavailable,
    #[error("The cloud speech connection timed out. Resume this source to retry.")]
    TimedOut,
    #[error("The cloud speech connection closed. Resume this source to reconnect.")]
    Disconnected,
    #[error("The cloud speech provider could not read the audio. Resume this source to retry.")]
    InvalidAudio,
    #[error(
        "The cloud speech provider returned an invalid response. Resume this source to retry."
    )]
    Protocol,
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
