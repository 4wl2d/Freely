use crate::*;

async fn speculative_session() -> (
    Arc<SessionCoordinator>,
    mpsc::UnboundedReceiver<RecordedRequest>,
) {
    let (provider, requests) = ControlledProvider::new();
    let coordinator = session_fixture(
        MockCapture::new(false, false),
        Arc::new(DisabledScreenCapture::default()),
        provider,
        silent_model(),
    );
    let mut preferences = microphone_only();
    preferences.audio.system_audio_enabled = true;
    preferences.audio.system_scope = SystemAudioScope::AllSystemAudio;
    preferences.ai.experimental_speculation = true;
    preferences.ai.automatic_answers = true;
    coordinator.start(preferences, String::new(), String::new(), false, false);
    eventually(|| coordinator.phase() == SessionPhase::Running).await;
    (coordinator, requests)
}

fn insert_prefix(coordinator: &SessionCoordinator) -> TranscriptSegment {
    let source = AudioSource::SystemAudio;
    let stream = coordinator.current_source_epoch(source);
    let mut prefix = final_segment(
        source,
        stream,
        1,
        "How would you preserve durable request ordering",
    );
    prefix.start_time = 0.000_002;
    prefix.end_time = 0.000_003;
    prefix.finality = TranscriptFinality::Partial;
    coordinator.receive_event(
        TranscriptEvent::Insert(prefix.clone()),
        source,
        coordinator.active_epoch(),
        stream,
    );
    prefix
}

fn next_revision(coordinator: &SessionCoordinator, source: AudioSource) -> TranscriptSegment {
    let mut segment = coordinator
        .slices
        .transcript
        .borrow()
        .segments
        .iter()
        .find(|segment| segment.source == source)
        .unwrap()
        .clone();
    segment.revision += 1;
    segment
}

/// Give the monitor a stable, eligible prefix while the previous answer stays
/// visible. The prefix is deliberately unrelated to the original question.
async fn answer_with_later_prefix(
    terminal: Result<LlmEvent, LlmError>,
) -> (
    Arc<SessionCoordinator>,
    LlmRequest,
    mpsc::UnboundedReceiver<RecordedRequest>,
) {
    let (coordinator, mut requests) = speculative_session().await;
    let local = AudioSource::LocalUser;
    let local_stream = coordinator.current_source_epoch(local);
    let mut fact = final_segment(
        local,
        local_stream,
        1,
        "The review is scheduled for Monday.",
    );
    fact.start_time = 0.0;
    fact.end_time = 0.000_001;
    coordinator.receive_event(
        TranscriptEvent::Insert(fact),
        local,
        coordinator.active_epoch(),
        local_stream,
    );
    coordinator.answer_now("Which report should we review?", false, false);
    let (first, events) = next_request(&mut requests).await;
    assert!(first.selected_context.contains("Monday"));
    events
        .send(Ok(LlmEvent::TextDelta("Review the dashboard.".into())))
        .await
        .unwrap();
    events.send(terminal).await.unwrap();
    eventually(|| coordinator.slices.answer.borrow().controls.stop.is_none()).await;

    insert_prefix(&coordinator);
    (coordinator, first, requests)
}

#[tokio::test]
async fn later_partial_preserves_retry_and_its_original_evidence() {
    let (coordinator, first, mut requests) =
        answer_with_later_prefix(Err(LlmError::Xai(XaiError::Network))).await;
    let (prefix, speculative) = next_request(&mut requests).await;
    assert!(prefix.selected_context.contains("durable request ordering"));
    let id = GenerationId::from_uuid(first.diagnostic_request_id);
    let answer = &coordinator.slices.answer;
    assert_eq!(answer.borrow().controls.retry, Some(AnswerRetry::Text(id)));
    assert!(coordinator.retry_answer(id, None));
    let (retry, _events) = next_request(&mut requests).await;
    assert_eq!(retry.selected_context, first.selected_context);
    assert_ne!(retry.diagnostic_request_id, first.diagnostic_request_id);
    assert!(speculative.is_closed());
    coordinator.stop().await;
}

