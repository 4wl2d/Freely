//! Verified model installation, ONNX Runtime initialization and session
//! ownership. Native tensor operations live in the runner. Window policies
//! and token decoding are shared with Core ML in freely_stt::tdt.

mod runner;

use freely_stt::tdt::{transcribe_window_tdt_with_intent, TdtConfig, TdtVocabulary};
use freely_stt::{
    ModelInstallError, ModelInstaller, ModelManifest, SpeechDecodeIntent, SpeechEngine,
    SpeechHypothesis, SttError,
};
use ort::environment::Environment;
use ort::session::Session;
use parking_lot::Mutex;
use runner::OrtRunner;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

const TRANSDUCER_MANIFEST: &[u8] = include_bytes!("../models/parakeet-v3-sherpa-onnx-int8.json");
const PREPROCESSOR_MANIFEST: &[u8] = include_bytes!("../models/nemo128-onnx.json");

/// The transducer and preprocessor come from separate pinned publishers. Each installer
/// validates its own revision and hashes before publishing or returning its files.
pub struct OrtModelInstallation {
    pub transducer: ModelInstaller,
    /// Keep the extra ONNX-only installer off the stack so selecting Parakeet
    /// and selecting a single-model backend need comparable storage.
    pub preprocessor: Box<ModelInstaller>,
}

impl OrtModelInstallation {
    pub fn new(model_root: impl AsRef<Path>) -> Result<Self, ModelInstallError> {
        let root = model_root.as_ref();
        Ok(Self {
            transducer: ModelInstaller::new(
                root,
                ModelManifest::from_json_bytes(TRANSDUCER_MANIFEST)?,
            )?,
            preprocessor: Box::new(ModelInstaller::new(
                root,
                ModelManifest::from_json_bytes(PREPROCESSOR_MANIFEST)?,
            )?),
        })
    }
}

struct LoadedOrtModels {
    preprocessor: Mutex<Session>,
    encoder: Mutex<Session>,
    decoder: Mutex<Session>,
    joint: Mutex<Session>,
    vocab: TdtVocabulary,
}

#[derive(Clone, Copy)]
enum MelCrop {
    Disabled,
    #[cfg(any(target_os = "windows", test))]
    AllInitialPasses,
    #[cfg(any(target_os = "windows", test))]
    PartialOnly,
}

impl MelCrop {
    fn applies_to(self, intent: SpeechDecodeIntent) -> bool {
        match (self, intent) {
            (Self::Disabled, _) => false,
            #[cfg(any(target_os = "windows", test))]
            (Self::AllInitialPasses, _) => true,
            #[cfg(any(target_os = "windows", test))]
            (Self::PartialOnly, intent) => intent == SpeechDecodeIntent::Partial,
        }
    }
}

/// Windows (and cross-platform CPU MLAS) quantized INT8 Parakeet TDT v3 speech engine via `ort`.
///
/// Shares the exact same `transcribe_window_tdt` greedy decoder and `SpeechEngine` trait as
/// macOS `CoreMlTdtEngine`. Loads one immutable session set and drops it cleanly on `unload()`.
pub struct OrtInt8TdtEngine {
    installation: OrtModelInstallation,
    config: TdtConfig,
    intra_threads: usize,
    disable_intra_op_spinning: bool,
    mel_crop: MelCrop,
    loaded: Mutex<Option<LoadedOrtModels>>,
}

impl OrtInt8TdtEngine {
    /// Uses the separate model directories published by `OrtModelInstallation` under this root.
    pub fn new(model_root: impl AsRef<Path>) -> Result<Self, ModelInstallError> {
        let threads = std::thread::available_parallelism()
            .map(|n| n.get().clamp(2, 6))
            .unwrap_or(4);
        Ok(Self {
            installation: OrtModelInstallation::new(model_root)?,
            config: TdtConfig::default(),
            intra_threads: threads,
            disable_intra_op_spinning: false,
            mel_crop: MelCrop::Disabled,
            loaded: Mutex::new(None),
        })
    }

