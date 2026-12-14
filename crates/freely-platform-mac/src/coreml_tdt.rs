//! Direct Core ML model owner. The shared TDT decoder chooses the audio
//! windows and advances token state. This adapter runs the native model steps
//! with reusable feature providers and serialized scratch tensors.

mod tensor;

use tensor::{
    read_encoder, read_f32, read_f32_scalar, read_i32_scalar, write_f32, write_i32_scalar,
    write_padded_f32,
};

use freely_stt::tdt::{
    transcribe_window_tdt_with_intent, EncodedFrames, JointDecision, TdtConfig, TdtLstmState,
    TdtRunner, TdtVocabulary, DECODER_HIDDEN_SIZE, DECODER_LAYERS, ENCODER_HIDDEN_SIZE,
    MAX_MODEL_SAMPLES, SAMPLES_PER_ENCODER_FRAME,
};
use freely_stt::{SpeechDecodeIntent, SpeechEngine, SpeechHypothesis, SttError};
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::ProtocolObject;
use objc2::AnyThread;
use objc2_core_ml::{
    MLComputeUnits, MLDictionaryFeatureProvider, MLFeatureProvider, MLFeatureValue, MLModel,
    MLModelConfiguration, MLMultiArray, MLMultiArrayDataType, MLPredictionOptions,
};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSNumber, NSString, NSURL};
use parking_lot::Mutex;
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

struct LoadedCoreMlModels {
    preprocessor: Retained<MLModel>,
    encoder: Retained<MLModel>,
    decoder: Retained<MLModel>,
    joint: Retained<MLModel>,
    vocab: TdtVocabulary,
    // Preallocated scratch multi-arrays reused across steps inside the serialized worker.
    audio_array: Retained<MLMultiArray>,
    audio_len_array: Retained<MLMultiArray>,
    preprocessor_input: Retained<MLDictionaryFeatureProvider>,
    target_array: Retained<MLMultiArray>,
    h_in_array: Retained<MLMultiArray>,
    c_in_array: Retained<MLMultiArray>,
    decoder_input: Retained<MLDictionaryFeatureProvider>,
    decoder_options: Retained<MLPredictionOptions>,
    encoder_step_array: Retained<MLMultiArray>,
    decoder_step_array: Retained<MLMultiArray>,
    joint_input: Retained<MLDictionaryFeatureProvider>,
    joint_options: Retained<MLPredictionOptions>,
}

// Core ML MLModel instances and scratch buffers are exclusively accessed under the engine's Mutex.
unsafe impl Send for LoadedCoreMlModels {}

/// Single-model direct Core ML Parakeet TDT v3 speech engine.
///
/// Loads one immutable set of verified `.mlmodelc` bundles:
/// - `Preprocessor.mlmodelc`: `.cpuOnly`
/// - `Encoder.mlmodelc`, `Decoder.mlmodelc`, `JointDecisionv3.mlmodelc`: `.cpuAndNeuralEngine`
///
/// Releasing `unload()` drops all `MLModel` instances inside an autoreleasepool so
/// Core ML / ANE memory is immediately eligible for reclamation.
pub struct CoreMlTdtEngine {
    model_dir: PathBuf,
    config: TdtConfig,
    loaded: Mutex<Option<LoadedCoreMlModels>>,
}

impl CoreMlTdtEngine {
    pub fn new(model_dir: impl AsRef<Path>) -> Self {
        Self {
            model_dir: model_dir.as_ref().to_path_buf(),
            config: TdtConfig::default(),
            loaded: Mutex::new(None),
        }
    }

    pub fn model_dir(&self) -> &Path {
        &self.model_dir
    }

