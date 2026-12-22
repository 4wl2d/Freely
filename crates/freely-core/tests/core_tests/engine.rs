use super::{segment, timed_segment};
use freely_core::*;

#[test]
fn speculative_watch_is_bounded_and_promotes_only_its_current_identity() {
    let mut engine = ConversationEngine::default();
    let epoch = SessionEpoch::new(1);
    engine.begin(SessionId::new(), epoch, false);
    let config = ContextConfiguration::default();
    let question = QuestionState::manual("What changed?");
    let (_, visible) = engine
        .context_for_generation(question.clone(), &config)
        .unwrap();
    let (_, older) = engine
        .context_for_speculation(question.clone(), &config)
        .unwrap();
    let (_, pending) = engine
        .context_for_speculation(question.clone(), &config)
        .unwrap();
    assert!(!engine.generation_context_is_current(older));
    assert!(!engine.confirm_speculative_context(older));
    engine.discard_speculative_context(older);
    assert!(engine.generation_context_is_current(visible));
    assert!(engine.generation_context_is_current(pending));
    assert!(engine.confirm_speculative_context(pending));
    assert!(!engine.generation_context_is_current(visible));
    assert!(engine.generation_context_is_current(pending));
    assert!(!engine.confirm_speculative_context(pending));

    let (_, discarded) = engine
        .context_for_speculation(question.clone(), &config)
        .unwrap();
    engine.discard_speculative_context(discarded);
    assert!(!engine.generation_context_is_current(discarded));
    assert!(engine.generation_context_is_current(pending));
    let (_, next) = engine
        .context_for_speculation(question.clone(), &config)
        .unwrap();
    let (_, replacement) = engine.context_for_generation(question, &config).unwrap();
    assert!(!engine.generation_context_is_current(next));
    assert!(!engine.generation_context_is_current(pending));
    assert!(engine.generation_context_is_current(replacement));
}

#[test]
fn correction_invalidates_each_watch_that_selected_the_evidence() {
    for shared in [false, true] {
        let mut engine = ConversationEngine::default();
        let epoch = SessionEpoch::new(1);
        engine.begin(SessionId::new(), epoch, false);
        let config = ContextConfiguration::default();
        let question = QuestionState::manual("What is the deadline?");
        let mut fact = segment("The deadline is Wednesday.");
        if shared {
            engine.apply(TranscriptEvent::Insert(fact.clone()), epoch, 3.0);
        }
        let (_, visible) = engine
            .context_for_generation(question.clone(), &config)
            .unwrap();
        if !shared {
            engine.apply(TranscriptEvent::Insert(fact.clone()), epoch, 3.0);
        }
        let (_, pending) = engine.context_for_speculation(question, &config).unwrap();
        fact.revision += 1;
        fact.text = "The deadline is Friday.".into();
        let corrected = engine.apply(TranscriptEvent::Revise(fact), epoch, 4.0);
        assert_eq!(corrected.invalidated_context_id, shared.then_some(visible));
        assert_eq!(corrected.invalidated_speculative_context_id, Some(pending));
        assert_eq!(engine.generation_context_is_current(visible), !shared);
        assert!(!engine.generation_context_is_current(pending));
        assert!(!engine.confirm_speculative_context(pending));
    }
}

#[test]
fn stop_restart_rejects_old_callbacks_and_ticks() {
    let mut engine = ConversationEngine::default();
    engine.begin(SessionId::new(), SessionEpoch::new(1), false);
    engine.stop(SessionEpoch::new(2));
    engine.begin(SessionId::new(), SessionEpoch::new(3), false);
    engine.stop(SessionEpoch::new(2));
    engine.begin(SessionId::new(), SessionEpoch::new(1), false);
    let stale = engine.apply(
        TranscriptEvent::Upsert(segment("How would the old session work")),
        SessionEpoch::new(1),
        4.0,
    );
    assert_eq!(stale.result, ReconciliationResult::WrongEpoch);
    assert!(stale.segments.is_empty());
    assert_eq!(
        engine.tick(500.0, Some(SessionEpoch::new(1))).result,
        ReconciliationResult::WrongEpoch
    );
    assert_eq!(
        engine.tick(500.0, Some(SessionEpoch::new(3))).result,
        ReconciliationResult::Accepted
    );
}