#[tokio::test]
async fn later_partial_preserves_detailed_and_its_original_evidence() {
    let (coordinator, first, mut requests) =
        answer_with_later_prefix(Ok(LlmEvent::Completed)).await;
    let (_, speculative) = next_request(&mut requests).await;
    let id = GenerationId::from_uuid(first.diagnostic_request_id);
    assert!(coordinator.slices.answer.borrow().can_detail());
    assert!(coordinator.edit_displayed_answer(id, AnswerEdit::Detailed));
    let (detail, _events) = next_request(&mut requests).await;
    assert!(speculative.is_closed());
    assert!(detail.detailed);
    assert_eq!(detail.selected_context, first.selected_context);
    assert_ne!(detail.diagnostic_request_id, first.diagnostic_request_id);
    coordinator.stop().await;
}

#[tokio::test]
async fn discarded_prefix_leaves_completed_answer_and_evidence_intact() {
    let (coordinator, first, mut requests) =
        answer_with_later_prefix(Ok(LlmEvent::Completed)).await;
    let (_, speculative) = next_request(&mut requests).await;
    let id = GenerationId::from_uuid(first.diagnostic_request_id);
    let answer = &coordinator.slices.answer;
    assert_eq!(
        answer.borrow().diagnostics.request_id,
        Some(first.diagnostic_request_id)
    );
    let source = AudioSource::SystemAudio;
    let mut prefix = next_revision(&coordinator, source);
    prefix.text = "How can we avoid preserving request ordering".into();
    coordinator.receive_event(
        TranscriptEvent::Revise(prefix),
        source,
        coordinator.active_epoch(),
        coordinator.current_source_epoch(source),
    );
    eventually(|| speculative.is_closed()).await;
    assert_eq!(answer.borrow().speculation.discarded, 1);
    assert_eq!(
        answer.borrow().diagnostics.request_id,
        Some(first.diagnostic_request_id)
    );
    assert!(answer.borrow().can_detail());
    assert!(coordinator.edit_displayed_answer(id, AnswerEdit::Detailed));
    let (detail, _events) = next_request(&mut requests).await;
    assert_eq!(detail.selected_context, first.selected_context);
    coordinator.stop().await;
}

#[tokio::test]
async fn confirmed_prefix_replaces_old_retry_and_can_expand_its_own_evidence() {
    let (coordinator, first, mut requests) =
        answer_with_later_prefix(Err(LlmError::Xai(XaiError::Network))).await;
    let (prefix_request, events) = next_request(&mut requests).await;
    let first_id = GenerationId::from_uuid(first.diagnostic_request_id);
    let prefix_id = GenerationId::from_uuid(prefix_request.diagnostic_request_id);
    events
        .send(Ok(LlmEvent::TextDelta("Use a durable log.".into())))
        .await
        .unwrap();
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| events.is_closed()).await;
    let answer = &coordinator.slices.answer;
    assert_eq!(
        answer.borrow().controls.retry,
        Some(AnswerRetry::Text(first_id))
    );
    let source = AudioSource::SystemAudio;
    let mut prefix = next_revision(&coordinator, source);
    prefix.finality = TranscriptFinality::Final;
    coordinator.receive_event(
        TranscriptEvent::Finalize(prefix),
        source,
        coordinator.active_epoch(),
        coordinator.current_source_epoch(source),
    );
    eventually(|| answer.borrow().speculation.reused == 1).await;
    assert_eq!(
        answer.borrow().presentation.displayed().unwrap().id(),
        prefix_id
    );
    assert!(!coordinator.retry_answer(first_id, None));
    assert!(coordinator.edit_displayed_answer(prefix_id, AnswerEdit::Detailed));
    let (detail, _events) = next_request(&mut requests).await;
    assert!(detail.detailed);
    assert_eq!(detail.selected_context, prefix_request.selected_context);
    coordinator.stop().await;
}

