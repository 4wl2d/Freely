use freely_stt::tdt::{
    transcribe_window_tdt_with_intent, EncodedFrames, JointDecision, TdtConfig, TdtLstmState,
    TdtRunner, TdtVocabulary, DECODER_HIDDEN_SIZE, DECODER_LAYERS, ENCODER_HIDDEN_SIZE,
    MAX_MODEL_SAMPLES,
};
use freely_stt::{
    ModelInstallError, ModelInstaller, ModelManifest, SpeechDecodeIntent, SpeechEngine,
    SpeechHypothesis, SttError,
};
use ort::environment::Environment;
use ort::session::{Session, SessionOutputs};
use ort::value::Tensor;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

const TRANSDUCER_MANIFEST: &[u8] = include_bytes!("../models/parakeet-v3-sherpa-onnx-int8.json");
const PREPROCESSOR_MANIFEST: &[u8] = include_bytes!("../models/nemo128-onnx.json");

/// The transducer and preprocessor come from separate pinned publishers. Each installer
/// validates its own revision and hashes before publishing or returning its files.
pub struct OrtModelInstallation {
    pub transducer: ModelInstaller,
    pub preprocessor: ModelInstaller,
}

impl OrtModelInstallation {
    pub fn new(model_root: impl AsRef<Path>) -> Result<Self, ModelInstallError> {
        let root = model_root.as_ref();
        Ok(Self {
            transducer: ModelInstaller::new(
                root,
                ModelManifest::from_json_bytes(TRANSDUCER_MANIFEST)?,
            )?,
            preprocessor: ModelInstaller::new(
                root,
                ModelManifest::from_json_bytes(PREPROCESSOR_MANIFEST)?,
            )?,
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

struct OrtRunner<'a> {
    models: &'a LoadedOrtModels,
    crop_actual_mel: bool,
}

fn crop_zero_mel_padding(
    mel: &[f32],
    frequencies: usize,
    padded_frames: usize,
    retained_frames: usize,
) -> Result<Vec<f32>, SttError> {
    if retained_frames == 0
        || retained_frames >= padded_frames
        || padded_frames.checked_mul(frequencies) != Some(mel.len())
    {
        return Err(SttError::InferenceFailed(
            "invalid ONNX mel crop shape".into(),
        ));
    }
    let mut cropped = Vec::with_capacity(frequencies * retained_frames);
    for row in mel.chunks_exact(padded_frames) {
        let (prefix, padding) = row.split_at(retained_frames);
        if padding.iter().any(|value| *value != 0.0) {
            return Err(SttError::InferenceFailed("nonzero ONNX mel padding".into()));
        }
        cropped.extend_from_slice(prefix);
    }
    Ok(cropped)
}

impl OrtRunner<'_> {
    fn encode_mel(
        &self,
        padded_audio: &[f32],
        declared_audio_len: usize,
        encoder_full_mel: bool,
        crop_actual_mel: bool,
        cancel: &AtomicBool,
    ) -> Result<EncodedFrames, SttError> {
        if cancel.load(Ordering::Relaxed) {
            return Err(SttError::Cancelled);
        }

        let audio_tensor = Tensor::from_array((
            [1usize, MAX_MODEL_SAMPLES],
            padded_audio[..MAX_MODEL_SAMPLES].to_vec(),
        ))
        .map_err(|e| SttError::InferenceFailed(format!("audio tensor: {e}")))?;
        let len_tensor = Tensor::from_array(([1usize], vec![declared_audio_len as i64]))
            .map_err(|e| SttError::InferenceFailed(format!("len tensor: {e}")))?;

        let (mel_shape, mel_vec, mel_len) = {
            let mut pre = self.models.preprocessor.lock();
            let outputs = pre
                .run(ort::inputs![
                    "waveforms" => audio_tensor,
                    "waveforms_lens" => len_tensor,
                ])
                .map_err(|e| SttError::InferenceFailed(format!("ort preprocessor: {e}")))?;
            require_outputs(&outputs, 2, "preprocessor")?;
            let (ms, md) = outputs[0]
                .try_extract_tensor::<f32>()
                .map_err(|e| SttError::InferenceFailed(format!("mel extract: {e}")))?;
            let (_, ml) = outputs[1]
                .try_extract_tensor::<i64>()
                .map_err(|e| SttError::InferenceFailed(format!("mel_len extract: {e}")))?;
            let [1, frequencies, frames] = ms[..] else {
                return Err(SttError::InferenceFailed("invalid ONNX mel shape".into()));
            };
            let [length] = ml else {
                return Err(SttError::InferenceFailed(
                    "invalid ONNX mel length tensor".into(),
                ));
            };
            if frequencies != 128 || frames <= 0 || !(0..=frames).contains(length) {
                return Err(SttError::InferenceFailed(
                    "invalid ONNX mel dimensions".into(),
                ));
            }
            let effective_ml = if encoder_full_mel { frames } else { *length };
            let (encoder_frames, mel) = if crop_actual_mel && 0 < *length && *length < frames {
                (
                    *length,
                    crop_zero_mel_padding(
                        md,
                        frequencies as usize,
                        frames as usize,
                        *length as usize,
                    )?,
                )
            } else {
                (frames, md.to_vec())
            };
            (
                [1, frequencies as usize, encoder_frames as usize],
                mel,
                effective_ml,
            )
        };

        if cancel.load(Ordering::Relaxed) {
            return Err(SttError::Cancelled);
        }

        let mel_tensor = Tensor::from_array((mel_shape, mel_vec))
            .map_err(|e| SttError::InferenceFailed(format!("mel tensor: {e}")))?;
        let mel_len_tensor = Tensor::from_array(([1usize], vec![mel_len]))
            .map_err(|e| SttError::InferenceFailed(format!("mel_len tensor: {e}")))?;

        let mut enc = self.models.encoder.lock();
        let enc_out = enc
            .run(ort::inputs![
                "audio_signal" => mel_tensor,
                "length" => mel_len_tensor,
            ])
            .map_err(|e| SttError::InferenceFailed(format!("ort encoder: {e}")))?;
        require_outputs(&enc_out, 2, "encoder")?;
        let (es, ed) = enc_out[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| SttError::InferenceFailed(format!("enc extract: {e}")))?;
        let (_, el) = enc_out[1]
            .try_extract_tensor::<i64>()
            .map_err(|e| SttError::InferenceFailed(format!("enc_len extract: {e}")))?;

        let [1, s1, s2] = es[..] else {
            return Err(SttError::InferenceFailed(
                "invalid ONNX encoder shape".into(),
            ));
        };
        let [valid_len] = el else {
            return Err(SttError::InferenceFailed(
                "invalid ONNX encoder length tensor".into(),
            ));
        };
        let s1 = s1 as usize;
        let s2 = s2 as usize;
        let valid_len = usize::try_from(*valid_len)
            .map_err(|_| SttError::InferenceFailed("invalid ONNX encoder length".into()))?;

        let (frames, data) = if s1 == ENCODER_HIDDEN_SIZE {
            // [1, 1024, T] -> transpose to [T, 1024]
            let frames = valid_len.min(s2);
            let mut out = vec![0.0f32; frames * ENCODER_HIDDEN_SIZE];
            for t in 0..frames {
                for h in 0..ENCODER_HIDDEN_SIZE {
                    out[t * ENCODER_HIDDEN_SIZE + h] = ed[h * s2 + t];
                }
            }
            (frames, out)
        } else if s2 == ENCODER_HIDDEN_SIZE {
            let frames = valid_len.min(s1);
            (frames, ed[..frames * ENCODER_HIDDEN_SIZE].to_vec())
        } else {
            return Err(SttError::InferenceFailed(format!(
                "unexpected ort encoder shape [1, {s1}, {s2}]"
            )));
        };

        Ok(EncodedFrames {
            data,
            valid_frames: frames,
            hidden_size: ENCODER_HIDDEN_SIZE,
        })
    }
}

impl TdtRunner for OrtRunner<'_> {
    fn run_actual_encoder(
        &self,
        padded_audio: &[f32],
        declared_audio_len: usize,
        cancel: &AtomicBool,
    ) -> Result<EncodedFrames, SttError> {
        self.encode_mel(
            padded_audio,
            declared_audio_len,
            false,
            self.crop_actual_mel,
            cancel,
        )
    }

    fn run_encoder(
        &self,
        padded_audio: &[f32],
        declared_audio_len: usize,
        encoder_full_mel: bool,
        cancel: &AtomicBool,
    ) -> Result<EncodedFrames, SttError> {
        self.encode_mel(
            padded_audio,
            declared_audio_len,
            encoder_full_mel,
            false,
            cancel,
        )
    }

    fn run_decoder(
        &self,
        target_token: i32,
        state: &mut TdtLstmState,
    ) -> Result<Vec<f32>, SttError> {
        let targets = Tensor::from_array(([1usize, 1], vec![target_token]))
            .map_err(|e| SttError::InferenceFailed(format!("targets: {e}")))?;
        let target_len = Tensor::from_array(([1usize], vec![1i32]))
            .map_err(|e| SttError::InferenceFailed(format!("target_len: {e}")))?;
        let h_in = Tensor::from_array(([DECODER_LAYERS, 1, DECODER_HIDDEN_SIZE], state.h.clone()))
            .map_err(|e| SttError::InferenceFailed(format!("h_in: {e}")))?;
        let c_in = Tensor::from_array(([DECODER_LAYERS, 1, DECODER_HIDDEN_SIZE], state.c.clone()))
            .map_err(|e| SttError::InferenceFailed(format!("c_in: {e}")))?;

        let mut dec = self.models.decoder.lock();
        let outputs = dec
            .run(ort::inputs![
                "targets" => targets,
                "target_length" => target_len,
                "states.1" => h_in,
                "onnx::Slice_3" => c_in,
            ])
            .map_err(|e| SttError::InferenceFailed(format!("ort decoder: {e}")))?;
        require_outputs(&outputs, 4, "decoder")?;

        let (_, proj) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| SttError::InferenceFailed(format!("dec proj: {e}")))?;
        let (_, h_out) = outputs[2]
            .try_extract_tensor::<f32>()
            .map_err(|e| SttError::InferenceFailed(format!("h_out: {e}")))?;
        let (_, c_out) = outputs[3]
            .try_extract_tensor::<f32>()
            .map_err(|e| SttError::InferenceFailed(format!("c_out: {e}")))?;

        if proj.len() != DECODER_HIDDEN_SIZE
            || h_out.len() != state.h.len()
            || c_out.len() != state.c.len()
        {
            return Err(SttError::InferenceFailed(
                "invalid ONNX decoder output dimensions".into(),
            ));
        }
        state.h.copy_from_slice(h_out);
        state.c.copy_from_slice(c_out);
        Ok(proj.to_vec())
    }

