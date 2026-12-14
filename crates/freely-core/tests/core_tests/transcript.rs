use super::{segment, timed_segment};
use freely_core::*;

#[test]
fn partial_replacement_and_final_corrections() {
    let id = SegmentId::new();
    let mut store = TranscriptStore::default();
    assert_eq!(
        store.apply(TranscriptEvent::Insert(TranscriptSegment {
            id,
            finality: TranscriptFinality::Partial,
            ..segment("How would")
        })),
        ReconciliationResult::Accepted
    );
    assert_eq!(
        store.apply(TranscriptEvent::Update(TranscriptSegment {
            id,
            revision: 2,
            finality: TranscriptFinality::Partial,
            ..segment("How would retries work")
        })),
        ReconciliationResult::Accepted
    );
    assert_eq!(store.segments().len(), 1);
    assert_eq!(store.segments()[0].text, "How would retries work");
    assert_eq!(
        store.apply(TranscriptEvent::Finalize(TranscriptSegment {
            id,
            revision: 3,
            ..segment("How would retries work?")
        })),
        ReconciliationResult::Accepted
    );
    assert_eq!(
        store.apply(TranscriptEvent::Update(TranscriptSegment {
            id,
            revision: 2,
            finality: TranscriptFinality::Partial,
            ..segment("How")
        })),
        ReconciliationResult::StaleRevision
    );
    assert_eq!(
        store.apply(TranscriptEvent::Update(TranscriptSegment {
            id,
            revision: 4,
            finality: TranscriptFinality::Partial,
            ..segment("How")
        })),
        ReconciliationResult::StaleRevision
    );
    let correction = TranscriptSegment {
        id,
        revision: 4,
        ..segment("How would retries not work?")
    };
    assert_eq!(
        store.apply(TranscriptEvent::Revise(correction.clone())),
        ReconciliationResult::Accepted
    );
    assert_eq!(
        store.apply(TranscriptEvent::Upsert(correction)),
        ReconciliationResult::Duplicate
    );
    assert_eq!(store.segments()[0].confidence, None);
    assert_eq!(store.segments()[0].revision, 4);
}

#[test]
fn retraction_tombstone_prevents_old_callback_resurrection() {
    let mut store = TranscriptStore::default();
    let original = segment("Explain StateFlow");
    store.apply(TranscriptEvent::Upsert(original.clone()));
    assert_eq!(
        store.apply(TranscriptEvent::Retract {
            id: original.id,
            source: original.source,
            stream_epoch: SourceEpoch::default(),
            revision: 2,
            sequence: None,
        }),
        ReconciliationResult::Accepted
    );
    assert!(store.segments().is_empty());
    assert_eq!(
        store.apply(TranscriptEvent::Upsert(original.clone())),
        ReconciliationResult::StaleRevision
    );
    assert_eq!(
        store.apply(TranscriptEvent::Retract {
            id: original.id,
            source: original.source,
            stream_epoch: SourceEpoch::default(),
            revision: 1,
            sequence: None,
        }),
        ReconciliationResult::StaleRevision
    );
}

#[test]
fn timestamp_ordering_does_not_depend_on_arrival() {
    let a = TranscriptSegment {
        source: AudioSource::LocalUser,
        ..timed_segment("local", 8, 2.0, 3.0)
    };
    let b = timed_segment("earlier", 12, 1.0, 2.0);
    let c = timed_segment("remote", 5, 2.0, 3.0);
    let mut first = TranscriptStore::default();
    let mut second = TranscriptStore::default();
    for v in [&a, &b, &c] {
        first.apply(TranscriptEvent::Upsert(v.clone()));
    }
    for v in [&c, &b, &a] {
        second.apply(TranscriptEvent::Upsert(v.clone()));
    }
    assert_eq!(first.segments(), second.segments());
    let segs = first.segments();
    let texts: Vec<&str> = segs.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(texts, vec!["earlier", "local", "remote"]);
}

#[test]
fn gaps_and_source_epochs_remain_explicit() {
    let mut store = TranscriptStore::default();
    let old = segment("existing conversation");
    store.apply(TranscriptEvent::Upsert(old));
    store.set_source_epoch(SourceEpoch::new(2), AudioSource::SystemAudio);
    store.set_source_epoch(SourceEpoch::new(1), AudioSource::SystemAudio);
    assert_eq!(
        store.apply(TranscriptEvent::Upsert(timed_segment(
            "late callback",
            2,
            1.0,
            2.0
        ))),
        ReconciliationResult::WrongEpoch
    );
    assert_eq!(
        store.apply(TranscriptEvent::Upsert(TranscriptSegment {
            stream_epoch: SourceEpoch::new(2),
            ..timed_segment("new decoder", 1, 3.0, 4.0)
        })),
        ReconciliationResult::Accepted
    );
    assert_eq!(store.segments().len(), 2);
    let gap = AudioDiscontinuity {
        source: AudioSource::SystemAudio,
        stream_epoch: SourceEpoch::new(2),
        start_time: 2.0,
        end_time: 3.0,
        cause: DiscontinuityCause::DeviceChanged,
        lost_duration: None,
    };
    assert_eq!(
        store.apply(TranscriptEvent::Gap(gap.clone())),
        ReconciliationResult::Accepted
    );
    assert_eq!(
        store.apply(TranscriptEvent::Gap(gap)),
        ReconciliationResult::Duplicate
    );
    assert_eq!(store.gaps()[0].dropped_duration(), 1.0);
    assert_eq!(
        store.apply(TranscriptEvent::Upsert(TranscriptSegment {
            source: AudioSource::LocalUser,
            ..timed_segment("local remains active", 1, 3.0, 4.0)
        })),
        ReconciliationResult::Accepted
    );
}