#[tokio::test]
async fn correcting_selected_evidence_during_a_prefix_invalidates_retry_and_detail() {
    for fail in [true, false] {
        let terminal = if fail {
            Err(LlmError::Xai(XaiError::Network))
        } else {
            Ok(LlmEvent::Completed)
        };
        let (coordinator, first, mut requests) = answer_with_later_prefix(terminal).await;
        let (_, speculative) = next_request(&mut requests).await;
        let id = GenerationId::from_uuid(first.diagnostic_request_id);
        let answer = &coordinator.slices.answer;
        assert_eq!(answer.borrow().can_detail(), !fail);
        assert_eq!(answer.borrow().controls.retry.is_some(), fail);

        let source = AudioSource::LocalUser;
        let mut selected = next_revision(&coordinator, source);
        selected.text = "The review is scheduled for Tuesday.".into();
        coordinator.receive_event(
            TranscriptEvent::Revise(selected),
            source,
            coordinator.active_epoch(),
            coordinator.current_source_epoch(source),
        );
        assert!(answer.borrow().controls.retry.is_none());
        assert!(!answer.borrow().can_detail());
        assert!(!coordinator.retry_answer(id, None));
        assert!(!coordinator.edit_displayed_answer(id, AnswerEdit::Detailed));
        eventually(|| speculative.is_closed()).await;
        assert!(requests.try_recv().is_err());
        coordinator.stop().await;
    }
}

#[tokio::test]
async fn revocation_during_a_prefix_cannot_publish_retired_visual_metadata() {
    let (provider, mut requests) = ControlledProvider::new();
    let (coordinator, slices, conversation) = speculative_fixture(provider);
    coordinator.prepare_screen_selection(screen("fixture"));
    grant_screen(&coordinator, ScreenContextMode::Manual);
    coordinator.request(
        QuestionState::manual("Describe this screen"),
        true,
        true,
        false,
    );
    let (_, events) = next_request(&mut requests).await;
    events
        .send(Ok(LlmEvent::TextDelta("Visual answer".into())))
        .await
        .unwrap();
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert!(slices.answer.borrow().diagnostics.uses_visual);

    start_speculation(&coordinator, &conversation);
    let (_, _speculative) = next_request(&mut requests).await;
    coordinator.prepare_screen_mode(ScreenContextMode::Off);
    assert!(slices.answer.borrow().presentation.displayed().is_none());
    assert!(!slices.answer.borrow().diagnostics.uses_visual);
    coordinator.cancel_foreground();
    assert!(!slices.answer.borrow().diagnostics.uses_visual);
    coordinator.stop().await;
}

#[tokio::test]
async fn queued_prefix_cannot_reuse_the_previous_answer_during_summary_cleanup() {
    let (provider, mut requests) = ControlledProvider::new();
    let (coordinator, slices, conversation) = speculative_fixture(provider.clone());
    let epoch = SessionEpoch::new(1);
    coordinator.request(QuestionState::manual("Earlier"), true, false, false);
    let (earlier, events) = next_request(&mut requests).await;
    events
        .send(Ok(LlmEvent::TextDelta("A previous answer".into())))
        .await
        .unwrap();
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| coordinator.owned_task_count() == 0).await;

    seed_summary(&conversation);
    let cleanup = Gate::new();
    *provider.hold_cleanup.lock() = Some(cleanup.clone());
    coordinator.compact_if_needed(310.0);
    let (_, _summary) = next_request(&mut requests).await;
    let mut prefix = final_segment(
        AudioSource::SystemAudio,
        SourceEpoch::default(),
        311,
        "How would you keep distributed updates in order",
    );
    prefix.finality = TranscriptFinality::Partial;
    let update = conversation
        .lock()
        .apply(TranscriptEvent::Insert(prefix.clone()), epoch, 311.1);
    coordinator.observe_transcript(&update, 311.1);
    coordinator.observe_transcript(&update, 311.5);
    assert!(coordinator.has_pending_intent());
    cleanup.wait_until_entered().await;

    prefix.finality = TranscriptFinality::Final;
    prefix.revision += 1;
    let update = conversation
        .lock()
        .apply(TranscriptEvent::Finalize(prefix), epoch, 312.0);
    coordinator.observe_transcript(&update, 312.0);
    coordinator.request(update.new_question.unwrap(), false, false, false);
    assert_eq!(coordinator.speculation_diagnostics().reused, 0);
    assert_eq!(coordinator.speculation_diagnostics().discarded, 1);
    assert_eq!(slices.answer.borrow().controls.stop, None);
    cleanup.open();
    let (final_request, _events) = next_request(&mut requests).await;
    assert_ne!(
        final_request.diagnostic_request_id,
        earlier.diagnostic_request_id
    );
    assert!(final_request
        .selected_context
        .contains("distributed updates"));
    coordinator.stop().await;
}

