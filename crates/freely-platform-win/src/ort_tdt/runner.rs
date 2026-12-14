//! Adapt the shared TDT runner to the four ONNX graphs. Synchronous runs
//! borrow their inputs. Only a cropped diagnostic mel, reordered output, or
//! the decoder projection needs its own storage.

use super::LoadedOrtModels;
use freely_stt::tdt::{
    EncodedFrames, JointDecision, TdtConfig, TdtLstmState, TdtRunner, DECODER_HIDDEN_SIZE,
    DECODER_LAYERS, ENCODER_HIDDEN_SIZE, MAX_MODEL_SAMPLES,
};
use freely_stt::SttError;
use ort::session::SessionOutputs;
use ort::value::TensorRef;
use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) struct OrtRunner<'a> {
    pub(super) models: &'a LoadedOrtModels,
    pub(super) config: &'a TdtConfig,
    pub(super) crop_actual_mel: bool,
}

#[derive(Clone, Copy)]
enum MelMode {
    Actual,
    Full,
    CropActual,
}

struct MelInput<'a> {
    shape: [usize; 3],
    values: Cow<'a, [f32]>,
    length: i64,
}

fn prepare_mel<'a>(
    shape: &[i64],
    values: &'a [f32],
    lengths: &[i64],
    mode: MelMode,
) -> Result<MelInput<'a>, SttError> {
    let [1, 128, frames] = *shape else {
        return Err(SttError::InferenceFailed("invalid ONNX mel shape".into()));
    };
    let [length] = *lengths else {
        return Err(SttError::InferenceFailed(
            "invalid ONNX mel length tensor".into(),
        ));
    };
    if frames <= 0
        || !(0..=frames).contains(&length)
        || (frames as usize).checked_mul(128) != Some(values.len())
    {
        return Err(SttError::InferenceFailed(
            "invalid ONNX mel dimensions".into(),
        ));
    }
    if matches!(mode, MelMode::CropActual) && 0 < length && length < frames {
        return Ok(MelInput {
            shape: [1, 128, length as usize],
            values: Cow::Owned(crop_zero_mel_padding(
                values,
                128,
                frames as usize,
                length as usize,
            )?),
            length,
        });
    }
    Ok(MelInput {
        shape: [1, 128, frames as usize],
        values: Cow::Borrowed(values),
        length: if matches!(mode, MelMode::Full) {
            frames
        } else {
            length
        },
    })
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

fn encoded_frames(
    shape: &[i64],
    values: &[f32],
    lengths: &[i64],
) -> Result<EncodedFrames, SttError> {
    let [1, first, second] = *shape else {
        return Err(SttError::InferenceFailed(
            "invalid ONNX encoder shape".into(),
        ));
    };
    let [valid_len] = *lengths else {
        return Err(SttError::InferenceFailed(
            "invalid ONNX encoder length tensor".into(),
        ));
    };
    if first <= 0
        || second <= 0
        || (first as usize).checked_mul(second as usize) != Some(values.len())
    {
        return Err(SttError::InferenceFailed(
            "invalid ONNX encoder dimensions".into(),
        ));
    }
    let valid_len = usize::try_from(valid_len)
        .map_err(|_| SttError::InferenceFailed("invalid ONNX encoder length".into()))?;
    let (first, second) = (first as usize, second as usize);
    let (frames, data) = if first == ENCODER_HIDDEN_SIZE {
        // Transpose [1, hidden, time] into [time, hidden] rows.
        let frames = valid_len.min(second);
        let mut out = vec![0.0f32; frames * ENCODER_HIDDEN_SIZE];
        for (t, row) in out.chunks_mut(ENCODER_HIDDEN_SIZE).enumerate() {
            for (h, value) in row.iter_mut().enumerate() {
                *value = values[h * second + t];
            }
        }
        (frames, out)
    } else if second == ENCODER_HIDDEN_SIZE {
        let frames = valid_len.min(first);
        (frames, values[..frames * ENCODER_HIDDEN_SIZE].to_vec())
    } else {
        return Err(SttError::InferenceFailed(format!(
            "unexpected ort encoder shape [1, {first}, {second}]"
        )));
    };
    Ok(EncodedFrames {
        data,
        valid_frames: frames,
        hidden_size: ENCODER_HIDDEN_SIZE,
    })
}

