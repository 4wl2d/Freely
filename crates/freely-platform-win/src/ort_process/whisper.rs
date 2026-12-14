use super::protocol::serve;
use super::{ProcessEngine, WorkerBackend, WHISPER_MAX_MODEL_SAMPLES};
use freely_stt::whisper_cpp::{normalize_whisper_language, WhisperCppEngine};
use freely_stt::whisper_models::{whisper_models, WhisperModel};
use freely_stt::{SpeechDecodeIntent, SpeechEngine, SpeechHypothesis, SttError};
use std::io;
use std::path::Path;
use std::sync::atomic::AtomicBool;

pub const WHISPER_WORKER_FLAG: &str = "--internal-whisper-worker";

/// A supervised Whisper process shared across audio sources for one exact
/// bundled multilingual model. The parent never loads the model or runs inference.
pub struct WhisperProcessEngine(ProcessEngine);

impl WhisperProcessEngine {
    pub fn new(
        model_root: impl AsRef<Path>,
        executable: impl AsRef<Path>,
        model_id: &str,
        language: Option<&str>,
    ) -> Result<Self, SttError> {
        let root = model_root.as_ref();
        let model = resolve_model(root, model_id)?;
        let language = normalize_whisper_language(language)?;
        Ok(Self(ProcessEngine::new(
            root,
            executable.as_ref(),
            WorkerBackend::Whisper {
                model_id: model.manifest().id.clone(),
                language,
            },
        )))
    }

    pub fn worker_pid(&self) -> Option<u32> {
        self.0.worker_pid()
    }
}

impl SpeechEngine for WhisperProcessEngine {
    fn ensure_loaded(&self) -> Result<(), SttError> {
        self.0.ensure_loaded()
    }

    fn ensure_loaded_with_cancel(&self, cancel: &AtomicBool) -> Result<(), SttError> {
        self.0.ensure_loaded_with_cancel(cancel)
    }

    fn unload(&self) {
        self.0.unload();
    }

    fn is_loaded(&self) -> bool {
        self.0.is_loaded()
    }

    fn backend_name(&self) -> &'static str {
        "whisper-process-cpu"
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
        self.0.transcribe(samples, cancel, intent)
    }
}

pub fn run_whisper_worker(
    model_root: impl AsRef<Path>,
    model_id: &str,
    language: Option<&str>,
) -> Result<(), SttError> {
    let root = model_root.as_ref();
    let model = resolve_model(root, model_id)?;
    let installer = model.installer(root).map_err(|_| {
        SttError::LoadFailed("Could not resolve the selected Whisper installation.".into())
    })?;
    let engine = WhisperCppEngine::new(model, installer.installation_path(), language)?;
    serve(
        io::stdin(),
        io::stdout().lock(),
        &engine,
        WHISPER_MAX_MODEL_SAMPLES,
    )
}

fn resolve_model(root: &Path, model_id: &str) -> Result<&'static WhisperModel, SttError> {
    if !root.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Whisper worker model path must be absolute",
        )
        .into());
    }
    whisper_models()
        .map_err(|_| {
            SttError::InvalidManifest("Could not read the bundled Whisper catalog.".into())
        })?
        .iter()
        .find(|model| model.manifest().id == model_id)
        .ok_or_else(|| SttError::InvalidManifest("Choose an exact bundled Whisper model.".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_requires_an_absolute_root_and_an_exact_multilingual_manifest() {
        let root = Path::new(r"C:\Freely\fixture-models");
        let available = whisper_models().unwrap();
        let model = available
            .iter()
            .find(|model| model.is_fast_recommendation())
            .unwrap();
        let model_id = model.manifest().id.as_str();
        assert_eq!(
            resolve_model(root, model_id).unwrap().manifest().id,
            model_id
        );
        assert!(matches!(
            resolve_model(root, &model_id.to_uppercase()),
            Err(SttError::InvalidManifest(_))
        ));
        assert!(matches!(
            resolve_model(root, "whisper-base.en"),
            Err(SttError::InvalidManifest(_))
        ));
        assert!(resolve_model(Path::new("relative-models"), model_id).is_err());
    }
}