    fn load_model(
        dir: &Path,
        name: &str,
        units: MLComputeUnits,
    ) -> Result<Retained<MLModel>, SttError> {
        let path = dir.join(name);
        if !path.exists() {
            return Err(SttError::LoadFailed(format!(
                "missing model bundle: {}",
                path.display()
            )));
        }
        let path_str = path.to_string_lossy();
        let ns_path = NSString::from_str(&path_str);
        let url = NSURL::fileURLWithPath_isDirectory(&ns_path, true);
        unsafe {
            let cfg = MLModelConfiguration::new();
            cfg.setComputeUnits(units);
            cfg.setAllowLowPrecisionAccumulationOnGPU(true);
            MLModel::modelWithContentsOfURL_configuration_error(&url, &cfg)
                .map_err(|e| SttError::LoadFailed(format!("{name}: {}", ns_error_desc(&e))))
        }
    }

    fn alloc_multiarray(
        shape: &[i64],
        data_type: MLMultiArrayDataType,
    ) -> Result<Retained<MLMultiArray>, SttError> {
        let nums: Vec<Retained<NSNumber>> = shape.iter().map(|&v| NSNumber::new_i64(v)).collect();
        let refs: Vec<&NSNumber> = nums.iter().map(|n| &**n).collect();
        let ns_shape = NSArray::from_slice(&refs);
        unsafe {
            MLMultiArray::initWithShape_dataType_error(MLMultiArray::alloc(), &ns_shape, data_type)
                .map_err(|e| {
                    SttError::InferenceFailed(format!("alloc MLMultiArray: {}", ns_error_desc(&e)))
                })
        }
    }

    fn load_inner(&self) -> Result<LoadedCoreMlModels, SttError> {
        autoreleasepool(|_| {
            let preprocessor = Self::load_model(
                &self.model_dir,
                "Preprocessor.mlmodelc",
                MLComputeUnits::CPUOnly,
            )?;
            let encoder = Self::load_model(
                &self.model_dir,
                "Encoder.mlmodelc",
                MLComputeUnits::CPUAndNeuralEngine,
            )?;
            let decoder = Self::load_model(
                &self.model_dir,
                "Decoder.mlmodelc",
                MLComputeUnits::CPUAndNeuralEngine,
            )?;
            let joint = Self::load_model(
                &self.model_dir,
                "JointDecisionv3.mlmodelc",
                MLComputeUnits::CPUAndNeuralEngine,
            )?;
            let vocab = TdtVocabulary::load_json(&self.model_dir.join("parakeet_vocab.json"))?;

            let audio_array = Self::alloc_multiarray(
                &[1, MAX_MODEL_SAMPLES as i64],
                MLMultiArrayDataType::Float32,
            )?;
            let audio_len_array = Self::alloc_multiarray(&[1], MLMultiArrayDataType::Int32)?;
            let target_array = Self::alloc_multiarray(&[1, 1], MLMultiArrayDataType::Int32)?;
            let target_len_array = Self::alloc_multiarray(&[1], MLMultiArrayDataType::Int32)?;
            write_i32_scalar(&target_len_array, 1)?;
            let h_in_array = Self::alloc_multiarray(
                &[DECODER_LAYERS as i64, 1, DECODER_HIDDEN_SIZE as i64],
                MLMultiArrayDataType::Float32,
            )?;
            let c_in_array = Self::alloc_multiarray(
                &[DECODER_LAYERS as i64, 1, DECODER_HIDDEN_SIZE as i64],
                MLMultiArrayDataType::Float32,
            )?;
            let encoder_step_array = Self::alloc_multiarray(
                &[1, ENCODER_HIDDEN_SIZE as i64, 1],
                MLMultiArrayDataType::Float32,
            )?;
            let decoder_step_array = Self::alloc_multiarray(
                &[1, DECODER_HIDDEN_SIZE as i64, 1],
                MLMultiArrayDataType::Float32,
            )?;
            let preprocessor_input = make_provider(&[
                ("audio_signal", &audio_array),
                ("audio_length", &audio_len_array),
            ])?;
            let decoder_input = make_provider(&[
                ("targets", &target_array),
                ("target_length", &target_len_array),
                ("h_in", &h_in_array),
                ("c_in", &c_in_array),
            ])?;
            let joint_input = make_provider(&[
                ("encoder_step", &encoder_step_array),
                ("decoder_step", &decoder_step_array),
            ])?;

            let state_shape = [DECODER_LAYERS as i64, 1, DECODER_HIDDEN_SIZE as i64];
            let decoder_output = Self::alloc_multiarray(
                &[1, DECODER_HIDDEN_SIZE as i64, 1],
                MLMultiArrayDataType::Float32,
            )?;
            let h_out = Self::alloc_multiarray(&state_shape, MLMultiArrayDataType::Float32)?;
            let c_out = Self::alloc_multiarray(&state_shape, MLMultiArrayDataType::Float32)?;
            let decoder_options = output_backings(&[
                ("decoder", &decoder_output),
                ("h_out", &h_out),
                ("c_out", &c_out),
            ]);
            let token = Self::alloc_multiarray(&[1, 1, 1], MLMultiArrayDataType::Int32)?;
            let probability = Self::alloc_multiarray(&[1, 1, 1], MLMultiArrayDataType::Float32)?;
            let duration = Self::alloc_multiarray(&[1, 1, 1], MLMultiArrayDataType::Int32)?;
            let joint_options = output_backings(&[
                ("token_id", &token),
                ("token_prob", &probability),
                ("duration", &duration),
            ]);

            Ok(LoadedCoreMlModels {
                preprocessor,
                encoder,
                decoder,
                joint,
                vocab,
                audio_array,
                audio_len_array,
                preprocessor_input,
                target_array,
                h_in_array,
                c_in_array,
                decoder_input,
                decoder_options,
                encoder_step_array,
                decoder_step_array,
                joint_input,
                joint_options,
            })
        })
    }
}