    fn run_joint(
        &self,
        encoder_frame: &[f32],
        decoder_proj: &[f32],
    ) -> Result<JointDecision, SttError> {
        let enc_t = Tensor::from_array(([1usize, ENCODER_HIDDEN_SIZE, 1], encoder_frame.to_vec()))
            .map_err(|e| SttError::InferenceFailed(format!("enc_step: {e}")))?;
        let dec_t = Tensor::from_array(([1usize, DECODER_HIDDEN_SIZE, 1], decoder_proj.to_vec()))
            .map_err(|e| SttError::InferenceFailed(format!("dec_step: {e}")))?;

        let mut joint = self.models.joint.lock();
        let outputs = joint
            .run(ort::inputs![
                "encoder_outputs" => enc_t,
                "decoder_outputs" => dec_t,
            ])
            .map_err(|e| SttError::InferenceFailed(format!("ort joint: {e}")))?;
        require_outputs(&outputs, 1, "joint")?;

        let (_, logits) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| SttError::InferenceFailed(format!("joint logits: {e}")))?;

        // Standard Parakeet TDT ONNX joint outputs [vocab + blank (8193) + 5 duration logits].
        let vocab_plus_blank = 8193usize;
        if logits.len() != vocab_plus_blank + 5 {
            return Err(SttError::InferenceFailed(format!(
                "invalid joint logits count: {}",
                logits.len()
            )));
        }
        let token_logits = &logits[..vocab_plus_blank];
        let dur_logits = &logits[vocab_plus_blank..vocab_plus_blank + 5];

