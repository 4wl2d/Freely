use crate::whisper_models::WhisperModel;
use crate::{
    ModelInstallError, ModelInstaller, ModelManifest, SpeechDecodeIntent, SpeechEngine,
    SpeechHypothesis, SttError,
};
use parking_lot::Mutex;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

const MAXIMUM_WINDOW_SAMPLES: usize = 30 * 16_000;

/// Windowed CPU inference over one checked, multilingual whisper.cpp model.
pub struct WhisperCppEngine {
    directory: PathBuf,
    manifest: ModelManifest,
    language: Option<&'static str>,
    context: Mutex<Option<WhisperContext>>,
}

impl WhisperCppEngine {
    pub fn new(
        model: &WhisperModel,
        directory: impl Into<PathBuf>,
        language: Option<&str>,
    ) -> Result<Self, SttError> {
        let language = normalize_whisper_language(language)?;
        Ok(Self {
            directory: directory.into(),
            manifest: model.manifest().clone(),
            language,
            context: Mutex::new(None),
        })
    }
}

impl SpeechEngine for WhisperCppEngine {
    fn ensure_loaded(&self) -> Result<(), SttError> {
        self.ensure_loaded_with_cancel(&AtomicBool::new(false))
    }

    fn ensure_loaded_with_cancel(&self, cancel: &AtomicBool) -> Result<(), SttError> {
        check_cancel(cancel)?;
        let mut current = self.context.lock();
        check_cancel(cancel)?;
        if current.is_some() {
            return Ok(());
        }

        ModelInstaller::verify_directory(&self.directory, &self.manifest, cancel).map_err(
            |error| {
                if error == ModelInstallError::Cancelled {
                    SttError::Cancelled
                } else {
                    SttError::LoadFailed("Whisper model verification failed.".into())
                }
            },
        )?;
        check_cancel(cancel)?;

        // Both backends would otherwise write native diagnostics directly to stderr.
        whisper_rs::install_logging_hooks();
        let mut parameters = WhisperContextParameters::default();
        parameters.use_gpu(false);
        let weights = self.directory.join(&self.manifest.files[0].path);
        let context = WhisperContext::new_with_params(weights, parameters)
            .map_err(|_| SttError::LoadFailed("Whisper could not load the model.".into()))?;
        check_cancel(cancel)?;
        if !context.is_multilingual() {
            return Err(SttError::LoadFailed(
                "Whisper needs multilingual model weights.".into(),
            ));
        }
        *current = Some(context);
        Ok(())
    }

    fn unload(&self) {
        self.context.lock().take();
    }

    fn is_loaded(&self) -> bool {
        self.context.lock().is_some()
    }

    fn backend_name(&self) -> &'static str {
        "whisper-cpp-cpu"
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
        check_cancel(cancel)?;
        if samples.is_empty()
            || samples.len() > MAXIMUM_WINDOW_SAMPLES
            || samples.iter().any(|sample| !sample.is_finite())
        {
            return Err(SttError::InvalidWindow(
                "Expected up to 30 seconds of finite 16 kHz audio.".into(),
            ));
        }
        let guard = self.context.lock();
        check_cancel(cancel)?;
        let context = guard.as_ref().ok_or(SttError::NotLoaded)?;
        let started = Instant::now();
        let mut state = context.create_state().map_err(|_| inference_failed())?;
        let mut parameters = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        if intent == SpeechDecodeIntent::Partial {
            // Skip temperature fallback on speculative windows. The next revision
            // has more context and the final still uses whisper.cpp's full search.
            parameters.set_temperature_inc(0.0);
        }
        parameters.set_n_threads(
            std::thread::available_parallelism().map_or(1, |parallelism| parallelism.get().min(4))
                as i32,
        );
        parameters.set_language(self.language);
        parameters.set_translate(false);
        parameters.set_no_context(true);
        parameters.set_no_timestamps(true);
        parameters.set_print_special(false);
        parameters.set_print_progress(false);
        parameters.set_print_realtime(false);
        parameters.set_print_timestamps(false);
        // whisper_full is synchronous and this state is dropped before the borrowed flag.
        // The callback only reads a shared atomic and never panics or mutates C state.
        unsafe {
            parameters.set_abort_callback(Some(abort_if_cancelled));
            parameters.set_abort_callback_user_data(std::ptr::from_ref(cancel).cast_mut().cast());
        }
        let result = state.full(parameters, samples);
        check_cancel(cancel)?;
        result.map_err(|_| inference_failed())?;
        let mut text = String::new();
        let mut token_count = 0;
        for segment in state.as_iter() {
            let segment_text = segment.to_str_lossy().map_err(|_| inference_failed())?;
            text.push_str(&segment_text);
            token_count += segment.n_tokens().max(0) as usize;
        }
        check_cancel(cancel)?;
        Ok(SpeechHypothesis {
            text: text.trim().to_owned(),
            confidence: None,
            token_count,
            processing_ms: started.elapsed().as_secs_f64() * 1000.0,
        })
    }
}