#[test]
fn repeated_long_session_compaction_stays_bounded_without_retriggering_history() {
    let mut engine = ConversationEngine::new(TranscriptLimits::new(40.0, 12, 2_048, 128));
    let epoch = SessionEpoch::new(1);
    engine.begin(SessionId::new(), epoch, false);
    for index in 1..=600u64 {
        let start = (index * 4) as f64;
        let update = engine.apply(
            TranscriptEvent::Upsert(timed_segment(
                &format!("Explain retry strategy number {index}"),
                index,
                start,
                start + 1.0,
            )),
            epoch,
            start + 1.4,
        );
        assert!(update.segments.len() <= 12);
        assert_eq!(
            update.new_question.as_ref().map(|q| q.text.as_str()),
            Some(format!("Explain retry strategy number {index}").as_str())
        );
        assert!(engine.tick(start + 1.5, None).new_question.is_none());
    }
    let update = engine.current_update();
    assert!(update.context_limited);
    assert!(engine.recent_questions().len() <= 20);
    let summary = engine.rolling_summary().expect("summary");
    assert!(summary.is_extractive_fallback);
    assert!(summary.facts.len() <= 1_700);
    assert!(!summary.uncertainties.is_empty());
}

#[test]
fn selected_partial_survives_confirmation_but_not_retraction_or_material_revision() {
    for change in ["extend", "confirm", "retract", "correct"] {
        let epoch = SessionEpoch::new(1);
        let mut engine = ConversationEngine::default();
        engine.begin(SessionId::new(), epoch, false);
        let mut partial = segment("The deadline is Wednesday");
        partial.finality = TranscriptFinality::Partial;
        engine.apply(TranscriptEvent::Insert(partial.clone()), epoch, 2.0);
        let (context, id) = engine
            .context_for_generation(
                QuestionState::manual("What is the deadline?"),
                &ContextConfiguration::default(),
            )
            .unwrap();
        assert!(context.user_context.contains("Wednesday"));
        partial.revision += 1;
        let event = match change {
            "extend" => {
                partial.text.push_str(" at noon");
                TranscriptEvent::Update(partial)
            }
            "confirm" => {
                partial.finality = TranscriptFinality::Final;
                partial.text.push('.');
                TranscriptEvent::Finalize(partial)
            }
            "correct" => {
                partial.text = "The deadline is Thursday".into();
                TranscriptEvent::Update(partial)
            }
            _ => TranscriptEvent::Retract {
                id: partial.id,
                source: partial.source,
                stream_epoch: partial.stream_epoch,
                sequence: Some(partial.sequence),
                revision: partial.revision,
            },
        };
        let update = engine.apply(event, epoch, 2.3);
        let current = matches!(change, "extend" | "confirm");
        assert_eq!(update.invalidated_context_id, (!current).then_some(id));
        assert_eq!(engine.generation_context_is_current(id), current);
    }
}

#[test]
fn two_source_replay_through_context_and_observable_answer() {
    let mut engine = ConversationEngine::default();
    let epoch = SessionEpoch::new(1);
    engine.begin(SessionId::new(), epoch, false);
    engine.apply(
        TranscriptEvent::Upsert(TranscriptSegment {
            source: AudioSource::LocalUser,
            ..segment("We need crash-safe delivery")
        }),
        epoch,
        2.4,
    );
    engine.apply(
        TranscriptEvent::Upsert(TranscriptSegment {
            finality: TranscriptFinality::Partial,
            ..timed_segment("How would you implement", 1, 3.0, 3.5)
        }),
        epoch,
        3.5,
    );
    let final_id = SegmentId::new();
    engine.apply(
        TranscriptEvent::Upsert(TranscriptSegment {
            id: final_id,
            ..timed_segment("How would you implement", 2, 5.0, 5.5)
        }),
        epoch,
        5.5,
    );
    let update = engine.apply(
        TranscriptEvent::Upsert(timed_segment(
            "retries while preserving ordering",
            3,
            5.6,
            6.0,
        )),
        epoch,
        6.4,
    );
    let question = update.new_question.expect("q");
    let ctx = engine
        .context(question.clone(), &ContextConfiguration::default())
        .unwrap();
    assert!(ctx
        .provenance
        .iter()
        .any(|p| p.source == Some(AudioSource::LocalUser)));
    assert!(ctx
        .provenance
        .iter()
        .any(|p| p.source == Some(AudioSource::SystemAudio)));
    assert!(ctx.user_context.contains("crash-safe delivery"));
    assert!(ctx.estimated_tokens <= 16_000);
    let mut fence = GenerationFence::new();
    let mut view = AnswerPresentation::default();
    let identity = fence.begin(epoch, &question);
    view.begin(identity, question);
    for chunk in [
        "Persist the request ",
        "before sending it; ",
        "retry in sequence.",
    ] {
        assert!(fence.accepts(identity));
        assert!(view.append(chunk, identity));
    }
    view.finish(identity, AnswerLifecycle::Completed, None, None);
    assert_eq!(
        view.displayed().unwrap().text,
        "Persist the request before sending it; retry in sequence."
    );
    assert_eq!(
        view.displayed().unwrap().lifecycle,
        AnswerLifecycle::Completed
    );
    engine.stop(SessionEpoch::new(2));
    fence.invalidate();
    view.invalidate();
    assert!(!view.append("stale", identity));
}

