pub mod installer;
pub mod tdt;
pub mod worker;

use std::sync::atomic::{AtomicBool, Ordering};
use thiserror::Error;

pub use installer::{
    ModelInstallError, ModelInstallProgress, ModelInstaller, ModelManifest, ModelManifestFile,
};
pub use tdt::{EncodedFrames, JointDecision, TdtConfig, TdtLstmState, TdtRunner, TdtVocabulary};
pub use worker::{SingleModelWorker, WorkerRequestHandle, WorkerStats};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SttSource {
    LocalUser,
    SystemAudio,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SpeechHypothesis {
    pub text: String,
    pub confidence: Option<f32>,
    pub token_count: usize,
    pub processing_ms: f64,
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
}
