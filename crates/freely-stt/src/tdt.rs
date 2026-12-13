use crate::{SpeechDecodeIntent, SpeechHypothesis, SttError};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

pub const SAMPLE_RATE: usize = 16_000;
pub const MAX_MODEL_SAMPLES: usize = 240_000;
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
    confidences: Vec<f32>,
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), SttError> {
    if cancel.load(Ordering::Relaxed) {
        Err(SttError::Cancelled)
    } else {
        Ok(())
    }
}

pub fn frame_aligned_length(original_len: usize) -> usize {
    let aligned = original_len.div_ceil(SAMPLES_PER_ENCODER_FRAME) * SAMPLES_PER_ENCODER_FRAME;
    if aligned > original_len && aligned <= MAX_MODEL_SAMPLES {
        aligned
    } else {
        original_len
    }
}

pub fn calculate_encoder_frames(samples: usize) -> usize {
    samples.div_ceil(SAMPLES_PER_ENCODER_FRAME)
}

fn should_recover_empty_decode(samples: &[f32], actual_len: usize) -> bool {
    let len = actual_len.min(samples.len());
    if len < EMPTY_RECOVERY_MIN_SAMPLES {
        return false;
    }
    let energy: f64 = samples[..len]
        .iter()
        .map(|&s| (s as f64) * (s as f64))
        .sum();
    (energy / len as f64).sqrt() >= EMPTY_RECOVERY_MIN_RMS
}