#[test]
fn changing_a_number_in_selected_partial_speech_invalidates_the_answer() {
    let epoch = SessionEpoch::new(1);
    let mut engine = ConversationEngine::default();
    engine.begin(SessionId::new(), epoch, false);
    let partial = TranscriptSegment {
        finality: TranscriptFinality::Partial,
        ..segment("The limit is 20")
    };
    engine.apply(TranscriptEvent::Insert(partial.clone()), epoch, 2.0);
    let (_, id) = engine
        .context_for_generation(
            QuestionState::manual("What is the limit?"),
            &ContextConfiguration::default(),
        )
        .unwrap();
    let change = engine.apply(
        TranscriptEvent::Update(TranscriptSegment {
            text: "The limit is 200".into(),
            revision: 2,
            ..partial
        }),
        epoch,
        2.1,
    );
    assert_eq!(change.invalidated_context_id, Some(id));
    assert!(!engine.generation_context_is_current(id));
}

#[test]
fn rotating_the_gap_log_does_not_resurrect_an_interrupted_question() {
    let mut engine = ConversationEngine::new(TranscriptLimits::new(600.0, 10, 1_024, 1));
    let epoch = SessionEpoch::new(1);
    engine.begin(SessionId::new(), epoch, false);
    let initial = engine.apply(
        TranscriptEvent::Insert(segment("Should we delay the release?")),
        epoch,
        3.0,
    );
    assert!(initial.new_question.is_some());
    let gap = |start| {
        TranscriptEvent::Gap(AudioDiscontinuity {
            source: AudioSource::SystemAudio,
            stream_epoch: SourceEpoch::default(),
            start_time: start,
            end_time: start + 0.1,
            cause: DiscontinuityCause::Overflow,
            lost_duration: None,
        })
    };
    assert!(engine.apply(gap(1.5), epoch, 4.0).new_question.is_none());
    let rotated = engine.apply(gap(5.0), epoch, 6.0);
    assert_eq!(rotated.gaps.len(), 1);
    assert!(rotated.new_question.is_none());
    assert!(rotated.turns[0].has_audio_gap);
    assert!(rotated.context_limited);
    let fresh = engine.apply(
        TranscriptEvent::Insert(timed_segment("How do we test the fix?", 2, 7.0, 8.0)),
        epoch,
        9.0,
    );
    assert!(fresh.new_question.is_some());
}

#[test]
fn only_changes_to_selected_evidence_interrupt_generation() {
    let epoch = SessionEpoch::new(1);
    let mut engine = ConversationEngine::default();
    engine.begin(SessionId::new(), epoch, false);
    let fact = segment("Our database is SQLite.");
    let mut omitted = timed_segment(&"unrelated ".repeat(800), 2, 5.0, 6.0);
    engine.apply(TranscriptEvent::Insert(fact.clone()), epoch, 3.0);
    engine.apply(TranscriptEvent::Insert(omitted.clone()), epoch, 7.0);
    let config = ContextConfiguration::default();
    let (request, watch) = engine
        .context_for_generation(QuestionState::manual("Which database do we use?"), &config)
        .unwrap();
    assert!(request.user_context.contains("SQLite"));
    assert!(!request.user_context.contains("unrelated"));
    assert!(engine
        .context_for_generation(QuestionState::manual("x".repeat(2_000)), &config)
        .is_err());

    omitted.revision += 1;
    omitted.text.push_str("extra");
    for changed in [
        omitted,
        TranscriptSegment {
            text: "Our database is SQLITE!".into(),
            revision: 2,
            ..fact.clone()
        },
        TranscriptSegment {
            text: "Stale revision".into(),
            ..fact
        },
    ] {
        let update = engine.apply(TranscriptEvent::Revise(changed), epoch, 8.0);
        assert_eq!(update.invalidated_context_id, None);
        assert!(engine.generation_context_is_current(watch));
    }
}

