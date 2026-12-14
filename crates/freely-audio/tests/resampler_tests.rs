use freely_audio::{AudioNormalizer, CapturedAudio};

#[test]
fn native_rate_frames_are_sanitized_without_copying_healthy_audio() {
    for (mut normalizer, sample_rate) in [
        (AudioNormalizer::new(), 16_000.0),
        (AudioNormalizer::for_24khz(), 24_000.0),
    ] {
        let mut frame = CapturedAudio {
            samples: vec![0.5, f32::NAN, f32::INFINITY, -0.25],
            sample_rate,
            ..Default::default()
        };
        assert_eq!(
            normalizer.convert_into_scratch(&frame).unwrap(),
            &[0.5, 0.0, 0.0, -0.25]
        );
        frame.samples.fill(0.5);
        let samples = normalizer.convert_into_scratch(&frame).unwrap();
        assert_eq!(samples.as_ptr(), frame.samples.as_ptr());
    }
}

#[test]
fn resampler_downsamples_48khz_and_preserves_sine() {
    let source: Vec<f32> = (0..4_800)
        .map(|i| ((i as f64) * 2.0 * std::f64::consts::PI * 440.0 / 48_000.0).sin() as f32)
        .collect();
    let frame = CapturedAudio {
        samples: source,
        sample_rate: 48_000.0,
        timestamp: 12.0,
        sequence: 1,
    };
    let mut norm = AudioNormalizer::new();
    let normalized = norm.convert(&frame).unwrap();
    assert!((normalized.len() as isize - 1_600).abs() <= 16);
    assert!(normalized.iter().all(|s| s.is_finite()));
    let peak = normalized.iter().map(|s| s.abs()).fold(0.0f32, f32::max);
    assert!(peak > 0.9, "expected sine peak > 0.9, got {peak}");
    assert_eq!(frame.timestamp, 12.0);
}

#[test]
fn downsampling_rejects_out_of_band_audio_before_it_aliases_into_speech() {
    for sample_rate in [44_100.0, 48_000.0] {
        let mut normalizer = AudioNormalizer::new();
        let mut output = Vec::new();
        for index in 0..10 {
            let samples = (0..480)
                .map(|offset| {
                    let time = (index * 480 + offset) as f64 / sample_rate;
                    (time * std::f64::consts::TAU * 12_000.0).sin() as f32
                })
                .collect();
            let frame = CapturedAudio {
                samples,
                sample_rate,
                timestamp: index as f64 * 480.0 / sample_rate,
                sequence: index as u64,
            };
            output.extend_from_slice(normalizer.convert_into_scratch(&frame).unwrap());
        }
        let steady_state = &output[320..];
        let rms = (steady_state
            .iter()
            .map(|sample| sample * sample)
            .sum::<f32>()
            / steady_state.len() as f32)
            .sqrt();
        assert!(
            rms < 0.05,
            "{sample_rate} Hz input produced alias RMS {rms}"
        );
    }
}

#[test]
fn converter_handles_sequential_blocks_and_rate_changes_without_stale_audio() {
    let mut normalizer = AudioNormalizer::new();
    let mut count = 0usize;
    for index in 0..100 {
        let input = CapturedAudio {
            samples: vec![0.25f32; 1_024],
            sample_rate: 48_000.0,
            timestamp: ((index * 1_024) as f64) / 48_000.0,
            sequence: index as u64,
        };
        count += normalizer.convert(&input).unwrap().len();
    }
    assert!(
        (count as f64 - 102_400.0 / 3.0).abs() < 2.0,
        "got count={count}"
    );

    let direct = CapturedAudio {
        samples: vec![0.9f32; 1_600],
        sample_rate: 16_000.0,
        timestamp: 3.0,
        sequence: 100,
    };
    assert_eq!(normalizer.convert(&direct).unwrap(), direct.samples);

    let restarted = CapturedAudio {
        samples: vec![0.0f32; 4_800],
        sample_rate: 48_000.0,
        timestamp: 4.0,
        sequence: 101,
    };
    assert!(normalizer
        .convert(&restarted)
        .unwrap()
        .iter()
        .all(|&s| s == 0.0));
}

#[test]
fn normalizer_24khz_keeps_the_wider_band_and_rejects_aliasing() {
    let rms_after_downsampling = |frequency: f64| {
        let mut normalizer = AudioNormalizer::for_24khz();
        let mut output = Vec::new();
        let sample_rate = 48_000.0;
        let block = 479;
        for index in 0..12 {
            let samples = (index * block..(index + 1) * block)
                .map(|position| {
                    (position as f64 * std::f64::consts::TAU * frequency / sample_rate).sin() as f32
                })
                .collect();
            let frame = CapturedAudio {
                samples,
                sample_rate,
                timestamp: (index * block) as f64 / sample_rate,
                sequence: index as u64,
            };
            output.extend_from_slice(normalizer.convert_into_scratch(&frame).unwrap());
        }
        assert_eq!(output.len(), 12 * block / 2);
        let steady = &output[480..];
        (steady.iter().map(|sample| sample * sample).sum::<f32>() / steady.len() as f32).sqrt()
    };

    assert!(rms_after_downsampling(8_000.0) > 0.6);
    assert!(rms_after_downsampling(18_000.0) < 0.02);
}

#[test]
fn normalizer_24khz_carries_upsample_phase_and_passes_through_native_pcm() {
    let mut normalizer = AudioNormalizer::for_24khz();
    let mut output = Vec::new();
    let frequency = 110.0;
    let sample_rate = 16_000.0;
    let block = 127;
    for index in 0..10 {
        let samples = (index * block..(index + 1) * block)
            .map(|position| {
                (position as f64 * std::f64::consts::TAU * frequency / sample_rate).sin() as f32
            })
            .collect();
        let frame = CapturedAudio {
            samples,
            sample_rate,
            timestamp: (index * block) as f64 / sample_rate,
            sequence: index as u64,
        };
        output.extend_from_slice(normalizer.convert_into_scratch(&frame).unwrap());
    }
    assert!(output.len().abs_diff(10 * block * 3 / 2) <= 1);
    for (position, sample) in output.into_iter().enumerate() {
        let expected =
            (position as f64 * std::f64::consts::TAU * frequency / 24_000.0).sin() as f32;
        assert!((sample - expected).abs() < 0.055);
    }

    let native = CapturedAudio {
        samples: vec![-0.5, 0.25, 0.9],
        sample_rate: 24_000.0,
        timestamp: 1.0,
        sequence: 10,
    };
    let normalized = normalizer.convert_into_scratch(&native).unwrap();
    assert_eq!(normalized.as_ptr(), native.samples.as_ptr());
    assert_eq!(normalized, native.samples.as_slice());
}