impl OrtRunner<'_> {
    fn encode_mel(
        &self,
        padded_audio: &[f32],
        declared_audio_len: usize,
        mode: MelMode,
        cancel: &AtomicBool,
    ) -> Result<EncodedFrames, SttError> {
        if cancel.load(Ordering::Relaxed) {
            return Err(SttError::Cancelled);
        }

        let audio_tensor = TensorRef::from_array_view(([1usize, MAX_MODEL_SAMPLES], padded_audio))
            .map_err(|e| SttError::InferenceFailed(format!("audio tensor: {e}")))?;
        let audio_len = [declared_audio_len as i64];
        let len_tensor = TensorRef::from_array_view(([1usize], audio_len.as_slice()))
            .map_err(|e| SttError::InferenceFailed(format!("len tensor: {e}")))?;

        // Keep the preprocessor outputs alive until the encoder has consumed
        // the borrowed mel buffer. The outer engine serializes complete runs.
        let mut pre = self.models.preprocessor.lock();
        let pre_out = pre
            .run(ort::inputs![
                "waveforms" => audio_tensor,
                "waveforms_lens" => len_tensor,
            ])
            .map_err(|e| SttError::InferenceFailed(format!("ort preprocessor: {e}")))?;
        require_outputs(&pre_out, 2, "preprocessor")?;
        let (mel_shape, mel_values) = pre_out[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| SttError::InferenceFailed(format!("mel extract: {e}")))?;
        let (_, mel_lengths) = pre_out[1]
            .try_extract_tensor::<i64>()
            .map_err(|e| SttError::InferenceFailed(format!("mel_len extract: {e}")))?;
        let mel = prepare_mel(mel_shape, mel_values, mel_lengths, mode)?;

        if cancel.load(Ordering::Relaxed) {
            return Err(SttError::Cancelled);
        }

        let mel_tensor = TensorRef::from_array_view((mel.shape, mel.values.as_ref()))
            .map_err(|e| SttError::InferenceFailed(format!("mel tensor: {e}")))?;
        let mel_len_tensor =
            TensorRef::from_array_view(([1usize], std::slice::from_ref(&mel.length)))
                .map_err(|e| SttError::InferenceFailed(format!("mel_len tensor: {e}")))?;

        let mut enc = self.models.encoder.lock();
        let enc_out = enc
            .run(ort::inputs![
                "audio_signal" => mel_tensor,
                "length" => mel_len_tensor,
            ])
            .map_err(|e| SttError::InferenceFailed(format!("ort encoder: {e}")))?;
        require_outputs(&enc_out, 2, "encoder")?;
        let (shape, values) = enc_out[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| SttError::InferenceFailed(format!("enc extract: {e}")))?;
        let (_, lengths) = enc_out[1]
            .try_extract_tensor::<i64>()
            .map_err(|e| SttError::InferenceFailed(format!("enc_len extract: {e}")))?;

        encoded_frames(shape, values, lengths)
    }
}

impl TdtRunner for OrtRunner<'_> {
    fn run_actual_encoder(
        &self,
        padded_audio: &[f32],
        declared_audio_len: usize,
        cancel: &AtomicBool,
    ) -> Result<EncodedFrames, SttError> {
        let mode = if self.crop_actual_mel {
            MelMode::CropActual
        } else {
            MelMode::Actual
        };
        self.encode_mel(padded_audio, declared_audio_len, mode, cancel)
    }

    fn run_encoder(
        &self,
        padded_audio: &[f32],
        declared_audio_len: usize,
        encoder_full_mel: bool,
        cancel: &AtomicBool,
    ) -> Result<EncodedFrames, SttError> {
        // Recovery passes must not inherit diagnostic cropping.
        let mode = if encoder_full_mel {
            MelMode::Full
        } else {
            MelMode::Actual
        };
        self.encode_mel(padded_audio, declared_audio_len, mode, cancel)
    }

    fn run_decoder(
        &self,
        target_token: i32,
        state: &mut TdtLstmState,
    ) -> Result<Vec<f32>, SttError> {
        let targets =
            TensorRef::from_array_view(([1usize, 1], std::slice::from_ref(&target_token)))
                .map_err(|e| SttError::InferenceFailed(format!("targets: {e}")))?;
        let target_len = TensorRef::from_array_view(([1usize], &[1i32][..]))
            .map_err(|e| SttError::InferenceFailed(format!("target_len: {e}")))?;
        let state_shape = [DECODER_LAYERS, 1, DECODER_HIDDEN_SIZE];
        let h_in = TensorRef::from_array_view((state_shape, state.h.as_slice()))
            .map_err(|e| SttError::InferenceFailed(format!("h_in: {e}")))?;
        let c_in = TensorRef::from_array_view((state_shape, state.c.as_slice()))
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
        let enc_t = TensorRef::from_array_view(([1usize, ENCODER_HIDDEN_SIZE, 1], encoder_frame))
            .map_err(|e| SttError::InferenceFailed(format!("enc_step: {e}")))?;
        let dec_t = TensorRef::from_array_view(([1usize, DECODER_HIDDEN_SIZE, 1], decoder_proj))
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

        joint_decision(logits, self.config)
    }
}