fn speculative_fixture(provider: Arc<dyn LlmProviding>) -> GenerationFixture {
    generation_with_options(
        provider,
        Arc::new(MockScreen::default()),
        AiPreferences {
            experimental_speculation: true,
            ..AiPreferences::default()
        },
    )
}

fn start_speculation(
    coordinator: &Arc<GenerationCoordinator>,
    conversation: &Mutex<ConversationEngine>,
) -> TranscriptSegment {
    let mut partial = final_segment(
        AudioSource::SystemAudio,
        SourceEpoch::default(),
        1,
        "How should we preserve durable request ordering",
    );
    partial.finality = TranscriptFinality::Partial;
    let update = conversation.lock().apply(
        TranscriptEvent::Upsert(partial.clone()),
        SessionEpoch::new(1),
        1.1,
    );
    coordinator.observe_transcript(&update, 1.1);
    coordinator.observe_transcript(&update, 1.5);
    partial
}

fn confirm_speculation(
    coordinator: &Arc<GenerationCoordinator>,
    conversation: &Mutex<ConversationEngine>,
    mut partial: TranscriptSegment,
) {
    partial.revision += 1;
    partial.finality = TranscriptFinality::Final;
    let updated = conversation.lock().apply(
        TranscriptEvent::Finalize(partial),
        SessionEpoch::new(1),
        2.0,
    );
    coordinator.observe_transcript(&updated, 2.0);
    coordinator.request(updated.new_question.unwrap(), false, false, false);
}

#[tokio::test]
async fn speculation_buffers_until_confirmed_and_reuses_output() {
    let (provider, mut requests) = ControlledProvider::new();
    let (coordinator, slices, conversation) = speculative_fixture(provider);
    let partial = start_speculation(&coordinator, &conversation);
    let (_, events) = next_request(&mut requests).await;
    events
        .send(Ok(LlmEvent::TextDelta("Use an idempotency key.".into())))
        .await
        .unwrap();
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert!(slices.answer.borrow().presentation.displayed().is_none());
    assert_eq!(coordinator.speculation_diagnostics().requests, 1);

    confirm_speculation(&coordinator, &conversation, partial);
    assert_eq!(coordinator.speculation_diagnostics().reused, 1);
    assert!(requests.try_recv().is_err());
    assert_eq!(
        slices
            .answer
            .borrow()
            .presentation
            .displayed()
            .unwrap()
            .text,
        "Use an idempotency key."
    );
    assert!(slices.answer.borrow().can_detail());
    coordinator.stop().await;
}

#[tokio::test]
async fn changed_speculative_prefix_is_discarded_without_retrying_same_turn() {
    let (provider, mut requests) = ControlledProvider::new();
    let (coordinator, slices, conversation) = speculative_fixture(provider);
    let mut partial = start_speculation(&coordinator, &conversation);
    let epoch = SessionEpoch::new(1);
    let (_, speculative) = next_request(&mut requests).await;
    speculative
        .send(Ok(LlmEvent::TextDelta("Unconfirmed output".into())))
        .await
        .unwrap();

    partial.revision = 2;
    partial.text = "How should we avoid preserving request ordering".into();
    let changed = conversation
        .lock()
        .apply(TranscriptEvent::Upsert(partial), epoch, 1.6);
    coordinator.observe_transcript(&changed, 1.6);
    eventually(|| coordinator.owned_task_count() == 0).await;
    coordinator.observe_transcript(&changed, 1.7);
    coordinator.observe_transcript(&changed, 2.1);
    assert!(requests.try_recv().is_err());
    assert!(slices.answer.borrow().presentation.displayed().is_none());
    assert_eq!(coordinator.speculation_diagnostics().discarded, 1);
    coordinator.stop().await;
    coordinator.observe_transcript(&changed, 2.2);
    assert_eq!(coordinator.owned_task_count(), 0);
}

