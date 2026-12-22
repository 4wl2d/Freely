use crate::*;

#[tokio::test]
async fn withdrawing_a_queued_question_clears_the_waiting_state() {
    let (provider, mut requests) = ControlledProvider::new();
    let cleanup = Gate::new();
    *provider.hold_cleanup.lock() = Some(cleanup.clone());
    let (coordinator, slices, _) = generation_fixture(provider, Arc::new(MockScreen::default()));
    coordinator.request(QuestionState::manual("Earlier"), true, false, false);
    let (_, _events) = next_request(&mut requests).await;
    let question = QuestionState::manual("Withdrawn");
    let id = question.id;
    coordinator.request(question, true, false, false);
    cleanup.wait_until_entered().await;
    assert!(coordinator.has_pending_intent());
    coordinator.question_invalidated(id);
    cleanup.open();
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert!(!coordinator.has_pending_intent());
    assert!(requests.try_recv().is_err());
    assert_eq!(slices.answer.borrow().diagnostics.status, "Cancelled");
    coordinator.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn supersession_keeps_latest_manual_intent_and_waits_for_provider_cleanup() {
    let (provider, mut requests) = ControlledProvider::new();
    let cleanup = Gate::new();
    *provider.hold_cleanup.lock() = Some(Arc::clone(&cleanup));
    let (coordinator, slices, _) = generation_fixture(provider, Arc::new(MockScreen::default()));
    coordinator.request(QuestionState::manual("First request"), true, false, false);
    let (_, first_events) = next_request(&mut requests).await;
    coordinator.request(QuestionState::manual("Middle request"), true, false, false);
    cleanup.wait_until_entered().await;

    coordinator.request(
        QuestionState::manual("Latest manual request"),
        true,
        false,
        true,
    );
    coordinator.request(
        QuestionState::manual("Automatic queue update"),
        false,
        false,
        false,
    );
    assert!(requests.try_recv().is_err());
    assert!(first_events
        .send(Ok(LlmEvent::TextDelta("retired output".into())))
        .await
        .is_err());
    assert_eq!(coordinator.owned_task_count(), 1);
    cleanup.open();

    let (latest, events) = next_request(&mut requests).await;
    assert!(latest.selected_context.contains("Latest manual request"));
    assert!(latest.detailed);
    events
        .send(Ok(LlmEvent::TextDelta("Current answer".into())))
        .await
        .unwrap();
    let usage = LlmUsage {
        input_tokens: Some(12),
        ..LlmUsage::default()
    };
    events.send(Ok(LlmEvent::Usage(usage))).await.unwrap();
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| coordinator.owned_task_count() == 0).await;
    let slice = slices.answer.borrow().clone();
    let answer = slice.presentation.displayed().unwrap();
    assert_eq!(answer.text, "Current answer");
    assert_eq!(answer.usage, None);
    assert_eq!(slice.diagnostics.usage, Some(usage));
    assert!(requests.try_recv().is_err());
    coordinator.stop().await;
}

#[tokio::test]
async fn manual_stream_finishes_before_latest_automatic_question() {
    let (provider, mut requests) = ControlledProvider::new();
    let (coordinator, slices, _) = generation_fixture(provider, Arc::new(MockScreen::default()));
    coordinator.request(QuestionState::manual("Manual question"), true, false, false);
    let (_, manual) = next_request(&mut requests).await;
    assert!(!slices.answer.borrow().controls.automatic);
    coordinator.request(
        QuestionState::manual("Older automatic question"),
        false,
        false,
        false,
    );
    coordinator.request(
        QuestionState::manual("Latest automatic question"),
        false,
        false,
        false,
    );
    assert!(coordinator.has_pending_intent());
    assert!(!manual.is_closed());
    assert!(requests.try_recv().is_err());
    manual.send(Ok(LlmEvent::Completed)).await.unwrap();
    let (request, automatic) = next_request(&mut requests).await;
    assert!(request
        .selected_context
        .contains("Latest automatic question"));
    assert!(slices.answer.borrow().controls.automatic);
    automatic.send(Ok(LlmEvent::Completed)).await.unwrap();
    coordinator.stop().await;
}

#[tokio::test]
async fn obsolete_stop_disappears_while_the_next_request_waits_for_cleanup() {
    let (provider, mut requests) = ControlledProvider::new();
    let cleanup = Gate::new();
    *provider.hold_cleanup.lock() = Some(cleanup.clone());
    let (coordinator, slices, _) = generation_fixture(provider, Arc::new(MockScreen::default()));
    coordinator.request(QuestionState::manual("First"), true, false, false);
    let (first, _events) = next_request(&mut requests).await;
    let first_id = GenerationId::from_uuid(first.diagnostic_request_id);
    assert_eq!(slices.answer.borrow().controls.stop, Some(first_id));

    coordinator.request(QuestionState::manual("Next"), true, false, false);
    cleanup.wait_until_entered().await;
    assert!(coordinator.has_pending_intent());
    assert_eq!(slices.answer.borrow().controls.stop, None);
    assert_eq!(
        slices
            .answer
            .borrow()
            .presentation
            .displayed()
            .unwrap()
            .lifecycle,
        AnswerLifecycle::Cancelled,
    );
    cleanup.open();
    let (next, _events) = next_request(&mut requests).await;
    assert_eq!(
        slices.answer.borrow().controls.stop,
        Some(GenerationId::from_uuid(next.diagnostic_request_id))
    );
    coordinator.stop().await;
}