    pub fn with_intra_threads(mut self, threads: usize) -> Self {
        self.intra_threads = threads.max(1);
        self
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn without_intra_op_spinning(mut self) -> Self {
        self.disable_intra_op_spinning = true;
        self
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn with_cropped_actual_mel(mut self) -> Self {
        self.mel_crop = MelCrop::AllInitialPasses;
        self
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn with_cropped_partial_actual_mel(mut self) -> Self {
        self.mel_crop = MelCrop::PartialOnly;
        self
    }

    fn load_session(
        &self,
        env: &Environment,
        directory: &Path,
        filename: &str,
    ) -> Result<Session, SttError> {
        let mut options = Session::builder(env)
            .map_err(|e| SttError::LoadFailed(format!("ort builder: {e}")))?
            .with_intra_threads(self.intra_threads)
            .map_err(|e| SttError::LoadFailed(format!("ort threads: {e}")))?;
        if self.disable_intra_op_spinning {
            options = options
                .with_intra_op_spinning(false)
                .map_err(|e| SttError::LoadFailed(format!("ort intra-op spinning: {e}")))?;
        }
        options
            .commit_from_file(directory.join(filename))
            .map_err(|e| SttError::LoadFailed(format!("{filename}: {e}")))
    }

    fn load_inner(&self, cancel: &AtomicBool) -> Result<LoadedOrtModels, SttError> {
        let model = self
            .installation
            .transducer
            .verified_installation(cancel)
            .map_err(model_error)?;
        let preprocessor = self
            .installation
            .preprocessor
            .verified_installation(cancel)
            .map_err(model_error)?;
        let vocab = parse_tokens(
            &std::fs::read_to_string(model.join("tokens.txt"))?,
            self.config.blank_id,
        )?;
        if cancel.load(Ordering::Acquire) {
            return Err(SttError::Cancelled);
        }
        let env = shared_environment()?;
        let preprocessor = self.load_session(&env, &preprocessor, "nemo128.onnx")?;
        let encoder = self.load_session(&env, &model, "encoder.int8.onnx")?;
        let decoder = self.load_session(&env, &model, "decoder.int8.onnx")?;
        let joint = self.load_session(&env, &model, "joiner.int8.onnx")?;
        Ok(LoadedOrtModels {
            preprocessor: Mutex::new(preprocessor),
            encoder: Mutex::new(encoder),
            decoder: Mutex::new(decoder),
            joint: Mutex::new(joint),
            vocab,
        })
    }
}

fn model_error(error: ModelInstallError) -> SttError {
    match error {
        ModelInstallError::Cancelled => SttError::Cancelled,
        other => SttError::LoadFailed(other.to_string()),
    }
}

fn parse_tokens(text: &str, blank_id: i32) -> Result<TdtVocabulary, SttError> {
    let invalid = || SttError::InvalidManifest("invalid Parakeet ONNX token table".into());
    let mut tokens = HashMap::new();
    for line in text.lines() {
        let (piece, id) = line.rsplit_once(' ').ok_or_else(invalid)?;
        let id: i32 = id.parse().map_err(|_| invalid())?;
        if !(0..=blank_id).contains(&id) || tokens.insert(id, piece.to_string()).is_some() {
            return Err(invalid());
        }
    }
    if tokens.len() != blank_id as usize + 1
        || tokens.get(&blank_id).map(String::as_str) != Some("<blk>")
    {
        return Err(invalid());
    }
    Ok(TdtVocabulary::from_map(tokens))
}

/// Initializes the same native runtime that loads the speech models.
/// This does not require any model weights or start a capture session.
pub fn verify_runtime() -> Result<(), SttError> {
    shared_environment().map(|_| ())
}

fn shared_environment() -> Result<Environment, SttError> {
    // ort permits one process-wide environment. Release model sessions on unload and reuse
    // the environment for retries and future sessions.
    static ENVIRONMENT: Mutex<Option<Environment>> = Mutex::new(None);
    let mut shared = ENVIRONMENT.lock();
    if let Some(environment) = shared.as_ref() {
        return Ok(environment.clone());
    }
    let path = match std::env::var_os("ORT_DYLIB_PATH").filter(|value| !value.is_empty()) {
        Some(path) if Path::new(&path).is_absolute() => PathBuf::from(path),
        Some(_) => {
            return Err(SttError::LoadFailed(
                "ORT_DYLIB_PATH must be absolute".into(),
            ))
        }
        None => std::env::current_exe()?.with_file_name(format!(
            "{}onnxruntime{}",
            std::env::consts::DLL_PREFIX,
            std::env::consts::DLL_SUFFIX
        )),
    };
    // Explicit dynamic loading returns an error when the library is absent or incompatible.
    let environment = ort::init_from(&path)
        .map_err(|_| {
            SttError::LoadFailed("ONNX Runtime library is missing or incompatible".into())
        })?
        .with_name("freely-stt")
        .with_telemetry(false)
        .build()
        .map_err(|error| SttError::LoadFailed(format!("ort environment: {error}")))?;
    *shared = Some(environment.clone());
    Ok(environment)
}

impl SpeechEngine for OrtInt8TdtEngine {
    fn ensure_loaded(&self) -> Result<(), SttError> {
        let mut guard = self.loaded.lock();
        if guard.is_none() {
            *guard = Some(self.load_inner(&AtomicBool::new(false))?);
        }
        Ok(())
    }

    fn unload(&self) {
        let mut guard = self.loaded.lock();
        *guard = None;
    }

    fn is_loaded(&self) -> bool {
        self.loaded.lock().is_some()
    }

    fn backend_name(&self) -> &'static str {
        "ort-int8-tdt-v3"
    }

    fn transcribe(
        &self,
        samples: &[f32],
        cancel: &AtomicBool,
    ) -> Result<SpeechHypothesis, SttError> {
        self.transcribe_with_intent(samples, cancel, SpeechDecodeIntent::Final)
    }

    fn transcribe_with_intent(
        &self,
        samples: &[f32],
        cancel: &AtomicBool,
        intent: SpeechDecodeIntent,
    ) -> Result<SpeechHypothesis, SttError> {
        if cancel.load(Ordering::Acquire) {
            return Err(SttError::Cancelled);
        }
        let mut guard = self.loaded.lock();
        if cancel.load(Ordering::Acquire) {
            return Err(SttError::Cancelled);
        }
        if guard.is_none() {
            *guard = Some(self.load_inner(cancel)?);
        }
        let models = guard.as_ref().ok_or(SttError::NotLoaded)?;
        let runner = OrtRunner {
            models,
            config: &self.config,
            crop_actual_mel: self.mel_crop.applies_to(intent),
        };
        transcribe_window_tdt_with_intent(
            &runner,
            &models.vocab,
            &self.config,
            samples,
            cancel,
            intent,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine_without_model() -> OrtInt8TdtEngine {
        OrtInt8TdtEngine::new(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml")).unwrap()
    }

    #[test]
    fn partial_only_crop_preserves_the_uncropped_final_policy() {
        assert!(!MelCrop::Disabled.applies_to(SpeechDecodeIntent::Partial));
        assert!(!MelCrop::Disabled.applies_to(SpeechDecodeIntent::Final));
        assert!(MelCrop::AllInitialPasses.applies_to(SpeechDecodeIntent::Partial));
        assert!(MelCrop::AllInitialPasses.applies_to(SpeechDecodeIntent::Final));
        assert!(MelCrop::PartialOnly.applies_to(SpeechDecodeIntent::Partial));
        assert!(!MelCrop::PartialOnly.applies_to(SpeechDecodeIntent::Final));
    }

    #[test]
    fn incomplete_bundle_fails_before_loading_the_runtime() {
        let engine = engine_without_model();
        assert!(matches!(
            engine.ensure_loaded(),
            Err(SttError::LoadFailed(_))
        ));
        assert!(!engine.is_loaded());
    }

    #[test]
    fn cancelled_transcription_does_not_load_the_bundle() {
        let engine = engine_without_model();
        assert!(matches!(
            engine.transcribe(&[], &AtomicBool::new(true)),
            Err(SttError::Cancelled)
        ));
        assert!(!engine.is_loaded());
    }

    #[test]
    fn parses_sentencepiece_token_table_with_exact_blank_id() {
        let vocabulary = parse_tokens("▁hello 0\n▁world 1\n<blk> 2\n", 2).unwrap();
        assert_eq!(vocabulary.decode_tokens(&[0, 1]), "hello world");
        assert!(parse_tokens("▁hello 0\n▁world 0\n<blk> 2\n", 2).is_err());
        assert!(parse_tokens("▁hello 0\n<blk> 1\n▁world 2\n", 2).is_err());
    }
}