fn joint_decision(logits: &[f32], config: &TdtConfig) -> Result<JointDecision, SttError> {
    // The transducer appends duration scores after the vocabulary and blank.
    let token_count = config.blank_id as usize + 1;
    if logits.len() != token_count + config.duration_bins.len() {
        return Err(SttError::InferenceFailed(format!(
            "invalid joint logits count: {}",
            logits.len()
        )));
    }
    let (token_logits, duration_logits) = logits.split_at(token_count);
    let (token, max_logit) = argmax(token_logits);
    let sum_exp: f32 = token_logits.iter().map(|&x| (x - max_logit).exp()).sum();
    let (duration, _) = argmax(duration_logits);
    Ok(JointDecision {
        token_id: token as i32,
        token_prob: if sum_exp > 0.0 { 1.0 / sum_exp } else { 0.0 },
        duration_bin: duration as i32,
    })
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
    fn production_and_full_length_recovery_borrow_the_preprocessor_output() {
        let values = vec![0.0; 128 * 4];
        let actual = prepare_mel(&[1, 128, 4], &values, &[2], MelMode::Actual).unwrap();
        let full = prepare_mel(&[1, 128, 4], &values, &[2], MelMode::Full).unwrap();
        assert_eq!((actual.length, full.length), (2, 4));
        for mel in [actual, full] {
            assert_eq!(mel.shape, [1, 128, 4]);
            assert_eq!(mel.values.as_ptr(), values.as_ptr());
        }
        let crop = prepare_mel(&[1, 128, 4], &values, &[2], MelMode::CropActual).unwrap();
        assert_eq!(crop.shape, [1, 128, 2]);
        assert_eq!(crop.values.len(), 256);
        assert_eq!(crop.length, 2);
    }

    #[test]
    fn malformed_tensor_shapes_fail_before_indexing() {
        assert!(prepare_mel(&[1, 128, 3], &[0.0], &[3], MelMode::Actual).is_err());
        assert!(prepare_mel(&[1, 128, 1], &[0.0; 128], &[2], MelMode::Full).is_err());
        for shape in [[1, 1024, -1], [1, 2, 1024], [1, i64::MAX, 1024]] {
            assert!(encoded_frames(&shape, &[0.0], &[1]).is_err());
        }
    }

    #[test]
    fn encoder_uses_only_valid_frames_in_either_axis_order() {
        let hidden = ENCODER_HIDDEN_SIZE;
        let mut source = vec![0.0; hidden * 2];
        for (h, pair) in source.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            *pair = [h as f32, -1.0];
        }
        let expected = (0..hidden).map(|h| h as f32).collect::<Vec<_>>();
        let transposed = encoded_frames(&[1, hidden as i64, 2], &source, &[1]).unwrap();
        assert_eq!(transposed.data, expected);
        source[..hidden].copy_from_slice(&expected);
        let rows = encoded_frames(&[1, 2, hidden as i64], &source, &[1]).unwrap();
        assert_eq!(rows.data, expected);
        assert_eq!(rows.valid_frames, 1);
    }

    #[test]
    fn joint_splits_scores_at_the_configured_blank_token() {
        let config = TdtConfig {
            blank_id: 2,
            ..TdtConfig::default()
        };
        let decision = joint_decision(&[1., 3., 2., 1., 1., 1., 4., 2.], &config).unwrap();
        assert_eq!(decision.token_id, 1);
        assert_eq!(decision.duration_bin, 3);
        assert!((decision.token_prob - 0.66524094).abs() < 1e-6);
        assert!(joint_decision(&[0.0; 7], &config).is_err());
    }
}