#[test]
fn all_transcript_retention_boundaries() {
    let mut count = TranscriptStore::new(TranscriptLimits::new(600.0, 2, 2 * 1024 * 1024, 128));
    for i in 1..=3u64 {
        count.apply(TranscriptEvent::Upsert(timed_segment(
            &format!("value {i}"),
            i,
            i as f64,
            i as f64 + 0.5,
        )));
    }
    assert_eq!(count.enforce_limits().len(), 1);
    assert_eq!(count.segments().len(), 2);
    assert!(count.context_limited());
    assert_eq!(
        count.apply(TranscriptEvent::Upsert(segment("old callback"))),
        ReconciliationResult::RetiredSegment
    );

    let mut age = TranscriptStore::new(TranscriptLimits::new(3.0, 2000, 2 * 1024 * 1024, 128));
    age.apply(TranscriptEvent::Upsert(segment("old")));
    age.apply(TranscriptEvent::Upsert(timed_segment("new", 2, 10.0, 11.0)));
    assert_eq!(age.enforce_limits().len(), 1);

    let mut bytes = TranscriptStore::new(TranscriptLimits::new(600.0, 2000, 128, 128));
    bytes.apply(TranscriptEvent::Upsert(segment(&"a".repeat(100))));
    bytes.apply(TranscriptEvent::Upsert(timed_segment(
        &"b".repeat(100),
        2,
        3.0,
        4.0,
    )));
    assert_eq!(bytes.enforce_limits().len(), 1);
    assert_eq!(bytes.text_bytes(), 100);
    assert_eq!(
        bytes.apply(TranscriptEvent::Upsert(timed_segment(
            &"x".repeat(129),
            3,
            1.0,
            2.0
        ))),
        ReconciliationResult::InvalidSegment
    );
}

#[test]
fn invalid_time_and_identity_are_rejected() {
    let mut store = TranscriptStore::default();
    assert_eq!(
        store.apply(TranscriptEvent::Upsert(timed_segment(
            "negative", 1, -1.0, 2.0
        ))),
        ReconciliationResult::InvalidSegment
    );
    assert_eq!(
        store.apply(TranscriptEvent::Upsert(timed_segment(
            "nan",
            1,
            f64::NAN,
            2.0
        ))),
        ReconciliationResult::InvalidSegment
    );
    assert_eq!(
        store.apply(TranscriptEvent::Upsert(timed_segment(
            "backward", 1, 3.0, 2.0
        ))),
        ReconciliationResult::InvalidSegment
    );
    let a = segment("first");
    store.apply(TranscriptEvent::Upsert(a.clone()));
    assert_eq!(
        store.apply(TranscriptEvent::Upsert(TranscriptSegment {
            id: a.id,
            source: AudioSource::LocalUser,
            revision: 2,
            ..segment("wrong source")
        })),
        ReconciliationResult::InvalidSegment
    );
}

#[test]
fn eviction_of_old_decoder_epoch_does_not_retire_new_decoder_sequences() {
    let mut store = TranscriptStore::new(TranscriptLimits::new(600.0, 2, 2 * 1024 * 1024, 128));
    store.apply(TranscriptEvent::Upsert(timed_segment(
        "old decoder",
        100,
        1.0,
        2.0,
    )));
    store.set_source_epoch(SourceEpoch::new(2), AudioSource::SystemAudio);
    store.apply(TranscriptEvent::Upsert(TranscriptSegment {
        stream_epoch: SourceEpoch::new(2),
        ..timed_segment("new first", 1, 3.0, 4.0)
    }));
    store.apply(TranscriptEvent::Upsert(TranscriptSegment {
        stream_epoch: SourceEpoch::new(2),
        ..timed_segment("new second", 2, 5.0, 6.0)
    }));
    assert_eq!(store.enforce_limits().len(), 1);
    assert_eq!(
        store.apply(TranscriptEvent::Upsert(TranscriptSegment {
            stream_epoch: SourceEpoch::new(2),
            ..timed_segment("new third", 3, 7.0, 8.0)
        })),
        ReconciliationResult::Accepted
    );
}

