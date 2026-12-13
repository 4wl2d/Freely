#![allow(deprecated)]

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
            unsafe {
                *(target_len_array.dataPointer().as_ptr() as *mut i32) = 1;
            }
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
        let mut guard = self.loaded.lock();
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
        .map(|(_, array)| -> &objc2::runtime::AnyObject { *array })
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

fn read_i32_scalar(arr: &MLMultiArray) -> Result<i32, SttError> {
    unsafe {
        match arr.dataType() {
            MLMultiArrayDataType::Int32 => Ok(*(arr.dataPointer().as_ptr() as *const i32)),
            MLMultiArrayDataType::Float32 => {
                Ok((*(arr.dataPointer().as_ptr() as *const f32)) as i32)
            }
            MLMultiArrayDataType::Float64 => {
                Ok((*(arr.dataPointer().as_ptr() as *const f64)) as i32)
            }
            other => Err(SttError::InferenceFailed(format!(
                "unsupported scalar i32 dtype: {:?}",
                other
            ))),
        }
    }
}

fn read_f32_scalar(arr: &MLMultiArray) -> Result<f32, SttError> {
    unsafe {
        match arr.dataType() {
            MLMultiArrayDataType::Float32 => Ok(*(arr.dataPointer().as_ptr() as *const f32)),
            MLMultiArrayDataType::Float64 => {
                Ok((*(arr.dataPointer().as_ptr() as *const f64)) as f32)
            }
            other => Err(SttError::InferenceFailed(format!(
                "unsupported scalar f32 dtype: {:?}",
                other
            ))),
        }
    }
}

fn copy_f32_strided_1d(arr: &MLMultiArray, dst: &mut [f32]) -> Result<(), SttError> {
    unsafe {
        if arr.dataType() != MLMultiArrayDataType::Float32 {
            return Err(SttError::InferenceFailed(format!(
                "expected Float32 array, got {:?}",
                arr.dataType()
            )));
        }
        let shape = arr.shape();
        let strides = arr.strides();
        let dims: Vec<usize> = (0..shape.count())
            .map(|i| shape.objectAtIndex(i).integerValue() as usize)
            .collect();
        let st: Vec<isize> = (0..strides.count())
            .map(|i| strides.objectAtIndex(i).integerValue() as isize)
            .collect();
        let base = arr.dataPointer().as_ptr() as *const f32;

        // Fast path for contiguous layout.
        let total: usize = dims.iter().product();
        if total != dst.len() {
            return Err(SttError::InferenceFailed(format!(
                "array element count {total} != expected {}",
                dst.len()
            )));
        }

        match dims.as_slice() {
            [d0, d1, d2] => {
                let mut out_idx = 0usize;
                for i0 in 0..*d0 {
                    for i1 in 0..*d1 {
                        for i2 in 0..*d2 {
                            let off = (i0 as isize) * st[0]
                                + (i1 as isize) * st[1]
                                + (i2 as isize) * st[2];
                            dst[out_idx] = *base.offset(off);
                            out_idx += 1;
                        }
                    }
                }
            }
            [d0, d1] => {
                let mut out_idx = 0usize;
                for i0 in 0..*d0 {
                    for i1 in 0..*d1 {
                        let off = (i0 as isize) * st[0] + (i1 as isize) * st[1];
                        dst[out_idx] = *base.offset(off);
                        out_idx += 1;
                    }
                }
            }
            _ => {
                std::ptr::copy_nonoverlapping(base, dst.as_mut_ptr(), total);
            }
        }
    }
    Ok(())
}

fn write_f32_strided(arr: &MLMultiArray, src: &[f32]) -> Result<(), SttError> {
    unsafe {
        let shape = arr.shape();
        let strides = arr.strides();
        let dims: Vec<usize> = (0..shape.count())
            .map(|i| shape.objectAtIndex(i).integerValue() as usize)
            .collect();
        let st: Vec<isize> = (0..strides.count())
            .map(|i| strides.objectAtIndex(i).integerValue() as isize)
            .collect();
        let base = arr.dataPointer().as_ptr() as *mut f32;
        let total: usize = dims.iter().product();
        if total != src.len() {
            return Err(SttError::InferenceFailed(format!(
                "write len {} != array len {total}",
                src.len()
            )));
        }
        match dims.as_slice() {
            [d0, d1, d2] => {
                let mut idx = 0usize;
                for i0 in 0..*d0 {
                    for i1 in 0..*d1 {
                        for i2 in 0..*d2 {
                            let off = (i0 as isize) * st[0]
                                + (i1 as isize) * st[1]
                                + (i2 as isize) * st[2];
                            *base.offset(off) = src[idx];
                            idx += 1;
                        }
                    }
                }
            }
            [d0, d1] => {
                let mut idx = 0usize;
                for i0 in 0..*d0 {
                    for i1 in 0..*d1 {
                        let off = (i0 as isize) * st[0] + (i1 as isize) * st[1];
                        *base.offset(off) = src[idx];
                        idx += 1;
                    }
                }
            }
            _ => {
                std::ptr::copy_nonoverlapping(src.as_ptr(), base, total);
            }
        }
    }
    Ok(())
}

