use super::{segment, timed_segment};
use freely_core::*;

#[test]
fn background_summary_skips_unchanged_speech_and_an_oversized_first_segment() {
    for first in ["Brief opening".to_string(), "x".repeat(8_001)] {
        let mut engine =
            ConversationEngine::new(TranscriptLimits::new(600.0, 5, 2 * 1024 * 1024, 128));
        let epoch = SessionEpoch::new(1);
        engine.begin(SessionId::new(), epoch, false);
        engine.apply(TranscriptEvent::Insert(segment(&first)), epoch, 2.5);
        for index in 2..=4 {
            let mut statement = segment(&format!("Decision {index}"));
            statement.sequence = index;
            statement.start_time = (index * 3) as f64;
            statement.end_time = statement.start_time + 1.0;
            engine.apply(
                TranscriptEvent::Insert(statement),
                epoch,
                (index * 3 + 2) as f64,
            );
        }
        let request = engine.prepare_summary(45.0).expect("eligible decisions");
        assert!(request.text.contains("Decision 4"));
        assert!(request.text.len() <= 8_000);
        assert_eq!(
            request.references.len(),
            if first.len() > 8_000 { 3 } else { 4 }
        );
        assert!(engine.commit_summary(&request, "Decisions recorded", vec![], vec![], 46.0));
        assert!(engine.prepare_summary(347.0).is_none());
        let mut next = segment("Additional decision");
        next.sequence = 5;
        next.start_time = 350.0;
        next.end_time = 351.0;
        engine.apply(TranscriptEvent::Insert(next), epoch, 352.0);
        let latest = engine.prepare_summary(382.0).expect("new speech");
        assert!(latest.text.contains("Additional decision"));
    }
}

#[test]
fn summary_commit_fences_revision_race_and_stop() {
    let mut engine = ConversationEngine::new(TranscriptLimits::new(600.0, 8, 2 * 1024 * 1024, 128));
    let epoch = SessionEpoch::new(1);
    engine.begin(SessionId::new(), epoch, false);
    let first = segment("We decided to preserve ordering");
    engine.apply(TranscriptEvent::Upsert(first.clone()), epoch, 3.0);
    for index in 2..=6u64 {
        engine.apply(
            TranscriptEvent::Upsert(timed_segment(
                &format!("A stable statement {index}"),
                index,
                (index * 4) as f64,
                (index * 4 + 1) as f64,
            )),
            epoch,
            (index * 4 + 2) as f64,
        );
    }
    let request = engine.prepare_summary(310.0).expect("req1");
    assert!(engine.prepare_summary(311.0).is_none());
    engine.apply(
        TranscriptEvent::Revise(TranscriptSegment {
            id: first.id,
            revision: 2,
            ..segment("We decided not to preserve ordering")
        }),
        epoch,
        312.0,
    );
    assert!(!engine.commit_summary(&request, "Ordering is preserved", vec![], vec![], 313.0));
    let second = engine.prepare_summary(314.0).expect("req2");
    assert!(engine.commit_summary(
        &second,
        "Ordering may be lost",
        vec!["Needs confirmation".into()],
        vec![],
        315.0
    ));
    engine.apply(
        TranscriptEvent::Revise(TranscriptSegment {
            id: first.id,
            revision: 3,
            ..segment("We have not decided about ordering")
        }),
        epoch,
        316.0,
    );
    assert_eq!(engine.rolling_summary().map(|s| s.facts.as_str()), Some(""));
    let third = engine.prepare_summary(620.0).expect("req3");
    engine.stop(SessionEpoch::new(2));
    assert!(!engine.commit_summary(&third, "Late summary", vec![], vec![], 621.0));
}

#[test]
fn source_change_fences_pending_summary_without_erasing_historical_provenance() {
    let mut engine = ConversationEngine::new(TranscriptLimits::new(600.0, 8, 2 * 1024 * 1024, 128));
    let epoch = SessionEpoch::new(1);
    engine.begin(SessionId::new(), epoch, false);
    for index in 1..=6u64 {
        engine.apply(
            TranscriptEvent::Upsert(timed_segment(
                &format!("The original source statement {index}"),
                index,
                (index * 4) as f64,
                (index * 4 + 1) as f64,
            )),
            epoch,
            (index * 4 + 2) as f64,
        );
    }
    let pending = engine.prepare_summary(310.0).expect("pending");
    engine.set_source_epoch(SourceEpoch::new(2), AudioSource::SystemAudio, epoch);
    assert!(!engine.commit_summary(&pending, "Late source summary", vec![], vec![], 311.0));
    let update = engine.tick(312.0, Some(epoch));
    assert_eq!(update.segments.len(), 6);
    assert!(update
        .segments
        .iter()
        .all(|s| s.source == AudioSource::SystemAudio && s.stream_epoch == SourceEpoch::default()));
}

#[test]
fn late_audio_gap_invalidates_in_flight_and_committed_summaries() {
    let mut engine = ConversationEngine::new(TranscriptLimits::new(600.0, 8, 2 * 1024 * 1024, 128));
    let epoch = SessionEpoch::new(1);
    engine.begin(SessionId::new(), epoch, false);
    for index in 1..=6u64 {
        engine.apply(
            TranscriptEvent::Upsert(timed_segment(
                &format!("Stable source statement {index}"),
                index,
                (index * 4) as f64,
                (index * 4 + 1) as f64,
            )),
            epoch,
            (index * 4 + 2) as f64,
        );
    }
    let first = engine.prepare_summary(310.0).expect("first");
    engine.apply(
        TranscriptEvent::Gap(AudioDiscontinuity {
            source: AudioSource::SystemAudio,
            stream_epoch: SourceEpoch::default(),
            start_time: 4.2,
            end_time: 4.4,
            cause: DiscontinuityCause::Overflow,
            lost_duration: None,
        }),
        epoch,
        311.0,
    );
    assert!(!engine.commit_summary(&first, "Unsafe summary", vec![], vec![], 312.0));
    let second = engine.prepare_summary(313.0).expect("second");
    assert!(!second.references.iter().any(|r| r.sequence == 1));
    assert!(engine.commit_summary(&second, "Remaining facts", vec![], vec![], 314.0));
    engine.apply(
        TranscriptEvent::Gap(AudioDiscontinuity {
            source: AudioSource::SystemAudio,
            stream_epoch: SourceEpoch::default(),
            start_time: 8.2,
            end_time: 8.4,
            cause: DiscontinuityCause::Overflow,
            lost_duration: None,
        }),
        epoch,
        315.0,
    );
    assert_eq!(engine.rolling_summary().map(|s| s.facts.as_str()), Some(""));
}

#[test]
fn summary_commit_must_describe_the_prepared_excerpt() {
    let mut engine = ConversationEngine::default();
    let epoch = SessionEpoch::new(1);
    engine.begin(SessionId::new(), epoch, false);
    for index in 1..=4 {
        let time = index as f64 * 3.0;
        let value = timed_segment("Weekly progress", index, time, time + 1.0);
        engine.apply(TranscriptEvent::Insert(value), epoch, time + 1.5);
    }
    let request = engine.prepare_summary(310.0).unwrap();
    let mut changed = request.clone();
    changed.references.clear();
    assert!(!engine.commit_summary(&changed, "No evidence", vec![], vec![], 311.0));
    assert!(engine.summary_request_is_current(request.id));
    assert!(engine.commit_summary(&request, "Prepared facts", vec![], vec![], 312.0));
}
