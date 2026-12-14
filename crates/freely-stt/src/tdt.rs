//! Shared Parakeet token-and-duration transducer (TDT) decoder.
//! Native runners provide encoder, decoder and joint tensor operations. This
//! module owns the declared window lengths, recovery, token selection and confidence.

use crate::{SpeechDecodeIntent, SpeechHypothesis, SttError};
use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

pub const SAMPLE_RATE: usize = crate::LOCAL_SAMPLE_RATE;
pub const MAX_MODEL_SAMPLES: usize = 15 * SAMPLE_RATE;
pub const SAMPLES_PER_ENCODER_FRAME: usize = 1_280;
pub const MIN_AUDIO_SAMPLES: usize = 4_800; // 0.3s
pub const ENCODER_HIDDEN_SIZE: usize = 1_024;
pub const DECODER_HIDDEN_SIZE: usize = 640;
pub const DECODER_LAYERS: usize = 2;
pub const SENTENCEPIECE_BOUNDARY: char = '\u{2581}';

const EMPTY_RECOVERY_MIN_SAMPLES: usize = 2 * SAMPLE_RATE;
const EMPTY_RECOVERY_MIN_RMS: f64 = 0.003;
const EMPTY_RECOVERY_MIN_CONFIDENCE: f32 = 0.7;
const EMPTY_RECOVERY_MIN_TOKENS: usize = 2;
const TRIMMED_TAIL_SAMPLES: usize = SAMPLE_RATE / 5; // 0.2s

#[derive(Debug, Clone)]
pub struct TdtConfig {
    pub blank_id: i32,
    pub duration_bins: [usize; 5],
    pub max_symbols_per_step: usize,
    /// Maximum emitted tokens across the greedy pass and tail finalization.
    pub max_tokens_per_chunk: usize,
    pub consecutive_blank_limit: usize,
    pub encoder_hidden_size: usize,
    pub decoder_hidden_size: usize,
    pub decoder_layers: usize,
}

