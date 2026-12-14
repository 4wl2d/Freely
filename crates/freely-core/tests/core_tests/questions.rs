use super::{segment, timed_segment};
use freely_core::*;

#[test]
fn layered_question_heuristics() {
    for text in [
        "What is StateFlow",
        "Would you preserve ordering",
        "Explain how retries work",
        "Please compare these approaches",
        "Show me an implementation",
    ] {
        assert!(
            IntentHeuristics::classify(text, false).is_some(),
            "expected trigger for {text}"
        );
    }
    for text in [
        "That is interesting?",
        "I wonder why that happened",
        "yes?",
        "StateFlow has replay",
        "We should compare these tomorrow",
    ] {
        assert!(
            IntentHeuristics::classify(text, false).is_none(),
            "expected nil for {text}"
        );
    }
    assert_eq!(
        IntentHeuristics::classify("Now assume the process dies", true),
        Some(QuestionTrigger::FollowUp)
    );
    assert_eq!(
        IntentHeuristics::classify("Why not?", true),
        Some(QuestionTrigger::FollowUp)
    );
    assert_eq!(
        IntentHeuristics::classify("Explain retries", false),
        Some(QuestionTrigger::Imperative)
    );
    assert_eq!(
        IntentHeuristics::classify("StateFlow versus SharedFlow", false),
        Some(QuestionTrigger::Imperative)
    );
}

#[test]
fn question_across_segments_and_followup_referents() {
    let mut engine = ConversationEngine::default();
    let epoch = SessionEpoch::new(1);
    engine.begin(SessionId::new(), epoch, false);
    let first = timed_segment("What is the difference", 1, 1.0, 1.5);
    engine.apply(TranscriptEvent::Upsert(first), epoch, 1.5);
    let second = timed_segment("between StateFlow and SharedFlow?", 2, 1.6, 2.0);
    let unready = engine.apply(TranscriptEvent::Upsert(second), epoch, 2.1);
    assert!(unready.new_question.is_none());
    let tick = engine.tick(2.4, Some(epoch));
    let question = tick.new_question.expect("question");
    assert!(question.text.contains("StateFlow and SharedFlow"));
    assert!(engine.tick(2.5, None).new_question.is_none());
    let update = engine.apply(
        TranscriptEvent::Upsert(timed_segment(
            "And what about replay for new subscribers?",
            3,
            5.0,
            6.0,
        )),
        epoch,
        6.4,
    );
    let followup = update.new_question.expect("followup");
    assert_eq!(followup.related_prior_question, Some(question.id));
    let ctx = engine
        .context(followup, &ContextConfiguration::default())
        .unwrap();
    assert!(ctx.user_context.contains("StateFlow and SharedFlow"));
    assert!(ctx.user_context.contains("replay for new subscribers"));
}

#[test]
fn chained_followups_preserve_original_subject_and_new_constraint() {
    let mut engine = ConversationEngine::default();
    let epoch = SessionEpoch::new(1);
    engine.begin(SessionId::new(), epoch, false);
    let texts = [
        "How would you implement retries?",
        "Now assume the process dies.",
        "Would your previous approach still preserve ordering?",
    ];
    let mut question = None;
    for (index, text) in texts.iter().enumerate() {
        let start = (index * 4 + 1) as f64;
        question = engine
            .apply(
                TranscriptEvent::Upsert(timed_segment(
                    text,
                    (index + 1) as u64,
                    start,
                    start + 1.0,
                )),
                epoch,
                start + 1.4,
            )
            .new_question;
    }
    let final_q = question.expect("final question");
    let ctx = engine
        .context(final_q, &ContextConfiguration::default())
        .unwrap();
    assert!(ctx.user_context.contains("implement retries"));
    assert!(ctx.user_context.contains("process dies"));
    assert!(ctx.user_context.contains("preserve ordering"));
}

#[test]
fn late_negation_supersedes_but_punctuation_does_not() {
    let mut engine = ConversationEngine::default();
    let epoch = SessionEpoch::new(1);
    engine.begin(SessionId::new(), epoch, false);
    let id = SegmentId::new();
    let original = engine.apply(
        TranscriptEvent::Upsert(TranscriptSegment {
            id,
            ..segment("Should we retry failed requests")
        }),
        epoch,
        3.0,
    );
    let a = original.new_question.expect("a");
    let cosmetic = engine.apply(
        TranscriptEvent::Revise(TranscriptSegment {
            id,
            revision: 2,
            ..segment("Should we retry failed requests?")
        }),
        epoch,
        3.0,
    );
    assert!(cosmetic.new_question.is_none());
    let material = engine.apply(
        TranscriptEvent::Revise(TranscriptSegment {
            id,
            revision: 3,
            ..segment("Should we not retry failed requests?")
        }),
        epoch,
        3.0,
    );
    let b = material.new_question.expect("b");
    assert_eq!(a.id, b.id);
    assert_eq!(b.revision, a.revision + 1);
    assert!(material.invalidated_question_ids.contains(&a.id));
}