#[test]
fn evicted_summary_evidence_remains_watched_until_corrected() {
    let epoch = SessionEpoch::new(1);
    let mut engine = ConversationEngine::new(TranscriptLimits::new(600.0, 1, 1_024, 4));
    engine.begin(SessionId::new(), epoch, false);
    let original = segment("The limit is ten.");
    engine.apply(TranscriptEvent::Insert(original.clone()), epoch, 3.0);
    let config = ContextConfiguration::default();
    let question = QuestionState::manual("What is the limit?");
    let (_, first) = engine
        .context_for_generation(question.clone(), &config)
        .unwrap();
    engine.apply(
        TranscriptEvent::Insert(timed_segment("A later topic", 2, 5.0, 6.0)),
        epoch,
        7.0,
    );
    assert!(engine.generation_context_is_current(first));
    let (snapshot, second) = engine.context_for_generation(question, &config).unwrap();
    assert!(!engine.generation_context_is_current(first));
    assert!(snapshot.user_context.contains("The limit is ten."));
    let corrected = engine.apply(
        TranscriptEvent::Revise(TranscriptSegment {
            text: "The limit is two.".into(),
            revision: 2,
            ..original
        }),
        epoch,
        8.0,
    );
    assert_eq!(corrected.result, ReconciliationResult::RetiredSegment);
    assert_eq!(corrected.invalidated_context_id, Some(second));
    assert!(!engine.generation_context_is_current(second));
    assert!(engine.rolling_summary().unwrap().facts.is_empty());
}

#[test]
fn a_context_that_allows_the_speaker_to_go_on_lapses_only_when_words_change() {
    for (first, last, current) in [
        (
            "The deadline is Wednesday",
            "The deadline is Wednesday, at noon.",
            true,
        ),
        (
            "The deadline is Wednesday",
            "The deadline is Thursday.",
            false,
        ),
        ("The limit is 20", "The limit is 200.", false),
        ("The limit is", "The limit was 20.", false),
    ] {
        let epoch = SessionEpoch::new(1);
        let mut engine = ConversationEngine::default();
        engine.begin(SessionId::new(), epoch, false);
        let partial = TranscriptSegment {
            finality: TranscriptFinality::Partial,
            ..segment(first)
        };
        engine.apply(TranscriptEvent::Insert(partial.clone()), epoch, 2.0);
        let question = QuestionState::manual("What is it?");
        let config = ContextConfiguration {
            live_speech: LiveSpeech::MayContinue,
            ..Default::default()
        };
        let (_, id) = engine
            .context_for_generation(question.clone(), &config)
            .unwrap();
        let (_, strict) = engine
            .context_for_speculation(question, &ContextConfiguration::default())
            .unwrap();
        let update = engine.apply(
            TranscriptEvent::Finalize(TranscriptSegment {
                text: last.into(),
                finality: TranscriptFinality::Final,
                revision: 2,
                ..partial
            }),
            epoch,
            2.3,
        );
        assert_eq!(update.invalidated_context_id, (!current).then_some(id));
        assert_eq!(engine.generation_context_is_current(id), current, "{last}");
        assert!(!engine.generation_context_is_current(strict), "{last}");
    }
}

#[test]
fn a_context_without_live_speech_keeps_the_finalized_start_of_a_turn() {
    let epoch = SessionEpoch::new(1);
    let mut engine = ConversationEngine::default();
    engine.begin(SessionId::new(), epoch, false);
    engine.apply(
        TranscriptEvent::Insert(segment("The launch is in May.")),
        epoch,
        2.0,
    );
    let live = TranscriptSegment {
        finality: TranscriptFinality::Partial,
        ..timed_segment("The budget may", 2, 2.2, 3.0)
    };
    let update = engine.apply(TranscriptEvent::Insert(live.clone()), epoch, 3.0);
    assert_eq!(update.turns.len(), 1, "one turn is still being spoken");
    let config = ContextConfiguration {
        live_speech: LiveSpeech::Omit,
        ..Default::default()
    };
    let (context, id) = engine
        .context_for_generation(QuestionState::manual("When is the launch?"), &config)
        .unwrap();
    assert!(context.user_context.contains("The launch is in May."));
    assert!(!context.user_context.contains("The budget may"));
    engine.apply(
        TranscriptEvent::Finalize(TranscriptSegment {
            text: "Their budget is forty.".into(),
            finality: TranscriptFinality::Final,
            revision: 2,
            ..live
        }),
        epoch,
        3.4,
    );
    assert!(engine.generation_context_is_current(id));
}