/// Resolves a saved language code, name, or locale to the code understood by
/// whisper.cpp. An omitted language or `auto` enables automatic detection.
pub fn normalize_whisper_language(
    language: Option<&str>,
) -> Result<Option<&'static str>, SttError> {
    let unsupported = || SttError::InvalidManifest("Unsupported Whisper language.".into());
    let Some(language) = language.filter(|value| !value.eq_ignore_ascii_case("auto")) else {
        return Ok(None);
    };
    if language.is_empty() || language.contains('\0') {
        return Err(unsupported());
    }
    let primary = match language.split_once('-') {
        Some((primary, subtags))
            if (2..=3).contains(&primary.len())
                && primary.bytes().all(|byte| byte.is_ascii_alphabetic())
                && subtags.split('-').all(|subtag| {
                    (1..=8).contains(&subtag.len())
                        && subtag.bytes().all(|byte| byte.is_ascii_alphanumeric())
                }) =>
        {
            primary
        }
        Some(_) => return Err(unsupported()),
        None => language,
    };
    whisper_rs::get_lang_id(&primary.to_ascii_lowercase())
        .and_then(whisper_rs::get_lang_str)
        .map(Some)
        .ok_or_else(unsupported)
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), SttError> {
    if cancel.load(Ordering::Acquire) {
        return Err(SttError::Cancelled);
    }
    Ok(())
}

fn inference_failed() -> SttError {
    SttError::InferenceFailed("Whisper could not decode the selected audio window.".into())
}

unsafe extern "C" fn abort_if_cancelled(data: *mut c_void) -> bool {
    // SAFETY: the caller passes an AtomicBool that outlives the synchronous decode.
    unsafe { &*data.cast::<AtomicBool>() }.load(Ordering::Acquire)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::whisper_models::whisper_models;

    #[test]
    fn resolves_saved_whisper_languages_without_changing_the_selected_language() {
        for (input, expected) in [
            (Some("russian"), Some("ru")),
            (Some("en"), Some("en")),
            (Some("en-US"), Some("en")),
            (Some("ru-RU"), Some("ru")),
            (Some("zh-Hant-TW"), Some("zh")),
            (Some("auto"), None),
            (None, None),
        ] {
            assert_eq!(normalize_whisper_language(input).unwrap(), expected);
        }
        for input in ["not-a-language", "zz-US", "en--US", "ru\0"] {
            assert!(
                normalize_whisper_language(Some(input)).is_err(),
                "{input:?}"
            );
        }
    }

    #[test]
    fn honors_cancellation_before_loading_whisper() {
        let directory = tempfile::tempdir().unwrap();
        let model = &whisper_models().unwrap()[0];
        let engine = WhisperCppEngine::new(model, directory.path(), Some("ru")).unwrap();
        let cancelled = AtomicBool::new(true);
        assert!(matches!(
            engine.ensure_loaded_with_cancel(&cancelled),
            Err(SttError::Cancelled)
        ));
        assert!(matches!(
            engine.transcribe(&[0.0], &cancelled),
            Err(SttError::Cancelled)
        ));
        assert!(!engine.is_loaded());
    }
}