#[test]
fn local_overlap_does_not_trigger_automatic_generation() {
    let mut engine = ConversationEngine::default();
    let epoch = SessionEpoch::new(1);
    engine.begin(SessionId::new(), epoch, false);
    engine.apply(
        TranscriptEvent::Upsert(timed_segment("How would retries work", 1, 1.0, 3.0)),
        epoch,
        2.0,
    );
    let local = engine.apply(
        TranscriptEvent::Upsert(TranscriptSegment {
            source: AudioSource::LocalUser,
            ..timed_segment("Can you hear me clearly", 1, 2.0, 4.0)
        }),
        epoch,
        4.4,
    );
    assert_eq!(
        local.new_question.as_ref().and_then(|q| q.source),
        Some(AudioSource::SystemAudio)
    );
    assert_eq!(local.turns.len(), 2);
    assert!(engine.tick(5.0, None).new_question.is_none());
}

#[test]
fn correction_rebuilds_followup_antecedent_and_does_not_replay_older_unrelated_question() {
    let mut engine = ConversationEngine::default();
    let epoch = SessionEpoch::new(1);
    engine.begin(SessionId::new(), epoch, false);
    let first = segment("Should we retry failed requests?");
    engine.apply(TranscriptEvent::Upsert(first.clone()), epoch, 3.0);
    let followup = engine.apply(
        TranscriptEvent::Upsert(timed_segment("Would that preserve ordering?", 2, 5.0, 6.0)),
        epoch,
        7.0,
    );
    let old = followup.new_question.expect("old");
    let corrected = engine.apply(
        TranscriptEvent::Revise(TranscriptSegment {
            id: first.id,
            revision: 2,
            ..segment("Should we not retry failed requests?")
        }),
        epoch,
        8.0,
    );
    let new_q = corrected.new_question.expect("new");
    assert_eq!(new_q.id, old.id);
    assert!(new_q.revision > old.revision);
    assert!(new_q
        .antecedent
        .as_deref()
        .unwrap_or("")
        .contains("not retry"));
    assert!(corrected.invalidated_question_ids.contains(&old.id));
    engine.apply(
        TranscriptEvent::Upsert(timed_segment(
            "What is the difference between StateFlow and SharedFlow?",
            3,
            10.0,
            11.0,
        )),
        epoch,
        12.0,
    );
    let unrelated = engine.apply(
        TranscriptEvent::Revise(TranscriptSegment {
            id: first.id,
            revision: 3,
            ..segment("Should we retry only network errors?")
        }),
        epoch,
        13.0,
    );
    assert!(unrelated.new_question.is_none());
}

#[test]
fn gap_over_question_invalidates_automatic_intent_and_retains_manual_context() {
    let mut engine = ConversationEngine::default();
    let epoch = SessionEpoch::new(1);
    engine.begin(SessionId::new(), epoch, false);
    let update = engine.apply(
        TranscriptEvent::Upsert(timed_segment(
            "Should we delete the failed request?",
            1,
            1.0,
            3.0,
        )),
        epoch,
        4.0,
    );
    let question = update.new_question.expect("q");
    let gap = AudioDiscontinuity {
        source: AudioSource::SystemAudio,
        stream_epoch: SourceEpoch::default(),
        start_time: 1.7,
        end_time: 2.0,
        cause: DiscontinuityCause::Overflow,
        lost_duration: None,
    };
    let invalidated = engine.apply(TranscriptEvent::Gap(gap), epoch, 4.0);
    assert!(invalidated.invalidated_question_ids.contains(&question.id));
    assert!(invalidated.new_question.is_none());
    let ctx = engine
        .context(
            QuestionState::manual("Clarify the interrupted question"),
            &ContextConfiguration::default(),
        )
        .unwrap();
    assert!(ctx.user_context.contains("Audio gaps"));
}