        let (best_tok, best_tok_logit) = argmax(token_logits);
        let max_l = best_tok_logit;
        let sum_exp: f32 = token_logits.iter().map(|&x| (x - max_l).exp()).sum();
        let prob = if sum_exp > 0.0 { 1.0 / sum_exp } else { 0.0 };
        let (best_dur, _) = argmax(dur_logits);

        Ok(JointDecision {
            token_id: best_tok as i32,
            token_prob: prob,
            duration_bin: best_dur as i32,
        })
    }
}

fn require_outputs(
    outputs: &SessionOutputs<'_>,
    expected: usize,
    stage: &str,
) -> Result<(), SttError> {
    if outputs.len() == expected {
        Ok(())
    } else {
        Err(SttError::InferenceFailed(format!(
            "ONNX {stage} returned {} outputs, expected {expected}",
            outputs.len()
        )))
    }
}

fn argmax(slice: &[f32]) -> (usize, f32) {
    let mut best_idx = 0usize;
    let mut best_val = f32::NEG_INFINITY;
    for (i, &v) in slice.iter().enumerate() {
        if v > best_val {
            best_val = v;
            best_idx = i;
        }
    }
    (best_idx, best_val)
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
    fn mel_crop_preserves_each_row_prefix_without_reordering() {
        let mel = [1.0, 2.0, -0.0, 0.0, 3.0, -4.0, 0.0, 0.0];
        assert_eq!(
            crop_zero_mel_padding(&mel, 2, 4, 2).unwrap(),
            [1.0, 2.0, 3.0, -4.0]
        );
    }

    #[test]
    fn mel_crop_rejects_inconsistent_shape_or_nonzero_padding() {
        assert!(crop_zero_mel_padding(&[1.0, 0.0, 2.0], 2, 2, 1).is_err());
        assert!(crop_zero_mel_padding(&[1.0, 0.0, 2.0, 3.0], 2, 2, 1).is_err());
        assert!(crop_zero_mel_padding(&[1.0, 0.0], 1, 2, 0).is_err());
        assert!(crop_zero_mel_padding(&[1.0, 0.0], 1, 2, 2).is_err());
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