impl SpeechEngine for CoreMlTdtEngine {
    fn ensure_loaded(&self) -> Result<(), SttError> {
        let mut guard = self.loaded.lock();
        if guard.is_none() {
            *guard = Some(self.load_inner()?);
        }
        Ok(())
    }

    fn unload(&self) {
        autoreleasepool(|_| {
            let mut guard = self.loaded.lock();
            *guard = None;
        });
    }

    fn is_loaded(&self) -> bool {
        self.loaded.lock().is_some()
    }

    fn backend_name(&self) -> &'static str {
        "coreml-direct-tdt-v3"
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
        // Another request may have held the model while this one was cancelled.
        if cancel.load(Ordering::Acquire) {
            return Err(SttError::Cancelled);
        }
        if guard.is_none() {
            *guard = Some(self.load_inner()?);
        }
        let models = guard.as_ref().ok_or(SttError::NotLoaded)?;
        autoreleasepool(|_| {
            let runner = CoreMlRunner { models };
            transcribe_window_tdt_with_intent(
                &runner,
                &models.vocab,
                &self.config,
                samples,
                cancel,
                intent,
            )
        })
    }
}

struct CoreMlRunner<'a> {
    models: &'a LoadedCoreMlModels,
}

fn ns_error_desc(err: &NSError) -> String {
    err.localizedDescription().to_string()
}

fn make_provider(
    entries: &[(&str, &MLMultiArray)],
) -> Result<Retained<MLDictionaryFeatureProvider>, SttError> {
    let keys: Vec<Retained<NSString>> =
        entries.iter().map(|(k, _)| NSString::from_str(k)).collect();
    let vals: Vec<Retained<MLFeatureValue>> = entries
        .iter()
        .map(|(_, arr)| unsafe { MLFeatureValue::featureValueWithMultiArray(arr) })
        .collect();
    let key_refs: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
    let val_refs: Vec<&MLFeatureValue> = vals.iter().map(|v| &**v).collect();
    // SAFETY: NSDictionary<NSString, AnyObject> expects &AnyObject values.
    let obj_refs: Vec<&objc2::runtime::AnyObject> = val_refs
        .iter()
        .map(|v| -> &objc2::runtime::AnyObject { v })
        .collect();
    let dict = NSDictionary::from_slices(&key_refs, &obj_refs);
    unsafe {
        MLDictionaryFeatureProvider::initWithDictionary_error(
            MLDictionaryFeatureProvider::alloc(),
            &dict,
        )
        .map_err(|e| SttError::InferenceFailed(format!("dict provider: {}", ns_error_desc(&e))))
    }
}