#[test]
fn retracting_antecedent_purges_it_from_followup_context() {
    let mut engine = ConversationEngine::default();
    let epoch = SessionEpoch::new(1);
    engine.begin(SessionId::new(), epoch, false);
    let first = segment("How would you implement retries?");
    engine.apply(TranscriptEvent::Upsert(first.clone()), epoch, 3.0);
    let second = engine.apply(
        TranscriptEvent::Upsert(timed_segment("Would that preserve ordering?", 2, 5.0, 6.0)),
        epoch,
        7.0,
    );
    let prior_followup = second.new_question.expect("prior");
    let removed = engine.apply(
        TranscriptEvent::Retract {
            id: first.id,
            source: first.source,
            stream_epoch: first.stream_epoch,
            revision: 2,
            sequence: None,
        },
        epoch,
        8.0,
    );
    assert!(removed
        .invalidated_question_ids
        .contains(&prior_followup.id));
    assert!(
        removed
            .new_question
            .as_ref()
            .map(|q| q.revision)
            .unwrap_or(0)
            > prior_followup.revision
    );
    let ctx = engine
        .context(
            QuestionState::manual("What conversation remains?"),
            &ContextConfiguration::default(),
        )
        .unwrap();
    assert!(!ctx.user_context.contains("implement retries"));
}

#[test]
fn question_at_end_of_recognized_meeting_turn_triggers_with_its_context() {
    let text = "The team is planning a demo for Friday, the API is ready, but the login screen still needs testing, what should we test before the demo?";
    assert_eq!(
        IntentHeuristics::classify(text, false),
        Some(QuestionTrigger::Interrogative)
    );
    assert_eq!(
        IntentHeuristics::classify("The API is ready. Can we test the login screen?", false),
        Some(QuestionTrigger::Interrogative)
    );
    assert_eq!(
        IntentHeuristics::classify("The team discussed what to test before the demo.", false),
        None
    );
    assert_eq!(
        IntentHeuristics::classify("The API is ready, the login screen needs testing.", false),
        None
    );
    let mut engine = ConversationEngine::default();
    let epoch = SessionEpoch::new(1);
    engine.begin(SessionId::new(), epoch, false);
    let update = engine.apply(
        TranscriptEvent::Upsert(timed_segment(text, 1, 0.0, 8.0)),
        epoch,
        8.5,
    );
    assert_eq!(
        update.new_question.as_ref().map(|q| q.text.as_str()),
        Some(text)
    );
    assert!(engine.tick(9.0, None).new_question.is_none());
}

#[test]
fn technical_operator_correction_is_material() {
    assert_ne!(
        IntentHeuristics::material_text("Why use x != nil?"),
        IntentHeuristics::material_text("Why use x == nil?")
    );
    assert_ne!(
        IntentHeuristics::material_text("What is foo.bar?"),
        IntentHeuristics::material_text("What is foobar?")
    );
    assert_eq!(
        IntentHeuristics::material_text("Explain StateFlow!"),
        IntentHeuristics::material_text("explain StateFlow?")
    );
}

#[test]
fn correcting_a_question_to_a_statement_retires_dependent_follow_ups() {
    let mut engine = ConversationEngine::default();
    let epoch = SessionEpoch::new(1);
    engine.begin(SessionId::new(), epoch, false);
    let opening = segment("Should we cancel the release?");
    engine.apply(TranscriptEvent::Insert(opening.clone()), epoch, 3.0);
    let dependent = engine
        .apply(
            TranscriptEvent::Insert(timed_segment("Why?", 2, 4.0, 5.0)),
            epoch,
            6.0,
        )
        .new_question
        .unwrap();
    assert_eq!(dependent.antecedent.as_deref(), Some(opening.text.as_str()));
    let corrected = engine.apply(
        TranscriptEvent::Revise(TranscriptSegment {
            text: "The release is scheduled.".into(),
            revision: 2,
            ..opening
        }),
        epoch,
        7.0,
    );
    assert!(corrected.invalidated_question_ids.contains(&dependent.id));
    assert!(corrected.new_question.is_none());
    assert!(engine.recent_questions().is_empty());
}

#[test]
fn retracting_an_older_turn_reaches_follow_ups_after_question_history_rolls_over() {
    let turns = TurnBuilder::build_default(
        &[
            segment("Should we cancel the release?"),
            timed_segment("Why?", 2, 4.0, 5.0),
            timed_segment("What next?", 3, 7.0, 8.0),
        ],
        9.0,
    );
    let mut detector = QuestionDetector::new(1, 1_024);
    let last = detector.evaluate(&turns).0.unwrap();
    assert_eq!(detector.questions().len(), 1);
    let removed = detector.retract_turns(&[turns[0].id].into());
    assert!(removed.contains(&last.id));
    assert!(detector.questions().is_empty());
}

