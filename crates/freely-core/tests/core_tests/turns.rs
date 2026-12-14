use super::timed_segment;
use freely_core::*;
use std::collections::HashSet;

#[test]
fn turns_span_segments_and_wait_for_boundary() {
    let values = vec![
        timed_segment("What is the difference", 1, 1.0, 1.5),
        timed_segment("between StateFlow and SharedFlow", 2, 1.6, 2.0),
    ];
    let early = TurnBuilder::build_default(&values, 2.1);
    assert_eq!(early.len(), 1);
    assert!(!early[0].is_stable);
    let stable = TurnBuilder::build_default(&values, 2.31);
    assert!(stable[0].is_stable);
    assert_eq!(
        stable[0].text,
        "What is the difference between StateFlow and SharedFlow"
    );
    assert_eq!(stable[0].segment_ids.len(), 2);
}

#[test]
fn turn_identity_and_revision_survive_late_prepend_and_retraction() {
    let first = timed_segment("between StateFlow and SharedFlow", 2, 2.0, 3.0);
    let initial = TurnBuilder::build_default(std::slice::from_ref(&first), 4.0);
    let earlier = timed_segment("Explain the difference", 1, 1.0, 1.5);
    let prepended = TurnBuilder::build(
        &[earlier.clone(), first.clone()],
        4.0,
        0.9,
        0.3,
        &[],
        &initial,
    );
    assert_eq!(prepended.len(), 1);
    assert_eq!(prepended[0].id, initial[0].id);
    assert_eq!(prepended[0].revision, initial[0].revision + 1);
    let retracted =
        TurnBuilder::build(std::slice::from_ref(&first), 4.0, 0.9, 0.3, &[], &prepended);
    assert_eq!(retracted[0].id, initial[0].id);
    assert_eq!(retracted[0].revision, prepended[0].revision + 1);
    let unchanged =
        TurnBuilder::build(std::slice::from_ref(&first), 5.0, 0.9, 0.3, &[], &retracted);
    assert_eq!(unchanged[0].revision, retracted[0].revision);
    let local = TranscriptSegment {
        source: AudioSource::LocalUser,
        ..timed_segment("An interruption", 1, 1.7, 1.9)
    };
    let split = TurnBuilder::build(&[earlier, local, first], 5.0, 0.9, 0.3, &[], &prepended);
    let ids: HashSet<TurnId> = split.iter().map(|t| t.id).collect();
    assert_eq!(ids.len(), 3);
}

#[test]
fn overlap_and_echo_do_not_erase_local_speech() {
    let remote = timed_segment(
        "Explain how StateFlow handles concurrent updates",
        1,
        1.0,
        3.0,
    );
    let local = TranscriptSegment {
        source: AudioSource::LocalUser,
        ..timed_segment(
            "Explain how StateFlow handles concurrent updates",
            1,
            1.2,
            3.1,
        )
    };
    let turns = TurnBuilder::build_default(&[remote.clone(), local], 4.0);
    assert_eq!(turns.len(), 2);
    assert!(turns.last().unwrap().possible_cross_source_duplicate);
    let intentional = TranscriptSegment {
        source: AudioSource::LocalUser,
        ..timed_segment(
            "Explain how StateFlow handles concurrent updates",
            1,
            6.0,
            8.0,
        )
    };
    assert!(
        !TurnBuilder::build_default(&[remote.clone(), intentional], 9.0)
            .last()
            .unwrap()
            .possible_cross_source_duplicate
    );
    let acknowledgment = TranscriptSegment {
        source: AudioSource::LocalUser,
        ..timed_segment("yes okay", 1, 1.2, 1.5)
    };
    assert!(
        !TurnBuilder::build_default(&[remote, acknowledgment], 4.0)
            .last()
            .unwrap()
            .possible_cross_source_duplicate
    );
}

#[test]
fn nested_segments_cannot_shorten_the_turn_or_hide_a_gap() {
    let segments = [
        timed_segment("Should we change the deadline?", 1, 1.0, 9.0),
        timed_segment("For the demo", 2, 2.0, 3.0),
    ];
    let turns = TurnBuilder::build_default(&segments, 9.1);
    assert_eq!(turns[0].end_time, 9.0);
    assert!(!turns[0].is_stable);
    let gap = AudioDiscontinuity {
        source: AudioSource::SystemAudio,
        stream_epoch: SourceEpoch::default(),
        start_time: 6.0,
        end_time: 6.5,
        cause: DiscontinuityCause::Overflow,
        lost_duration: None,
    };
    let turns = TurnBuilder::build(&segments, 10.0, 0.9, 0.3, &[gap], &turns);
    assert!(turns[0].has_audio_gap);
}