fn output_backings(entries: &[(&str, &MLMultiArray)]) -> Retained<MLPredictionOptions> {
    let keys: Vec<_> = entries
        .iter()
        .map(|(name, _)| NSString::from_str(name))
        .collect();
    let key_refs: Vec<_> = keys.iter().map(|key| &**key).collect();
    let values: Vec<&objc2::runtime::AnyObject> = entries
        .iter()
        .map(|(_, array)| -> &objc2::runtime::AnyObject { array })
        .collect();
    let backing = NSDictionary::from_slices(&key_refs, &values);
    // The options copy the dictionary and retain its multi-arrays.
    unsafe {
        let options = MLPredictionOptions::new();
        options.setOutputBackings(&backing);
        options
    }
}

fn extract_multiarray(
    provider: &ProtocolObject<dyn MLFeatureProvider>,
    key: &str,
) -> Result<Retained<MLMultiArray>, SttError> {
    let ns_key = NSString::from_str(key);
    let fv = unsafe { provider.featureValueForName(&ns_key) }
        .ok_or_else(|| SttError::InferenceFailed(format!("missing feature '{key}'")))?;
    unsafe { fv.multiArrayValue() }
        .ok_or_else(|| SttError::InferenceFailed(format!("feature '{key}' is not MultiArray")))
}