#[test]
fn follow_up_never_carries_an_answer_to_a_superseded_question() {
    let mut engine = ConversationEngine::default();
    let epoch = SessionEpoch::new(1);
    engine.begin(SessionId::new(), epoch, false);
    let opening = segment("Should we cancel the release?");
    let first = engine
        .apply(TranscriptEvent::Insert(opening.clone()), epoch, 3.0)
        .new_question
        .unwrap();
    engine.record_suggestion(first, "Obsolete cancel advice", epoch);
    engine.apply(
        TranscriptEvent::Revise(TranscriptSegment {
            text: "Should we delay the release?".into(),
            revision: 2,
            ..opening
        }),
        epoch,
        4.0,
    );
    let next = engine
        .apply(
            TranscriptEvent::Insert(timed_segment("Why?", 2, 5.0, 6.0)),
            epoch,
            7.0,
        )
        .new_question
        .unwrap();
    let snapshot = engine
        .context(next, &ContextConfiguration::default())
        .unwrap();
    assert!(snapshot.user_context.contains("delay the release"));
    assert!(!snapshot.user_context.contains("cancel"));
}

#[test]
fn follow_up_prefixes_end_on_word_boundaries() {
    assert_eq!(
        IntentHeuristics::classify("And whatever happens, the deadline stays.", true),
        None
    );
    assert_eq!(
        IntentHeuristics::classify("Now assume the deadline stays.", true),
        Some(QuestionTrigger::FollowUp)
    );
    assert_eq!(
        IntentHeuristics::classify("Please please explain retries", false),
        Some(QuestionTrigger::Imperative)
    );
}

#[test]
fn retracting_a_nonleading_segment_removes_the_whole_question() {
    let segments = [
        segment("How would we"),
        timed_segment("preserve ordering?", 2, 2.1, 3.0),
    ];
    let turns = TurnBuilder::build_default(&segments, 4.0);
    assert_eq!(turns.len(), 1);
    let mut detector = QuestionDetector::default();
    let question = detector.evaluate(&turns).0.unwrap();
    let removed = detector.retract_segments(&[segments[1].id].into());
    assert!(removed.contains(&question.id));
    assert!(detector.questions().is_empty());
}

#[test]
fn a_late_retraction_purges_evicted_history_and_its_follow_ups() {
    let mut engine = ConversationEngine::new(TranscriptLimits::new(600.0, 1, 1_024, 1));
    let epoch = SessionEpoch::new(1);
    engine.begin(SessionId::new(), epoch, false);
    let opening = segment("Should we cancel the release?");
    let question = engine
        .apply(TranscriptEvent::Insert(opening.clone()), epoch, 3.0)
        .new_question
        .unwrap();
    let follow_up = engine
        .apply(
            TranscriptEvent::Insert(timed_segment("Why?", 2, 4.0, 5.0)),
            epoch,
            6.0,
        )
        .new_question
        .unwrap();
    assert_eq!(follow_up.related_prior_question, Some(question.id));
    assert_eq!(engine.current_update().segments.len(), 1);

    let update = engine.apply(
        TranscriptEvent::Retract {
            id: opening.id,
            source: opening.source,
            stream_epoch: opening.stream_epoch,
            sequence: Some(opening.sequence),
            revision: 2,
        },
        epoch,
        7.0,
    );
    assert_eq!(update.result, ReconciliationResult::Accepted);
    assert!(update.invalidated_question_ids.contains(&follow_up.id));
    assert!(engine.recent_questions().is_empty());
}

#[test]
fn an_oversized_subject_is_not_copied_into_every_follow_up() {
    let mut engine = ConversationEngine::default();
    let epoch = SessionEpoch::new(1);
    engine.begin(SessionId::new(), epoch, false);
    let text = format!("How would we handle {}?", "large inputs ".repeat(400));
    let original = engine
        .apply(TranscriptEvent::Insert(segment(&text)), epoch, 3.0)
        .new_question
        .unwrap();
    let error = engine
        .context(original, &ContextConfiguration::default())
        .unwrap_err();
    assert_eq!(error.diagnostic_code, "question_budget_exceeded");
    for index in 2..=6 {
        let start = index as f64 * 3.0;
        let follow_up = timed_segment("Why?", index, start, start + 1.0);
        let update = engine.apply(TranscriptEvent::Insert(follow_up), epoch, start + 2.0);
        assert!(update.new_question.is_none());
    }
    assert_eq!(engine.recent_questions().len(), 1);
    let next = timed_segment("How should we test this?", 7, 21.0, 22.0);
    assert!(engine
        .apply(TranscriptEvent::Insert(next), epoch, 23.0)
        .new_question
        .is_some());
}