impl TdtRunner for CoreMlRunner<'_> {
    fn draft_padding_samples(&self) -> usize {
        // Two silent encoder frames (160 ms) give the last word a right context.
        2 * SAMPLES_PER_ENCODER_FRAME
    }

    fn run_encoder(
        &self,
        padded_audio: &[f32],
        declared_audio_len: usize,
        encoder_full_mel: bool,
        cancel: &AtomicBool,
    ) -> Result<EncodedFrames, SttError> {
        if cancel.load(Ordering::Relaxed) {
            return Err(SttError::Cancelled);
        }

        // Write padded audio [1, 240000] and audio_length [1]
        unsafe {
            let ptr = self.models.audio_array.dataPointer().as_ptr() as *mut f32;
            let len = padded_audio.len().min(MAX_MODEL_SAMPLES);
            std::ptr::copy_nonoverlapping(padded_audio.as_ptr(), ptr, len);
            if len < MAX_MODEL_SAMPLES {
                std::ptr::write_bytes(ptr.add(len), 0, MAX_MODEL_SAMPLES - len);
            }
            *(self.models.audio_len_array.dataPointer().as_ptr() as *mut i32) =
                declared_audio_len as i32;
        }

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
            unsafe {
                *(arr.dataPointer().as_ptr() as *mut i32) = full_frames;
            }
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

        // Extract encoder output into contiguous [valid_frames, 1024] row-major frames.
        // Encoder shape is [1, 1024, 188] (or [1, 188, 1024]).
        unsafe {
            let shape = enc_arr.shape();
            let strides = enc_arr.strides();
            if shape.count() != 3
                || strides.count() != 3
                || enc_arr.dataType() != MLMultiArrayDataType::Float32
            {
                return Err(SttError::InferenceFailed(
                    "unexpected encoder tensor layout".into(),
                ));
            }
            let s1 = shape.objectAtIndex(1).integerValue() as usize;
            let s2 = shape.objectAtIndex(2).integerValue() as usize;
            let st1 = strides.objectAtIndex(1).integerValue() as isize;
            let st2 = strides.objectAtIndex(2).integerValue() as isize;

            let (time_len, hidden_len, time_stride, hidden_stride) = if s1 == ENCODER_HIDDEN_SIZE {
                (s2, s1, st2, st1)
            } else if s2 == ENCODER_HIDDEN_SIZE {
                (s1, s2, st1, st2)
            } else {
                return Err(SttError::InferenceFailed(format!(
                    "unexpected encoder shape [1, {s1}, {s2}]"
                )));
            };

            let frames = valid_len.min(time_len);
            let mut data = vec![0.0f32; frames * hidden_len];
            let base = enc_arr.dataPointer().as_ptr() as *const f32;
            for t in 0..frames {
                let row = &mut data[t * hidden_len..(t + 1) * hidden_len];
                let t_off = (t as isize) * time_stride;
                if hidden_stride == 1 {
                    std::ptr::copy_nonoverlapping(base.offset(t_off), row.as_mut_ptr(), hidden_len);
                } else {
                    for (h, slot) in row.iter_mut().enumerate() {
                        *slot = *base.offset(t_off + (h as isize) * hidden_stride);
                    }
                }
            }
            Ok(EncodedFrames {
                data,
                valid_frames: frames,
                hidden_size: hidden_len,
            })
        }
    }

    fn run_decoder(
        &self,
        target_token: i32,
        state: &mut TdtLstmState,
    ) -> Result<Vec<f32>, SttError> {
        unsafe {
            *(self.models.target_array.dataPointer().as_ptr() as *mut i32) = target_token;
        }
        write_f32_strided(&self.models.h_in_array, &state.h)?;
        write_f32_strided(&self.models.c_in_array, &state.c)?;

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
        copy_f32_strided_1d(&proj_arr, &mut proj)?;
        copy_f32_strided_1d(&h_out_arr, &mut state.h)?;
        copy_f32_strided_1d(&c_out_arr, &mut state.c)?;
        Ok(proj)
    }

    fn run_joint(
        &self,
        encoder_frame: &[f32],
        decoder_proj: &[f32],
    ) -> Result<JointDecision, SttError> {
        write_f32_strided(&self.models.encoder_step_array, encoder_frame)?;
        write_f32_strided(&self.models.decoder_step_array, decoder_proj)?;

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