impl Default for TdtConfig {
    fn default() -> Self {
        Self {
            blank_id: 8192,
            duration_bins: [0, 1, 2, 3, 4],
            max_symbols_per_step: 10,
            max_tokens_per_chunk: 150,
            consecutive_blank_limit: 5,
            encoder_hidden_size: ENCODER_HIDDEN_SIZE,
            decoder_hidden_size: DECODER_HIDDEN_SIZE,
            decoder_layers: DECODER_LAYERS,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TdtVocabulary {
    tokens: HashMap<i32, String>,
}

impl TdtVocabulary {
    pub fn load_json(path: &Path) -> Result<Self, SttError> {
        let bytes = std::fs::read(path)?;
        let raw: HashMap<String, String> = serde_json::from_slice(&bytes)
            .map_err(|e| SttError::InvalidManifest(format!("vocab json parse: {e}")))?;
        let mut tokens = HashMap::with_capacity(raw.len());
        for (k, v) in raw {
            let id = k
                .parse::<i32>()
                .map_err(|_| SttError::InvalidManifest(format!("non-integer token key: {k}")))?;
            tokens.insert(id, v);
        }
        if tokens.len() < 8_192 {
            return Err(SttError::InvalidManifest(format!(
                "vocabulary too small: {}",
                tokens.len()
            )));
        }
        Ok(Self { tokens })
    }

    pub fn from_map(tokens: HashMap<i32, String>) -> Self {
        Self { tokens }
    }

    pub fn len(&self) -> usize {
        self.tokens.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    pub fn decode_tokens(&self, token_ids: &[i32]) -> String {
        if token_ids.is_empty() {
            return String::new();
        }
        let mut out = String::with_capacity(token_ids.len() * 6);
        for id in token_ids {
            if let Some(piece) = self.tokens.get(id) {
                if !piece.is_empty() {
                    out.push_str(piece);
                }
            }
        }
        out.replace(SENTENCEPIECE_BOUNDARY, " ").trim().to_string()
    }
}

/// Contiguous [valid_frames, hidden_size] encoder output buffer.
#[derive(Debug, Clone)]
pub struct EncodedFrames {
    pub data: Vec<f32>,
    pub valid_frames: usize,
    pub hidden_size: usize,
}

impl EncodedFrames {
    fn validate(&self, config: &TdtConfig) -> Result<(), SttError> {
        if self.hidden_size == 0
            || self.hidden_size != config.encoder_hidden_size
            || self.valid_frames > self.data.len() / self.hidden_size
        {
            return Err(SttError::InferenceFailed(
                "invalid speech encoder output dimensions".into(),
            ));
        }
        Ok(())
    }

    pub fn frame(&self, index: usize) -> &[f32] {
        let start = index * self.hidden_size;
        &self.data[start..start + self.hidden_size]
    }
}

#[derive(Debug, Clone, Copy)]
pub struct JointDecision {
    pub token_id: i32,
    pub token_prob: f32,
    pub duration_bin: i32,
}

/// Fresh per-decode LSTM state `[layers, 1, hidden]` stored flat.
#[derive(Debug, Clone)]
pub struct TdtLstmState {
    pub h: Vec<f32>,
    pub c: Vec<f32>,
    pub layers: usize,
    pub hidden_size: usize,
}

impl TdtLstmState {
    pub fn zeros(layers: usize, hidden_size: usize) -> Self {
        let n = layers * hidden_size;
        Self {
            h: vec![0.0; n],
            c: vec![0.0; n],
            layers,
            hidden_size,
        }
    }
}

/// Length perturbation policies matching FluidAudio #909 empty-decode recovery ladder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LengthPolicy {
    pub encoder_full: bool,
    pub preprocessor_full: bool,
    pub trimmed_tail: bool,
}

impl LengthPolicy {
    pub const ACTUAL: Self = Self {
        encoder_full: false,
        preprocessor_full: false,
        trimmed_tail: false,
    };

    pub const RECOVERY_LADDER: [Self; 5] = [
        Self {
            encoder_full: true,
            preprocessor_full: false,
            trimmed_tail: false,
        },
        Self {
            encoder_full: false,
            preprocessor_full: true,
            trimmed_tail: false,
        },
        Self {
            encoder_full: false,
            preprocessor_full: false,
            trimmed_tail: true,
        },
        Self {
            encoder_full: true,
            preprocessor_full: false,
            trimmed_tail: true,
        },
        Self {
            encoder_full: false,
            preprocessor_full: true,
            trimmed_tail: true,
        },
    ];
}

pub trait TdtRunner {
    /// Backends that borrow a fixed-size tensor receive a zero-padded window.
    /// A backend with its own writable tensor can borrow the captured prefix
    /// instead and zero the rest of that tensor on every encoder call.
    fn prepare_audio<'a>(&self, samples: &'a [f32]) -> Cow<'a, [f32]> {
        if samples.len() >= MAX_MODEL_SAMPLES {
            return Cow::Borrowed(samples);
        }
        let mut padded = vec![0.0; MAX_MODEL_SAMPLES];
        padded[..samples.len()].copy_from_slice(samples);
        Cow::Owned(padded)
    }

    /// Additional trailing silence for draft inference, in 16 kHz samples.
    fn draft_padding_samples(&self) -> usize {
        0
    }

    /// Encodes the initial pass with the declared audio and mel lengths.
    fn run_actual_encoder(
        &self,
        padded_audio: &[f32],
        declared_audio_len: usize,
        cancel: &AtomicBool,
    ) -> Result<EncodedFrames, SttError> {
        self.run_encoder(padded_audio, declared_audio_len, false, cancel)
    }

    fn run_encoder(
        &self,
        padded_audio: &[f32],
        declared_audio_len: usize,
        encoder_full_mel: bool,
        cancel: &AtomicBool,
    ) -> Result<EncodedFrames, SttError>;

    fn run_decoder(
        &self,
        target_token: i32,
        state: &mut TdtLstmState,
    ) -> Result<Vec<f32>, SttError>;

    fn run_joint(
        &self,
        encoder_frame: &[f32],
        decoder_proj: &[f32],
    ) -> Result<JointDecision, SttError>;
}

#[derive(Debug, Default)]
struct RawHypothesis {
    tokens: Vec<i32>,
    confidence_sum: f32,
}

impl RawHypothesis {
    fn push(&mut self, decision: JointDecision) {
        self.tokens.push(decision.token_id);
        self.confidence_sum += clamp_prob(decision.token_prob);
    }

    fn mean_confidence(&self) -> Option<f32> {
        (!self.tokens.is_empty()).then(|| self.confidence_sum / self.tokens.len() as f32)
    }

