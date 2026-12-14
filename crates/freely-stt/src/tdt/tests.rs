use super::*;
use std::sync::atomic::AtomicUsize;

#[derive(Default)]
struct ScriptedRunner {
    decisions: Vec<JointDecision>,
    empty_passes: usize,
    truncate_encoder: bool,
    draft_padding: usize,
    initial_length: AtomicUsize,
    cursor: AtomicUsize,
    actual_encoder_calls: AtomicUsize,
    encoder_calls: AtomicUsize,
    windows: parking_lot::Mutex<Vec<(usize, usize)>>,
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
        padded_audio: &[f32],
        declared_audio_len: usize,
        _encoder_full_mel: bool,
        _cancel: &AtomicBool,
    ) -> Result<EncodedFrames, SttError> {
        self.encoder_calls.fetch_add(1, Ordering::Relaxed);
        assert_eq!(padded_audio.len(), MAX_MODEL_SAMPLES);
        let active = padded_audio
            .iter()
            .rposition(|&sample| sample != 0.0)
            .map_or(0, |index| index + 1);
        self.windows.lock().push((active, declared_audio_len));
        let frames = calculate_encoder_frames(declared_audio_len);
        Ok(EncodedFrames {
            data: vec![0.0; frames * ENCODER_HIDDEN_SIZE - usize::from(self.truncate_encoder)],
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
fn fixed_tensor_backends_keep_padded_and_trimmed_recovery_inputs_distinct() {
    let runner = ScriptedRunner {
        empty_passes: usize::MAX,
        ..Default::default()
    };
    let audio = vec![0.25; 40 * SAMPLES_PER_ENCODER_FRAME];
    let full = audio.len();
    let trimmed = 37 * SAMPLES_PER_ENCODER_FRAME;
    transcribe_window_tdt(
        &runner,
        &TdtVocabulary::from_map(HashMap::new()),
        &TdtConfig::default(),
        &audio,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(
        *runner.windows.lock(),
        [
            (full, full),
            (full, full),
            (full, MAX_MODEL_SAMPLES),
            (trimmed, trimmed),
            (trimmed, trimmed),
            (trimmed, MAX_MODEL_SAMPLES),
        ]
    );
    assert!(audio.iter().all(|&sample| sample == 0.25));
}

#[test]
fn empty_decode_recovery_counts_implicit_silence_in_duration_and_rms() {
    // A draft's right context can cross the two-second minimum, but those
    // silent frames must never increase its measured energy.
    let actual = EMPTY_RECOVERY_MIN_SAMPLES;
    for (level, expected) in [(0.01, true), (0.00305, false)] {
        let mut samples = vec![level; actual - 2 * SAMPLES_PER_ENCODER_FRAME];
        let borrowed = should_recover_empty_decode(&samples, actual);
        samples.resize(MAX_MODEL_SAMPLES, 0.0);
        assert_eq!(should_recover_empty_decode(&samples, actual), expected);
        assert_eq!(borrowed, expected);
    }
}

#[test]
fn invalid_encoder_output_is_reported_without_indexing_past_the_buffer() {
    let runner = ScriptedRunner {
        truncate_encoder: true,
        ..Default::default()
    };
    let result = transcribe_window_tdt(
        &runner,
        &TdtVocabulary::from_map(HashMap::new()),
        &TdtConfig::default(),
        &[0.1; MIN_AUDIO_SAMPLES],
        &AtomicBool::new(false),
    );
    assert!(matches!(result, Err(SttError::InferenceFailed(_))));
}

#[test]
fn finalization_respects_the_token_budget_even_for_zero_duration_labels() {
    let runner = ScriptedRunner {
        decisions: vec![
            JointDecision {
                token_id: 10,
                token_prob: 0.95,
                duration_bin: 0,
            };
            20
        ],
        ..Default::default()
    };
    let config = TdtConfig {
        max_tokens_per_chunk: 2,
        ..Default::default()
    };
    let result = transcribe_window_tdt(
        &runner,
        &TdtVocabulary::from_map(HashMap::from([(10, "▁hello".to_string())])),
        &config,
        &[0.1; MIN_AUDIO_SAMPLES],
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(result.token_count, config.max_tokens_per_chunk);
    assert_eq!(result.text, "hello hello");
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
    let err =
        transcribe_window_tdt(&runner, &vocab, &TdtConfig::default(), &audio, &cancel).unwrap_err();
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
            transcribe_window_tdt_with_intent(&runner, &vocab, &config, &audio, &cancel, intent)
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