#[test]
fn bounded_tombstones_still_reject_retired_retractions() {
    let mut store = TranscriptStore::new(TranscriptLimits::new(600.0, 2, 2 * 1024 * 1024, 128));
    let mut first = None;
    for index in 1..=10u64 {
        let value = timed_segment(
            "temporary hypothesis",
            index,
            index as f64,
            index as f64 + 0.5,
        );
        if first.is_none() {
            first = Some(value.clone());
        }
        store.apply(TranscriptEvent::Upsert(value.clone()));
        store.apply(TranscriptEvent::Retract {
            id: value.id,
            source: value.source,
            stream_epoch: value.stream_epoch,
            revision: 2,
            sequence: None,
        });
    }
    assert!(store.context_limited());
    assert_eq!(
        store.apply(TranscriptEvent::Upsert(first.unwrap())),
        ReconciliationResult::RetiredSegment
    );
    assert!(store.segments().is_empty());
    let unknown = SegmentId::new();
    assert_eq!(
        store.apply(TranscriptEvent::Retract {
            id: unknown,
            source: AudioSource::SystemAudio,
            stream_epoch: SourceEpoch::default(),
            revision: 3,
            sequence: None,
        }),
        ReconciliationResult::InvalidSegment
    );
    assert_eq!(
        store.apply(TranscriptEvent::Retract {
            id: unknown,
            source: AudioSource::SystemAudio,
            stream_epoch: SourceEpoch::default(),
            revision: 3,
            sequence: Some(20),
        }),
        ReconciliationResult::Accepted
    );
    assert_eq!(
        store.apply(TranscriptEvent::Upsert(TranscriptSegment {
            id: unknown,
            ..timed_segment("late first insert", 20, 20.0, 21.0)
        })),
        ReconciliationResult::StaleRevision
    );
}

#[test]
fn coalesced_gap_retains_measured_loss_separate_from_covering_span() {
    let mut store = TranscriptStore::default();
    let value = AudioDiscontinuity {
        source: AudioSource::SystemAudio,
        stream_epoch: SourceEpoch::default(),
        start_time: 10.0,
        end_time: 20.0,
        cause: DiscontinuityCause::Overflow,
        lost_duration: Some(0.8),
    };
    assert_eq!(value.dropped_duration(), 0.8);
    assert_eq!(
        store.apply(TranscriptEvent::Gap(value)),
        ReconciliationResult::Accepted
    );
    assert_eq!(
        store.apply(TranscriptEvent::Gap(AudioDiscontinuity {
            source: AudioSource::SystemAudio,
            stream_epoch: SourceEpoch::default(),
            start_time: 10.0,
            end_time: 20.0,
            cause: DiscontinuityCause::Overflow,
            lost_duration: Some(11.0),
        })),
        ReconciliationResult::InvalidSegment
    );
    assert_eq!(
        store.apply(TranscriptEvent::Gap(AudioDiscontinuity {
            source: AudioSource::SystemAudio,
            stream_epoch: SourceEpoch::default(),
            start_time: 10.0,
            end_time: 20.0,
            cause: DiscontinuityCause::Overflow,
            lost_duration: Some(f64::NAN),
        })),
        ReconciliationResult::InvalidSegment
    );
}

#[test]
fn retracted_segment_keeps_its_source_sequence() {
    let mut store = TranscriptStore::default();
    let value = segment("Initial words");
    let retract = |sequence, revision| TranscriptEvent::Retract {
        id: value.id,
        source: value.source,
        stream_epoch: value.stream_epoch,
        revision,
        sequence: Some(sequence),
    };
    assert_eq!(store.apply(retract(1, 2)), ReconciliationResult::Accepted);
    assert_eq!(
        store.apply(retract(3, 3)),
        ReconciliationResult::InvalidSegment
    );
    assert_eq!(
        store.apply(TranscriptEvent::Revise(TranscriptSegment {
            sequence: 2,
            revision: 4,
            ..value.clone()
        })),
        ReconciliationResult::InvalidSegment
    );
    assert_eq!(
        store.apply(TranscriptEvent::Revise(TranscriptSegment {
            revision: 4,
            ..value
        })),
        ReconciliationResult::Accepted
    );
}

#[test]
fn retention_uses_end_time_even_inside_a_longer_overlapping_turn() {
    let mut store = TranscriptStore::new(TranscriptLimits::new(5.0, 10, 1_024, 4));
    let long = timed_segment("Meeting audio", 1, 0.0, 7.0);
    let short = TranscriptSegment {
        source: AudioSource::LocalUser,
        ..timed_segment("Local interruption", 1, 1.0, 2.0)
    };
    let recent = timed_segment("Later meeting audio", 2, 9.0, 10.0);
    for value in [&long, &short, &recent] {
        assert_eq!(
            store.apply(TranscriptEvent::Insert(value.clone())),
            ReconciliationResult::Accepted
        );
    }
    assert_eq!(store.enforce_limits(), vec![short]);
    assert_eq!(store.segments(), vec![long, recent]);
}