#[tokio::test]
async fn provider_cancelled_prefix_is_discarded_and_final_question_still_runs() {
    let (provider, mut requests) = ControlledProvider::new();
    let (coordinator, slices, conversation) = speculative_fixture(provider);
    let partial = start_speculation(&coordinator, &conversation);
    let (_, events) = next_request(&mut requests).await;
    events
        .send(Ok(LlmEvent::TextDelta("Obsolete".into())))
        .await
        .unwrap();
    events.send(Err(LlmError::Cancelled)).await.unwrap();
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert_eq!(coordinator.speculation_diagnostics().discarded, 1);
    confirm_speculation(&coordinator, &conversation, partial);
    let (_, events) = next_request(&mut requests).await;
    assert_eq!(coordinator.speculation_diagnostics().reused, 0);
    events
        .send(Ok(LlmEvent::TextDelta("Fresh".into())))
        .await
        .unwrap();
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert_eq!(
        slices
            .answer
            .borrow()
            .presentation
            .displayed()
            .unwrap()
            .text,
        "Fresh"
    );
    coordinator.stop().await;
}

#[tokio::test]
async fn confirmed_prefix_keeps_the_original_text_context_and_releases_its_gate_on_failure() {
    for fail in [false, true] {
        let (provider, mut requests) = ControlledProvider::new();
        let (coordinator, slices, conversation) = speculative_fixture(provider);
        let partial = start_speculation(&coordinator, &conversation);
        let (first, events) = next_request(&mut requests).await;
        confirm_speculation(&coordinator, &conversation, partial);
        assert_eq!(coordinator.speculation_diagnostics().reused, 1);
        events
            .send(Ok(LlmEvent::TextDelta("Answer".into())))
            .await
            .unwrap();
        if fail {
            events
                .send(Err(LlmError::Xai(XaiError::Network)))
                .await
                .unwrap();
        } else {
            events.send(Ok(LlmEvent::Completed)).await.unwrap();
        }
        eventually(|| coordinator.owned_task_count() == 0).await;
        if fail {
            assert_eq!(
                slices.answer.borrow().controls.retry,
                Some(AnswerRetry::Text(GenerationId::from_uuid(
                    first.diagnostic_request_id
                )))
            );
            seed_summary(&conversation);
            coordinator.compact_if_needed(310.0);
            assert_eq!(
                coordinator.owned_task_count(),
                1,
                "confirmed prefix kept the gate busy"
            );
        } else {
            assert!(slices.answer.borrow().can_detail());
        }
        coordinator.stop().await;
    }
}

#[tokio::test]
async fn retry_after_confirmed_speculation_cannot_select_later_speech() {
    let (coordinator, mut requests) = speculative_session().await;
    let epoch = coordinator.active_epoch();
    let source = AudioSource::SystemAudio;
    let stream = coordinator.current_source_epoch(source);
    let mut question = insert_prefix(&coordinator);
    let (first, events) = next_request(&mut requests).await;
    question.finality = TranscriptFinality::Final;
    question.revision += 1;
    coordinator.receive_event(TranscriptEvent::Finalize(question), source, epoch, stream);
    let answer = &coordinator.slices.answer;
    eventually(|| answer.borrow().speculation.reused == 1).await;
    events
        .send(Err(LlmError::Xai(XaiError::Network)))
        .await
        .unwrap();
    let id = GenerationId::from_uuid(first.diagnostic_request_id);
    eventually(|| answer.borrow().controls.retry == Some(AnswerRetry::Text(id))).await;

    let local = AudioSource::LocalUser;
    let local_stream = coordinator.current_source_epoch(local);
    let later = final_segment(
        local,
        local_stream,
        2,
        "Later material outside the approved question",
    );
    coordinator.receive_event(TranscriptEvent::Insert(later), local, epoch, local_stream);
    assert_eq!(coordinator.slices.transcript.borrow().segments.len(), 2);
    assert!(coordinator.retry_answer(id, None));
    let (retry, _events) = next_request(&mut requests).await;
    assert_eq!(retry.selected_context, first.selected_context);
    assert_ne!(retry.diagnostic_request_id, first.diagnostic_request_id);
    coordinator.stop().await;
}
