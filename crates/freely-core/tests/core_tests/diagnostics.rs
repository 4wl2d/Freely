use freely_core::*;

#[test]
fn audio_timeline_uses_source_duration_and_independent_stream_state() {
    let mut timeline = AudioTimeline::new();
    let samples = vec![0.0f32; 1_600];
    let first = AudioFrame {
        source: AudioSource::SystemAudio,
        epoch: SessionEpoch::new(1),
        stream_epoch: SourceEpoch::default(),
        sequence: 1,
        format: AudioFormat::default(),
        timestamp: 1.0,
        samples: samples.clone(),
    };
    assert_eq!(first.duration(), 0.1);
    assert!(timeline.observe(&first).is_none());
    let local = AudioFrame {
        source: AudioSource::LocalUser,
        timestamp: 10.0,
        ..first.clone()
    };
    assert!(timeline.observe(&local).is_none());
    let next = AudioFrame {
        sequence: 2,
        timestamp: 1.1,
        ..first.clone()
    };
    assert!(timeline.observe(&next).is_none());
    let overflow = AudioFrame {
        sequence: 3,
        timestamp: 2.2,
        ..first.clone()
    };
    let gap = timeline.observe(&overflow).expect("gap");
    assert!((gap.dropped_duration() - 1.0).abs() < 0.00001);
    assert_eq!(gap.source, AudioSource::SystemAudio);
    let changed = AudioFrame {
        stream_epoch: SourceEpoch::new(2),
        sequence: 1,
        timestamp: 5.0,
        ..first
    };
    assert!(timeline.observe(&changed).is_none());
}

#[test]
fn diagnostics_retain_only_bounded_recent_measurements() {
    let mut metric = BoundedMetric::new(100);
    for value in 1..=10_000 {
        metric.record(value as f64);
    }
    metric.record(f64::INFINITY);
    metric.record(-1.0);
    let result = metric.snapshot();
    assert_eq!(result.count, 10_000);
    assert_eq!(result.retained_samples, 100);
    assert_eq!(result.p50, Some(9_950.0));
    assert_eq!(result.p95, Some(9_995.0));
}