impl TdtRunner for CoreMlRunner<'_> {
    fn prepare_audio<'a>(&self, samples: &'a [f32]) -> Cow<'a, [f32]> {
        Cow::Borrowed(samples)
    }

    fn draft_padding_samples(&self) -> usize {
        // Two silent encoder frames (160 ms) give the last word a right context.
        2 * SAMPLES_PER_ENCODER_FRAME
    }

    fn run_encoder(
        &self,
        samples: &[f32],
        declared_audio_len: usize,
        encoder_full_mel: bool,
        cancel: &AtomicBool,
    ) -> Result<EncodedFrames, SttError> {
        if cancel.load(Ordering::Relaxed) {
            return Err(SttError::Cancelled);
        }

        // The native array already has the model's fixed size. Pad there
        // instead of allocating and copying a second full PCM window.
        write_padded_f32(&self.models.audio_array, samples, MAX_MODEL_SAMPLES)?;
        write_i32_scalar(&self.models.audio_len_array, declared_audio_len as i32)?;

        let pre_in_proto = ProtocolObject::from_ref(&*self.models.preprocessor_input);
        let pre_out = unsafe {
            self.models
                .preprocessor
                .predictionFromFeatures_error(pre_in_proto)
                .map_err(|e| {
                    SttError::InferenceFailed(format!("preprocessor: {}", ns_error_desc(&e)))
                })?
        };

        if cancel.load(Ordering::Relaxed) {
            return Err(SttError::Cancelled);
        }

        let override_input;
        let enc_in_proto = if encoder_full_mel {
            let mel = extract_multiarray(&pre_out, "mel")?;
            let shape = unsafe { mel.shape() };
            let full_frames = if shape.count() >= 3 {
                shape.objectAtIndex(2).integerValue() as i32
            } else {
                1501
            };
            let arr = CoreMlTdtEngine::alloc_multiarray(&[1], MLMultiArrayDataType::Int32)?;
            write_i32_scalar(&arr, full_frames)?;
            override_input = make_provider(&[("mel", &mel), ("mel_length", &arr)])?;
            ProtocolObject::from_ref(&*override_input)
        } else {
            &pre_out
        };
        let enc_out = unsafe {
            self.models
                .encoder
                .predictionFromFeatures_error(enc_in_proto)
                .map_err(|e| SttError::InferenceFailed(format!("encoder: {}", ns_error_desc(&e))))?
        };

        if cancel.load(Ordering::Relaxed) {
            return Err(SttError::Cancelled);
        }

        let enc_arr = extract_multiarray(&enc_out, "encoder")?;
        let enc_len_arr = extract_multiarray(&enc_out, "encoder_length")?;
        let valid_len = read_i32_scalar(&enc_len_arr)?.max(0) as usize;
        read_encoder(&enc_arr, valid_len)
    }

    fn run_decoder(
        &self,
        target_token: i32,
        state: &mut TdtLstmState,
    ) -> Result<Vec<f32>, SttError> {
        write_i32_scalar(&self.models.target_array, target_token)?;
        write_f32(&self.models.h_in_array, &state.h)?;
        write_f32(&self.models.c_in_array, &state.c)?;

        let dec_in_proto = ProtocolObject::from_ref(&*self.models.decoder_input);
        let dec_out = unsafe {
            self.models
                .decoder
                .predictionFromFeatures_options_error(dec_in_proto, &self.models.decoder_options)
                .map_err(|e| SttError::InferenceFailed(format!("decoder: {}", ns_error_desc(&e))))?
        };

        let proj_arr = extract_multiarray(&dec_out, "decoder")?;
        let h_out_arr = extract_multiarray(&dec_out, "h_out")?;
        let c_out_arr = extract_multiarray(&dec_out, "c_out")?;

        let mut proj = vec![0.0f32; DECODER_HIDDEN_SIZE];
        read_f32(&proj_arr, &mut proj)?;
        read_f32(&h_out_arr, &mut state.h)?;
        read_f32(&c_out_arr, &mut state.c)?;
        Ok(proj)
    }

    fn run_joint(
        &self,
        encoder_frame: &[f32],
        decoder_proj: &[f32],
    ) -> Result<JointDecision, SttError> {
        write_f32(&self.models.encoder_step_array, encoder_frame)?;
        write_f32(&self.models.decoder_step_array, decoder_proj)?;

        let joint_in_proto = ProtocolObject::from_ref(&*self.models.joint_input);
        let joint_out = unsafe {
            self.models
                .joint
                .predictionFromFeatures_options_error(joint_in_proto, &self.models.joint_options)
                .map_err(|e| SttError::InferenceFailed(format!("joint: {}", ns_error_desc(&e))))?
        };

        let token_arr = extract_multiarray(&joint_out, "token_id")?;
        let prob_arr = extract_multiarray(&joint_out, "token_prob")?;
        let dur_arr = extract_multiarray(&joint_out, "duration")?;

        Ok(JointDecision {
            token_id: read_i32_scalar(&token_arr)?,
            token_prob: read_f32_scalar(&prob_arr)?,
            duration_bin: read_i32_scalar(&dur_arr)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_transcription_does_not_load_the_bundle() {
        let engine = CoreMlTdtEngine::new("/missing-freely-coreml-fixture");
        let result = engine.transcribe(&[0.5], &AtomicBool::new(true));
        assert!(matches!(result, Err(SttError::Cancelled)), "{result:?}");
        assert!(!engine.is_loaded());
    }

    #[test]
    fn padded_vector_respects_the_native_stride_in_both_directions() {
        let extent = NSNumber::new_i32(2);
        let shape = NSArray::from_slice(&[&*extent]);
        // Core ML allocates a one-dimensional vector with a gap between values.
        let array = unsafe {
            MLMultiArray::initWithShape_dataType_strides(
                MLMultiArray::alloc(),
                &shape,
                MLMultiArrayDataType::Float32,
                &shape,
            )
        };
        let index = NSArray::from_slice(&[&*NSNumber::new_i32(1)]);
        unsafe {
            array.setObject_forKeyedSubscript(&NSNumber::new_f32(1.25), &index);
        }
        let mut values = [0.0; 2];
        read_f32(&array, &mut values).unwrap();
        assert_eq!(values[1], 1.25);
        write_f32(&array, &[0.5, -2.0]).unwrap();
        assert_eq!(
            unsafe { array.objectForKeyedSubscript(&index) }.floatValue(),
            -2.0
        );
        write_padded_f32(&array, &[-0.25], 2).unwrap();
        read_f32(&array, &mut values).unwrap();
        assert_eq!(values, [-0.25, 0.0]);
    }

    #[test]
    fn shorter_audio_clears_the_previous_tensor_without_relaxing_its_shape() {
        let array =
            CoreMlTdtEngine::alloc_multiarray(&[1, 8], MLMultiArrayDataType::Float32).unwrap();
        write_padded_f32(&array, &[1.0; 8], 8).unwrap();
        write_padded_f32(&array, &[0.25, -0.5, 0.125], 8).unwrap();
        let mut values = [0.0; 8];
        read_f32(&array, &mut values).unwrap();
        assert_eq!(values, [0.25, -0.5, 0.125, 0.0, 0.0, 0.0, 0.0, 0.0]);
        assert!(write_padded_f32(&array, &[0.5; 9], 8).is_err());
        assert!(write_padded_f32(&array, &[0.5], 7).is_err());
    }

    #[test]
    fn writing_floats_to_a_non_float_tensor_is_rejected() {
        let array = CoreMlTdtEngine::alloc_multiarray(&[2], MLMultiArrayDataType::Int32).unwrap();
        assert!(write_f32(&array, &[0.5, 1.5]).is_err());
    }

    #[test]
    fn decoder_state_and_scalar_buffers_round_trip_and_reject_wrong_sizes() {
        let state =
            CoreMlTdtEngine::alloc_multiarray(&[2, 1, 3], MLMultiArrayDataType::Float32).unwrap();
        let values = [0.25, 0.0, -0.5, 1.25, -1.75, 2.5];
        write_f32(&state, &values).unwrap();
        let mut actual = [0.0; 6];
        read_f32(&state, &mut actual).unwrap();
        assert_eq!(actual, values);
        assert!(write_f32(&state, &[1.0]).is_err());
        assert!(read_f32(&state, &mut [0.0; 2]).is_err());
        assert!(read_f32_scalar(&state).is_err());
        let index =
            CoreMlTdtEngine::alloc_multiarray(&[1, 1, 1], MLMultiArrayDataType::Int32).unwrap();
        write_i32_scalar(&index, 42).unwrap();
        assert_eq!(read_i32_scalar(&index).unwrap(), 42);
        assert!(read_f32_scalar(&index).is_err());
        let score = CoreMlTdtEngine::alloc_multiarray(&[1], MLMultiArrayDataType::Float32).unwrap();
        write_f32(&score, &[0.75]).unwrap();
        assert_eq!(read_f32_scalar(&score).unwrap(), 0.75);
    }

    #[test]
    fn encoder_accepts_both_axis_orders_and_excludes_padding() {
        let hidden = ENCODER_HIDDEN_SIZE;
        let expected = (0..hidden * 3).map(|i| i as f32).collect::<Vec<_>>();
        for transposed in [false, true] {
            let (shape, input) = if transposed {
                let mut data = vec![0.0; expected.len()];
                for t in 0..3 {
                    for h in 0..hidden {
                        data[h * 3 + t] = expected[t * hidden + h];
                    }
                }
                ([1, hidden as i64, 3], data)
            } else {
                ([1, 3, hidden as i64], expected.clone())
            };
            let array =
                CoreMlTdtEngine::alloc_multiarray(&shape, MLMultiArrayDataType::Float32).unwrap();
            write_f32(&array, &input).unwrap();
            let frames = read_encoder(&array, 2).unwrap();
            assert_eq!(frames.hidden_size, hidden);
            assert_eq!(frames.valid_frames, 2);
            assert_eq!(frames.data, expected[..hidden * 2]);
            assert!(read_encoder(&array, 0).unwrap().data.is_empty());
        }
    }
}