fn recovery_is_credible(hyp: &RawHypothesis) -> bool {
    if hyp.tokens.len() < EMPTY_RECOVERY_MIN_TOKENS || hyp.confidences.is_empty() {
        return false;
    }
    let mean: f32 = hyp.confidences.iter().sum::<f32>() / hyp.confidences.len() as f32;
    mean >= EMPTY_RECOVERY_MIN_CONFIDENCE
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
    let mut padded = vec![0.0f32; MAX_MODEL_SAMPLES];
    padded[..samples.len()].copy_from_slice(samples);

    let mut hyp = run_single_pass(
        runner,
        config,
        &padded,
        aligned_len,
        LengthPolicy::ACTUAL,
        cancel,
    )?;

    if hyp.tokens.is_empty() && should_recover_empty_decode(&padded, aligned_len) {
        let attempts = match intent {
            SpeechDecodeIntent::Partial => 1,
            SpeechDecodeIntent::Final => LengthPolicy::RECOVERY_LADDER.len(),
        };
        for policy in LengthPolicy::RECOVERY_LADDER.into_iter().take(attempts) {
            check_cancel(cancel)?;
            let retry = run_single_pass(runner, config, &padded, aligned_len, policy, cancel)?;
            if recovery_is_credible(&retry) {
                hyp = retry;
                break;
            }
        }
    }

    check_cancel(cancel)?;
    let text = vocab.decode_tokens(&hyp.tokens);
    let confidence = if hyp.confidences.is_empty() || text.is_empty() {
        None
    } else {
        let mean = hyp.confidences.iter().sum::<f32>() / hyp.confidences.len() as f32;
        Some(mean.clamp(0.1, 1.0))
    };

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
    padded_audio: &[f32],
    full_length: usize,
    policy: LengthPolicy,
    cancel: &AtomicBool,
) -> Result<RawHypothesis, SttError> {
    check_cancel(cancel)?;

    let trimmed_len = full_length
        .saturating_sub(TRIMMED_TAIL_SAMPLES)
        .max(EMPTY_RECOVERY_MIN_SAMPLES)
        / SAMPLES_PER_ENCODER_FRAME
        * SAMPLES_PER_ENCODER_FRAME;
    let effective_len = if policy.trimmed_tail {
        trimmed_len
    } else {
        full_length
    };

    let mut owned_trimmed;
    let audio_slice: &[f32] = if policy.trimmed_tail && effective_len < padded_audio.len() {
        owned_trimmed = padded_audio.to_vec();
        let end = padded_audio.len().min(full_length);
        owned_trimmed[effective_len..end].fill(0.0);
        &owned_trimmed
    } else {
        padded_audio
    };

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
    let actual_frames = calculate_encoder_frames(effective_len);
    let effective_seq_len = encoded.valid_frames.min(actual_frames);
    if effective_seq_len <= 1 {
        return Ok(RawHypothesis::default());
    }

    let last_timestep = effective_seq_len - 1;
    let mut state = TdtLstmState::zeros(config.decoder_layers, config.decoder_hidden_size);

    // Prime decoder with SOS = blank_id (8192).
    let mut cached_proj = runner.run_decoder(config.blank_id, &mut state)?;
    let mut hyp = RawHypothesis::default();
    let mut time_index: usize = 0;
    let mut safe_time: usize = 0;
    let mut last_emission_ts: Option<usize> = None;
    let mut emissions_at_ts: usize = 0;
    let mut tokens_processed: usize = 0;

    while time_index < effective_seq_len {
        check_cancel(cancel)?;

        let decision = runner.run_joint(encoded.frame(safe_time), &cached_proj)?;
        let mut label = decision.token_id;
        let mut score = clamp_prob(decision.token_prob);
        let mut duration = map_duration_bin(decision.duration_bin, &config.duration_bins)?;
        let mut is_blank = label == config.blank_id;

        if !is_blank
            && duration == 0
            && last_emission_ts == Some(time_index)
            && emissions_at_ts >= 1
        {
            duration = 1;
        }
        if is_blank && duration == 0 {
            duration = 1;
        }

        let mut emission_time = time_index;
        time_index += duration;
        safe_time = time_index.min(last_timestep);

        // Inner blank-skipping loop reusing cached decoder projection.
        while time_index < effective_seq_len && is_blank {
            check_cancel(cancel)?;
            emission_time = time_index;
            let inner = runner.run_joint(encoded.frame(safe_time), &cached_proj)?;
            label = inner.token_id;
            score = clamp_prob(inner.token_prob);
            duration = map_duration_bin(inner.duration_bin, &config.duration_bins)?;
            is_blank = label == config.blank_id;
            if is_blank && duration == 0 {
                duration = 1;
            }
            time_index += duration;
            safe_time = time_index.min(last_timestep);
        }

        if time_index < effective_seq_len && label != config.blank_id {
            tokens_processed += 1;
            if tokens_processed > config.max_tokens_per_chunk {
                break;
            }
            hyp.tokens.push(label);
            hyp.confidences.push(score);

            cached_proj = runner.run_decoder(label, &mut state)?;

            if last_emission_ts == Some(emission_time) {
                emissions_at_ts += 1;
            } else {
                last_emission_ts = Some(emission_time);
                emissions_at_ts = 1;
            }
            if emissions_at_ts >= config.max_symbols_per_step {
                time_index = (time_index + 1).min(last_timestep);
                safe_time = time_index.min(last_timestep);
                emissions_at_ts = 0;
                last_emission_ts = None;
            }
        }
    }

    // Last-chunk finalization (matches FluidAudio TdtDecoderV3 isLastChunk=true).
    let mut additional_steps = 0usize;
    let mut consecutive_blanks = 0usize;
    let mut final_time = time_index;
    let frame_count = encoded.valid_frames;
    while additional_steps < config.max_symbols_per_step
        && consecutive_blanks < config.consecutive_blank_limit
    {
        check_cancel(cancel)?;
        let variations = [
            final_time.min(frame_count - 1),
            (effective_seq_len - 1).min(frame_count - 1),
            effective_seq_len.saturating_sub(2).min(frame_count - 1),
        ];
        let frame_idx = variations[additional_steps % variations.len()];
        let decision = runner.run_joint(encoded.frame(frame_idx), &cached_proj)?;
        let duration = map_duration_bin(decision.duration_bin, &config.duration_bins)?;
        if decision.token_id == config.blank_id {
            consecutive_blanks += 1;
        } else {
            consecutive_blanks = 0;
            hyp.tokens.push(decision.token_id);
            hyp.confidences.push(clamp_prob(decision.token_prob));
            cached_proj = runner.run_decoder(decision.token_id, &mut state)?;
        }
        final_time = (final_time + duration.max(1)).min(effective_seq_len);
        additional_steps += 1;
    }

    Ok(hyp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[derive(Default)]
    struct ScriptedRunner {
        decisions: Vec<JointDecision>,
        empty_passes: usize,
        draft_padding: usize,
        initial_length: AtomicUsize,
        cursor: AtomicUsize,
        actual_encoder_calls: AtomicUsize,
        encoder_calls: AtomicUsize,
    }

    impl TdtRunner for ScriptedRunner {
        fn draft_padding_samples(&self) -> usize {
            self.draft_padding
        }

        fn run_actual_encoder(
            &self,
            padded_audio: &[f32],
            declared_audio_len: usize,
            cancel: &AtomicBool,
        ) -> Result<EncodedFrames, SttError> {
            self.actual_encoder_calls.fetch_add(1, Ordering::Relaxed);
            self.initial_length
                .store(declared_audio_len, Ordering::Relaxed);
            self.run_encoder(padded_audio, declared_audio_len, false, cancel)
        }

        fn run_encoder(
            &self,
            _padded_audio: &[f32],
            declared_audio_len: usize,
            _encoder_full_mel: bool,
            _cancel: &AtomicBool,
        ) -> Result<EncodedFrames, SttError> {
            self.encoder_calls.fetch_add(1, Ordering::Relaxed);
            let frames = calculate_encoder_frames(declared_audio_len);
            Ok(EncodedFrames {
                data: vec![0.0; frames * ENCODER_HIDDEN_SIZE],
                valid_frames: frames,
                hidden_size: ENCODER_HIDDEN_SIZE,
            })
        }

        fn run_decoder(
            &self,
            _target_token: i32,
            _state: &mut TdtLstmState,
        ) -> Result<Vec<f32>, SttError> {
            Ok(vec![0.0; DECODER_HIDDEN_SIZE])
        }

        fn run_joint(
            &self,
            _encoder_frame: &[f32],
            _decoder_proj: &[f32],
        ) -> Result<JointDecision, SttError> {
            if self.encoder_calls.load(Ordering::Relaxed) > self.empty_passes {
                let idx = self.cursor.fetch_add(1, Ordering::Relaxed);
                if let Some(decision) = self.decisions.get(idx) {
                    return Ok(*decision);
                }
            }
            Ok(JointDecision {
                token_id: 8192,
                token_prob: 0.99,
                duration_bin: 1,
            })
        }
    }

    #[test]
    fn decodes_sentencepiece_tokens_and_respects_cancel() {
        let mut map = HashMap::new();
        map.insert(10, "\u{2581}Hello".to_string());
        map.insert(11, "\u{2581}world".to_string());
        map.insert(12, "!".to_string());
        let vocab = TdtVocabulary::from_map(map);
        let runner = ScriptedRunner {
            decisions: vec![
                JointDecision {
                    token_id: 10,
                    token_prob: 0.95,
                    duration_bin: 1,
                },
                JointDecision {
                    token_id: 8192,
                    token_prob: 0.98,
                    duration_bin: 1,
                },
                JointDecision {
                    token_id: 11,
                    token_prob: 0.92,
                    duration_bin: 1,
                },
                JointDecision {
                    token_id: 12,
                    token_prob: 0.90,
                    duration_bin: 2,
                },
            ],
            ..Default::default()
        };
        let audio = vec![0.05f32; 16_000];
        let cancel = AtomicBool::new(false);
        let hyp = transcribe_window_tdt(&runner, &vocab, &TdtConfig::default(), &audio, &cancel)
            .expect("decode");
        assert_eq!(hyp.text, "Hello world!");
        assert_eq!(hyp.token_count, 3);

        cancel.store(true, Ordering::Relaxed);
        let err = transcribe_window_tdt(&runner, &vocab, &TdtConfig::default(), &audio, &cancel)
            .unwrap_err();
        assert!(matches!(err, SttError::Cancelled));
    }

    #[test]
    fn draft_silence_is_opt_in_and_does_not_expand_finals_or_admit_short_audio() {
        let vocab = TdtVocabulary::from_map(HashMap::new());
        let config = TdtConfig::default();
        let cancel = AtomicBool::new(false);
        for (samples, padding, draft_len, final_len) in [
            (5_120, 0, 5_120, 5_120),
            (5_120, 2_560, 7_680, 5_120),
            (5_440, 2_560, 8_960, 6_400),
            (239_999, 2_560, MAX_MODEL_SAMPLES, 239_999),
            (
                MAX_MODEL_SAMPLES,
                2_560,
                MAX_MODEL_SAMPLES,
                MAX_MODEL_SAMPLES,
            ),
            (MIN_AUDIO_SAMPLES - 1, 2_560, 0, 0),
        ] {
            let runner = ScriptedRunner {
                draft_padding: padding,
                ..Default::default()
            };
            let audio = vec![0.0; samples];
            for (intent, expected) in [
                (SpeechDecodeIntent::Partial, draft_len),
                (SpeechDecodeIntent::Final, final_len),
            ] {
                transcribe_window_tdt_with_intent(
                    &runner, &vocab, &config, &audio, &cancel, intent,
                )
                .unwrap();
                assert_eq!(runner.initial_length.load(Ordering::Relaxed), expected);
            }
        }
    }

    #[test]
    fn draft_padding_never_truncates_oversized_input_into_a_valid_window() {
        let runner = ScriptedRunner {
            draft_padding: 2_560,
            ..Default::default()
        };
        let result = transcribe_window_tdt_with_intent(
            &runner,
            &TdtVocabulary::from_map(HashMap::new()),
            &TdtConfig::default(),
            &vec![0.0; MAX_MODEL_SAMPLES + 1],
            &AtomicBool::new(false),
            SpeechDecodeIntent::Partial,
        );
        assert!(matches!(result, Err(SttError::InvalidWindow(_))));
        assert_eq!(runner.encoder_calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn draft_keeps_credible_speech_recovered_on_the_first_retry() {
        let runner = ScriptedRunner {
            empty_passes: 1,
            decisions: [10, 11]
                .map(|token_id| JointDecision {
                    token_id,
                    token_prob: 0.95,
                    duration_bin: 1,
                })
                .into(),
            ..Default::default()
        };
        let vocab = TdtVocabulary::from_map(HashMap::from([
            (10, "▁Hello".to_string()),
            (11, "▁again".to_string()),
        ]));
        let draft = transcribe_window_tdt_with_intent(
            &runner,
            &vocab,
            &TdtConfig::default(),
            &vec![0.05; 3 * SAMPLE_RATE],
            &AtomicBool::new(false),
            SpeechDecodeIntent::Partial,
        )
        .unwrap();
        assert_eq!(draft.text, "Hello again");
    }

    #[test]
    fn empty_drafts_retry_once_and_the_final_retains_full_recovery() {
        let runner = ScriptedRunner::default();
        let audio = vec![0.05; 3 * SAMPLE_RATE];
        let draft = transcribe_window_tdt_with_intent(
            &runner,
            &TdtVocabulary::from_map(HashMap::new()),
            &TdtConfig::default(),
            &audio,
            &AtomicBool::new(false),
            SpeechDecodeIntent::Partial,
        )
        .unwrap();
        assert_eq!(draft.token_count, 0);
        assert_eq!(runner.encoder_calls.load(Ordering::Relaxed), 2);
        let hypothesis = transcribe_window_tdt(
            &runner,
            &TdtVocabulary::from_map(HashMap::new()),
            &TdtConfig::default(),
            &audio,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(hypothesis.token_count, 0);
        assert_eq!(runner.actual_encoder_calls.load(Ordering::Relaxed), 2);
        assert_eq!(
            runner.encoder_calls.load(Ordering::Relaxed),
            3 + LengthPolicy::RECOVERY_LADDER.len()
        );
    }
}