    fn credible_recovery(&self) -> bool {
        self.tokens.len() >= EMPTY_RECOVERY_MIN_TOKENS
            && self
                .mean_confidence()
                .is_some_and(|mean| mean >= EMPTY_RECOVERY_MIN_CONFIDENCE)
    }
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), SttError> {
    if cancel.load(Ordering::Acquire) {
        Err(SttError::Cancelled)
    } else {
        Ok(())
    }
}

pub fn frame_aligned_length(original_len: usize) -> usize {
    original_len
        .checked_next_multiple_of(SAMPLES_PER_ENCODER_FRAME)
        .filter(|&aligned| aligned <= MAX_MODEL_SAMPLES)
        .unwrap_or(original_len)
}

pub fn calculate_encoder_frames(samples: usize) -> usize {
    samples.div_ceil(SAMPLES_PER_ENCODER_FRAME)
}

fn should_recover_empty_decode(samples: &[f32], actual_len: usize) -> bool {
    if actual_len < EMPTY_RECOVERY_MIN_SAMPLES {
        return false;
    }
    // The omitted suffix is silence. Its duration still counts in the RMS.
    let energy: f64 = samples[..actual_len.min(samples.len())]
        .iter()
        .map(|&s| (s as f64) * (s as f64))
        .sum();
    (energy / actual_len as f64).sqrt() >= EMPTY_RECOVERY_MIN_RMS
}

fn clamp_prob(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn map_duration_bin(bin: i32, bins: &[usize; 5]) -> Result<usize, SttError> {
    if bin < 0 || (bin as usize) >= bins.len() {
        return Err(SttError::InferenceFailed(format!(
            "duration bin out of range: {bin}"
        )));
    }
    Ok(bins[bin as usize])
}

/// Shared greedy TDT decoder for Parakeet TDT v3 (used by both Core ML and ORT backends).
pub fn transcribe_window_tdt<R: TdtRunner>(
    runner: &R,
    vocab: &TdtVocabulary,
    config: &TdtConfig,
    samples: &[f32],
    cancel: &AtomicBool,
) -> Result<SpeechHypothesis, SttError> {
    transcribe_window_tdt_with_intent(
        runner,
        vocab,
        config,
        samples,
        cancel,
        SpeechDecodeIntent::Final,
    )
}

/// A draft will be decoded again as the window grows. Retain the first
/// full-encoder recovery for speech missed by the initial pass. Reserve the
/// remaining recovery attempts for final windows so the other source can run.
pub fn transcribe_window_tdt_with_intent<R: TdtRunner>(
    runner: &R,
    vocab: &TdtVocabulary,
    config: &TdtConfig,
    samples: &[f32],
    cancel: &AtomicBool,
    intent: SpeechDecodeIntent,
) -> Result<SpeechHypothesis, SttError> {
    check_cancel(cancel)?;
    if samples.is_empty() || samples.len() > MAX_MODEL_SAMPLES {
        return Err(SttError::InvalidWindow(format!(
            "expected 1..={MAX_MODEL_SAMPLES} samples, got {}",
            samples.len()
        )));
    }
    if samples.len() < MIN_AUDIO_SAMPLES {
        return Ok(SpeechHypothesis {
            text: String::new(),
            confidence: None,
            token_count: 0,
            processing_ms: 0.0,
        });
    }

    let started = Instant::now();
    // Only the model sees this silence. The captured samples and their time
    // range stay unchanged, including when the same window is finalized.
    let model_len = match intent {
        SpeechDecodeIntent::Partial => samples
            .len()
            .saturating_add(runner.draft_padding_samples())
            .min(MAX_MODEL_SAMPLES),
        SpeechDecodeIntent::Final => samples.len(),
    };
    let aligned_len = frame_aligned_length(model_len);
    let input = runner.prepare_audio(samples);

    let mut hyp = run_single_pass(
        runner,
        config,
        &input,
        aligned_len,
        LengthPolicy::ACTUAL,
        cancel,
    )?;

    if hyp.tokens.is_empty() && should_recover_empty_decode(samples, aligned_len) {
        let attempts = match intent {
            SpeechDecodeIntent::Partial => 1,
            SpeechDecodeIntent::Final => LengthPolicy::RECOVERY_LADDER.len(),
        };
        let trimmed_len = aligned_len
            .saturating_sub(TRIMMED_TAIL_SAMPLES)
            .max(EMPTY_RECOVERY_MIN_SAMPLES)
            / SAMPLES_PER_ENCODER_FRAME
            * SAMPLES_PER_ENCODER_FRAME;
        let mut trimmed = None;
        for policy in LengthPolicy::RECOVERY_LADDER.into_iter().take(attempts) {
            check_cancel(cancel)?;
            let (audio, length) = if policy.trimmed_tail {
                let shorter: &[f32] = trimmed.get_or_insert_with(|| {
                    runner.prepare_audio(&samples[..trimmed_len.min(samples.len())])
                });
                (shorter, trimmed_len)
            } else {
                (input.as_ref(), aligned_len)
            };
            let retry = run_single_pass(runner, config, audio, length, policy, cancel)?;
            if retry.credible_recovery() {
                hyp = retry;
                break;
            }
        }
    }

    check_cancel(cancel)?;
    let text = vocab.decode_tokens(&hyp.tokens);
    let confidence = hyp
        .mean_confidence()
        .filter(|_| !text.is_empty())
        .map(|mean| mean.clamp(0.1, 1.0));

    Ok(SpeechHypothesis {
        text,
        confidence,
        token_count: hyp.tokens.len(),
        processing_ms: started.elapsed().as_secs_f64() * 1000.0,
    })
}

fn run_single_pass<R: TdtRunner>(
    runner: &R,
    config: &TdtConfig,
    audio_slice: &[f32],
    effective_len: usize,
    policy: LengthPolicy,
    cancel: &AtomicBool,
) -> Result<RawHypothesis, SttError> {
    check_cancel(cancel)?;

    let declared_len = if policy.preprocessor_full {
        MAX_MODEL_SAMPLES
    } else {
        effective_len
    };

    let encoded = if policy == LengthPolicy::ACTUAL {
        runner.run_actual_encoder(audio_slice, declared_len, cancel)?
    } else {
        runner.run_encoder(audio_slice, declared_len, policy.encoder_full, cancel)?
    };
    encoded.validate(config)?;
    let frames = encoded
        .valid_frames
        .min(calculate_encoder_frames(effective_len));
    if frames <= 1 {
        return Ok(RawHypothesis::default());
    }
    decode_frames(runner, config, &encoded, frames, cancel)
}

fn decode_frames<R: TdtRunner>(
    runner: &R,
    config: &TdtConfig,
    encoded: &EncodedFrames,
    frames: usize,
    cancel: &AtomicBool,
) -> Result<RawHypothesis, SttError> {
    let mut state = TdtLstmState::zeros(config.decoder_layers, config.decoder_hidden_size);
    let mut projection = runner.run_decoder(config.blank_id, &mut state)?;
    let mut hyp = RawHypothesis::default();
    let mut time = 0usize;
    let mut last_emission = None;
    let mut emissions_at_time = 0usize;

    while time < frames && hyp.tokens.len() < config.max_tokens_per_chunk {
        check_cancel(cancel)?;
        let decision = runner.run_joint(encoded.frame(time), &projection)?;
        let mut duration = map_duration_bin(decision.duration_bin, &config.duration_bins)?;
        let blank = decision.token_id == config.blank_id;
        let repeated = last_emission == Some(time);

        // A zero-duration label can emit again at the same frame. Force
        // progress on the second emission or a blank, and reuse the decoder
        // projection whenever the joint network skips a blank.
        if blank || repeated {
            duration = duration.max(1);
        }
        let emission_time = time;
        time = time.saturating_add(duration);
        if blank || time >= frames {
            continue;
        }
        hyp.push(decision);
        projection = runner.run_decoder(decision.token_id, &mut state)?;
        emissions_at_time = if repeated { emissions_at_time + 1 } else { 1 };
        last_emission = Some(emission_time);
        if emissions_at_time >= config.max_symbols_per_step {
            time = (time + 1).min(frames - 1);
            emissions_at_time = 0;
            last_emission = None;
        }
    }

    // Probe the last frames using FluidAudio's last-chunk order. A runner
    // can return padded frames beyond the represented audio, so clamp probes
    // against both the original encoder output and the effective frame count.
    let mut consecutive_blanks = 0;
    for step in 0..config.max_symbols_per_step {
        if consecutive_blanks >= config.consecutive_blank_limit
            || hyp.tokens.len() >= config.max_tokens_per_chunk
        {
            break;
        }
        check_cancel(cancel)?;
        let frame = [time.min(encoded.valid_frames - 1), frames - 1, frames - 2][step % 3];
        let decision = runner.run_joint(encoded.frame(frame), &projection)?;
        let duration = map_duration_bin(decision.duration_bin, &config.duration_bins)?;
        if decision.token_id == config.blank_id {
            consecutive_blanks += 1;
        } else {
            consecutive_blanks = 0;
            hyp.push(decision);
            projection = runner.run_decoder(decision.token_id, &mut state)?;
        }
        time = time.saturating_add(duration.max(1)).min(frames);
    }
    Ok(hyp)
}

#[cfg(test)]
mod tests;
