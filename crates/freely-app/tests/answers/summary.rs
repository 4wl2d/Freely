use crate::*;

#[tokio::test]
async fn manual_only_route_never_opens_background_requests_and_still_compacts_locally() {
    let (provider, requests) = ControlledProvider::new();
    let (coordinator, _, conversation) = generation_with_options(
        provider,
        Arc::new(MockScreen::default()),
        AiPreferences {
            automatic_answers: false,
            experimental_speculation: true,
            ..AiPreferences::default()
        },
    );
    let epoch = SessionEpoch::new(1);
    seed_summary(&conversation);
    let mut partial = final_segment(
        AudioSource::SystemAudio,
        SourceEpoch::default(),
        5,
        "How should we preserve durable request ordering",
    );
    partial.finality = TranscriptFinality::Partial;
    let update = conversation
        .lock()
        .apply(TranscriptEvent::Insert(partial), epoch, 5.1);
    coordinator.observe_transcript(&update, 5.1);
    coordinator.observe_transcript(&update, 5.5);
    coordinator.compact_if_needed(310.0);
    eventually(|| coordinator.owned_task_count() == 0 || !requests.is_empty()).await;
    assert!(requests.is_empty());
    assert_eq!(coordinator.speculation_diagnostics().requests, 0);
    let fresh = final_segment(
        AudioSource::SystemAudio,
        SourceEpoch::default(),
        650,
        "Later in the meeting",
    );
    conversation
        .lock()
        .apply(TranscriptEvent::Insert(fresh), epoch, 651.0);
    assert!(conversation
        .lock()
        .rolling_summary()
        .is_some_and(|summary| summary.is_extractive_fallback));
    coordinator.stop().await;
}

#[tokio::test]
async fn withdrawn_transcript_never_opens_a_queued_background_summary_request() {
    let (provider, requests) = ControlledProvider::new();
    let (coordinator, _, conversation) =
        generation_fixture(provider, Arc::new(MockScreen::default()));
    seed_summary(&conversation);
    coordinator.compact_if_needed(310.0);
    // Revoke the selected statement before the spawned task first runs.
    {
        let mut engine = conversation.lock();
        let first = engine.current_update().segments[0].clone();
        engine.apply(
            TranscriptEvent::Retract {
                id: first.id,
                source: first.source,
                stream_epoch: first.stream_epoch,
                revision: first.revision + 1,
                sequence: Some(first.sequence),
            },
            SessionEpoch::new(1),
            311.0,
        );
    }
    eventually(|| coordinator.owned_task_count() == 0 || !requests.is_empty()).await;
    assert!(requests.is_empty());
    coordinator.stop().await;
}

#[tokio::test]
async fn foreground_cancels_background_summary_and_waits_for_same_provider_owner() {
    let (provider, mut requests) = ControlledProvider::new();
    let cleanup = Gate::new();
    *provider.hold_cleanup.lock() = Some(Arc::clone(&cleanup));
    let (coordinator, _, conversation) =
        generation_fixture(provider, Arc::new(MockScreen::default()));
    seed_summary(&conversation);
    coordinator.compact_if_needed(310.0);
    let (summary, summary_events) = next_request(&mut requests).await;
    assert!(summary.trusted_instructions.starts_with("Summarize"));

    coordinator.request(
        QuestionState::manual("Explain our queue"),
        true,
        false,
        false,
    );
    cleanup.wait_until_entered().await;
    assert!(requests.try_recv().is_err());
    assert!(summary_events.is_closed());
    cleanup.open();

    let (foreground, foreground_events) = next_request(&mut requests).await;
    assert!(foreground.selected_context.contains("Explain our queue"));
    foreground_events
        .send(Ok(LlmEvent::Completed))
        .await
        .unwrap();
    eventually(|| coordinator.owned_task_count() == 0).await;
    for now in 311..=350 {
        coordinator.compact_if_needed(f64::from(now));
    }
    assert!(requests.try_recv().is_err());
    coordinator.stop().await;
}

#[tokio::test]
async fn cancelled_summary_cannot_commit_after_its_provider_cleanup() {
    let (provider, mut requests) = ControlledProvider::new();
    let cleanup = Gate::new();
    *provider.hold_cleanup.lock() = Some(Arc::clone(&cleanup));
    let (coordinator, _, conversation) =
        generation_fixture(provider, Arc::new(MockScreen::default()));
    seed_summary(&conversation);
    coordinator.compact_if_needed(310.0);
    let (_, summary_events) = next_request(&mut requests).await;
    summary_events
        .send(Ok(LlmEvent::TextDelta("Cancelled provider summary".into())))
        .await
        .unwrap();
    summary_events.send(Ok(LlmEvent::Completed)).await.unwrap();
    cleanup.wait_until_entered().await;

    coordinator.request(
        QuestionState::manual("Ask about the queue"),
        true,
        false,
        false,
    );
    assert!(coordinator.has_pending_intent());
    coordinator.cancel_foreground();
    assert!(!coordinator.has_pending_intent());
    cleanup.open();

    eventually(|| coordinator.owned_task_count() == 0).await;
    assert!(conversation
        .lock()
        .rolling_summary()
        .is_some_and(|summary| summary.is_extractive_fallback));
    assert!(requests.try_recv().is_err());
    coordinator.stop().await;
}

#[tokio::test]
async fn clear_releases_provider_and_offline_summary_falls_back_without_retrying() {
    let (provider, mut requests) = ControlledProvider::new();
    let (coordinator, slices, conversation) =
        generation_fixture(provider, Arc::new(MockScreen::default()));
    seed_summary(&conversation);
    coordinator.request(
        QuestionState::manual("Ask about the queue"),
        true,
        false,
        false,
    );
    let (_, events) = next_request(&mut requests).await;
    coordinator.clear();
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert!(slices.answer.borrow().presentation.displayed().is_none());
    assert!(events.is_closed());

    coordinator.compact_if_needed(310.0);
    let (summary, events) = next_request(&mut requests).await;
    assert!(summary.trusted_instructions.starts_with("Summarize"));
    events
        .send(Err(LlmError::Xai(XaiError::Offline)))
        .await
        .unwrap();
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert!(conversation
        .lock()
        .rolling_summary()
        .is_some_and(|summary| summary.is_extractive_fallback));
    for now in 311..=350 {
        coordinator.compact_if_needed(f64::from(now));
    }
    assert!(requests.try_recv().is_err());
    coordinator.stop().await;
}
