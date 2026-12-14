use freely_core::*;

#[test]
fn newer_generation_wins_at_final_mutation_boundary() {
    let a = QuestionState::manual("How does A work?");
    let b = QuestionState::manual("How does B work?");
    let mut fence = GenerationFence::new();
    let mut presentation = AnswerPresentation::default();
    let first = fence.begin(SessionEpoch::new(1), &a);
    presentation.begin(first, a);
    assert!(presentation.append("First", first));
    let second = fence.begin(SessionEpoch::new(1), &b);
    presentation.begin(second, b.clone());
    assert!(!fence.accepts(first));
    assert!(!presentation.append(" late stale text", first));
    assert!(!presentation.finish(first, AnswerLifecycle::Completed, None, None));
    assert!(presentation.append("Second", second));
    assert_eq!(presentation.displayed().unwrap().text, "Second");
    let wrong_rev = GenerationIdentity {
        session_epoch: second.session_epoch,
        generation_id: second.generation_id,
        question_id: b.id,
        question_revision: b.revision + 1,
    };
    assert!(!presentation.append(" wrong revision", wrong_rev));
    presentation.invalidate();
    fence.invalidate();
    assert!(!presentation.append(" after stop", second));
    assert_eq!(
        presentation.displayed().unwrap().lifecycle,
        AnswerLifecycle::Cancelled
    );
}

#[test]
fn pinning_freezes_one_answer_and_retains_only_newest_replacement() {
    let mut view = AnswerPresentation::default();
    let mut fence = GenerationFence::new();
    let a = QuestionState::manual("What about A?");
    let b = QuestionState::manual("What about B?");
    let c = QuestionState::manual("What about C?");
    let ia = fence.begin(SessionEpoch::new(1), &a);
    view.begin(ia, a);
    view.append("A", ia);
    view.pin();
    let ib = fence.begin(SessionEpoch::new(1), &b);
    view.begin(ib, b);
    view.append("B", ib);
    let ic = fence.begin(SessionEpoch::new(1), &c);
    view.begin(ic, c);
    view.append("C", ic);
    assert_eq!(view.displayed().unwrap().text, "A");
    assert_eq!(view.latest_replacement().unwrap().text, "C");
    assert!(view.new_answer_available());
    assert!(!view.append("late B", ib));
    view.unpin();
    assert_eq!(view.displayed().unwrap().text, "C");
    assert!(!view.new_answer_available());
}

#[test]
fn interrupted_stream_preserves_partial_text_and_bounds_output() {
    let mut view = AnswerPresentation::new(128);
    let question = QuestionState::manual("Explain retry behavior");
    let id = GenerationIdentity::new(SessionEpoch::new(1), question.id, 1);
    view.begin(id, question.clone());
    view.append("Useful partial answer", id);
    assert!(view.finish(id, AnswerLifecycle::Interrupted, None, None));
    assert!(!view.append("illegal late output", id));
    assert_eq!(view.displayed().unwrap().text, "Useful partial answer");
    let other = GenerationIdentity::new(SessionEpoch::new(1), question.id, 1);
    view.begin(other, question);
    assert!(!view.append(&"a".repeat(129), other));
    assert_eq!(
        view.displayed().unwrap().lifecycle,
        AnswerLifecycle::Interrupted
    );
    assert_eq!(
        view.displayed().unwrap().error.as_ref().unwrap().category,
        AppErrorCategory::Capacity
    );
}

#[test]
fn speculation_is_off_by_default_and_invalidates_changed_prefix() {
    let question = QuestionState::manual("How should retries work");
    let mut gate = SpeculationGate::new(false);
    assert!(gate.begin(&question, SessionEpoch::new(1), true).is_none());
    gate.enabled = true;
    assert!(gate.begin(&question, SessionEpoch::new(1), false).is_none());
    assert!(gate.begin(&question, SessionEpoch::new(1), true).is_some());
    assert!(gate.begin(&question, SessionEpoch::new(1), true).is_none());
    let mut revised = question.clone();
    revised.revision = 2;
    revised.text = "How should retries not work".into();
    assert!(!gate.update(&revised, SessionEpoch::new(1)));
    assert!(gate.identity().is_none());
}

#[test]
fn pin_during_streaming_actually_freezes_displayed_text() {
    let mut view = AnswerPresentation::default();
    let question = QuestionState::manual("What is durable ordering?");
    let id = GenerationIdentity::new(SessionEpoch::new(1), question.id, 1);
    view.begin(id, question);
    view.append("Durable", id);
    view.pin();
    assert!(!view.new_answer_available());
    view.append(" ordering", id);
    assert_eq!(view.displayed().unwrap().text, "Durable");
    assert_eq!(view.latest_replacement().unwrap().text, "Durable ordering");
    view.unpin();
    assert_eq!(view.displayed().unwrap().text, "Durable ordering");
}

#[test]
fn repeated_freeze_does_not_reset_a_buffered_completion() {
    let mut view = AnswerPresentation::default();
    let question = QuestionState::manual("Which version?");
    let id = GenerationIdentity::new(SessionEpoch::new(1), question.id, question.revision);
    view.begin(id, question);
    assert!(view.append("Use", id));
    view.pin();
    assert!(view.append(" version two", id));
    assert!(view.finish(id, AnswerLifecycle::Completed, None, None));
    view.pin();
    view.unpin();
    let visible = view.displayed().unwrap();
    assert_eq!(visible.text, "Use version two");
    assert_eq!(visible.lifecycle, AnswerLifecycle::Completed);
}

#[test]
fn disabling_speculation_invalidates_an_in_flight_prefix() {
    let mut gate = SpeculationGate::new(true);
    let question = QuestionState::manual("How do we deploy?");
    let epoch = SessionEpoch::new(1);
    assert!(gate.begin(&question, epoch, true).is_some());
    gate.enabled = false;
    assert!(!gate.update(&question, epoch));
    assert!(gate.identity().is_none());
    assert!(gate.active_prefix().is_none());
}