#[test]
fn a_detected_question_is_evidence_even_when_its_turn_does_not_fit() {
    let epoch = SessionEpoch::new(1);
    let mut engine = ConversationEngine::default();
    engine.begin(SessionId::new(), epoch, false);
    let asked = segment(&format!("What is {} budget?", "the quarterly ".repeat(80)));
    let question = engine
        .apply(TranscriptEvent::Insert(asked.clone()), epoch, 3.0)
        .new_question
        .expect("question");
    // Leave room for the question itself, but not for its whole turn as well.
    let mut silent = ConversationEngine::default();
    silent.begin(SessionId::new(), epoch, false);
    let alone = silent
        .context_for_generation(
            QuestionState::manual(question.text.clone()),
            &ContextConfiguration::default(),
        )
        .unwrap()
        .0;
    let config = ContextConfiguration {
        // The builder also reserves 500 for notices and separators.
        maximum_input_tokens: alone.estimated_tokens + 600,
        ..Default::default()
    };
    let (context, id) = engine.context_for_generation(question, &config).unwrap();
    assert!(context.provenance.iter().all(|p| p.segment_ids.is_empty()));
    engine.apply(
        TranscriptEvent::Revise(TranscriptSegment {
            text: "The budget is fine.".into(),
            revision: 2,
            ..asked
        }),
        epoch,
        4.0,
    );
    assert!(!engine.generation_context_is_current(id));
}

#[test]
fn a_pause_keeps_the_words_of_an_unfinished_sentence_and_a_failure_does_not() {
    for paused in [true, false] {
        let mut engine = ConversationEngine::default();
        let epoch = SessionEpoch::new(1);
        let source = AudioSource::SystemAudio;
        engine.begin(SessionId::new(), epoch, false);
        let asked = engine
            .apply(
                TranscriptEvent::Upsert(timed_segment("What is the plan?", 1, 1.0, 2.0)),
                epoch,
                3.0,
            )
            .new_question
            .expect("question");
        let live = TranscriptSegment {
            finality: TranscriptFinality::Partial,
            ..timed_segment("How should we release the new", 2, 2.5, 4.0)
        };
        engine.apply(TranscriptEvent::Upsert(live.clone()), epoch, 4.0);
        let config = ContextConfiguration {
            live_speech: LiveSpeech::MayContinue,
            ..Default::default()
        };
        let (_, deliberate) = engine
            .context_for_generation(QuestionState::manual("Help"), &config)
            .unwrap();
        let (_, unasked) = engine
            .context_for_speculation(QuestionState::manual("Help"), &config)
            .unwrap();

        let next = SourceEpoch::new(live.stream_epoch.raw_value() + 1);
        let update = if paused {
            engine.pause_source_epoch(next, source, epoch)
        } else {
            engine.set_source_epoch(next, source, epoch)
        };
        assert_eq!(update.segments.len(), if paused { 2 } else { 1 });
        assert!(update
            .segments
            .iter()
            .all(|segment| segment.finality == TranscriptFinality::Final));
        assert_eq!(engine.generation_context_is_current(deliberate), paused);
        assert!(!engine.generation_context_is_current(unasked));
        if paused {
            // Half a sentence is no question, however long the pause lasts,
            // and the one before it stays asked.
            assert!(update.invalidated_question_ids.is_empty());
            assert_eq!(engine.tick(60.0, Some(epoch)).new_question, None);
            assert_eq!(engine.recent_questions(), [asked]);
        }
        // The recognizer was retired, so its last word on the matter is late.
        let late = engine.apply(
            TranscriptEvent::Finalize(TranscriptSegment {
                text: "How should we release the new app?".into(),
                revision: live.revision + 5,
                finality: TranscriptFinality::Final,
                ..live
            }),
            epoch,
            61.0,
        );
        assert_eq!(late.result, ReconciliationResult::WrongEpoch);
    }
}
