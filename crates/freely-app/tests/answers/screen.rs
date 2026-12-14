use crate::*;

#[test]
fn automatic_screen_relevance_accepts_russian_and_english_visual_references() {
    for question in [
        "What does this diagram show?",
        "Why does this code return null?",
        "Что выделено на ЭКРАНЕ?",
        "Что меняется на этом графике?",
        "Поясни второй слайд",
    ] {
        assert!(GenerationCoordinator::needs_screen(question), "{question}");
    }
    for question in [
        "What is the screening schedule?",
        "What changed in the pipeline?",
        "Уточни график встреч",
        "Как настраивать распознавание?",
    ] {
        assert!(!GenerationCoordinator::needs_screen(question), "{question}");
    }
}

#[tokio::test]
async fn visual_retry_requires_a_new_committed_one_frame_consent() {
    let (provider, mut requests) = ControlledProvider::new();
    let native = Arc::new(MockScreen::default());
    let coordinator = session_fixture(
        MockCapture::new(false, false),
        native.clone(),
        provider.clone(),
        silent_model(),
    );
    coordinator.start(
        microphone_only(),
        String::new(),
        String::new(),
        false,
        false,
    );
    eventually(|| coordinator.phase() == SessionPhase::Running).await;
    coordinator.select_screen(screen("first-source"));
    let used = coordinator.prepare_screen_consent(ScreenContextMode::Manual);
    assert!(coordinator.commit_screen_intent(used));
    coordinator.answer_now("Describe this diagram", true, false);
    let (first, events) = next_request(&mut requests).await;
    let generation = GenerationId::from_uuid(first.diagnostic_request_id);
    assert!(first.image.is_some());
    events
        .send(Err(LlmError::Xai(XaiError::EarlyEof)))
        .await
        .unwrap();
    eventually(|| {
        coordinator.slices.answer.borrow().controls.retry == Some(AnswerRetry::Screen(generation))
    })
    .await;
    assert!(coordinator.can_retry_answer_with_screen(generation));
    assert!(!coordinator.retry_answer(generation, None));
    assert!(!coordinator.retry_answer(generation, Some(used)));

    // A new protected preview revokes the previous frame and its derived answer.
    coordinator.select_screen(screen("fresh-source"));
    assert!(coordinator
        .slices
        .answer
        .borrow()
        .presentation
        .displayed()
        .is_none());
    let fresh = coordinator.prepare_screen_consent(ScreenContextMode::Manual);
    assert!(!coordinator.retry_answer(generation, Some(fresh)));
    assert!(requests.try_recv().is_err());
    assert!(coordinator.commit_screen_intent(fresh));
    assert!(coordinator.retry_answer(generation, Some(fresh)));
    assert!(!coordinator.retry_answer(generation, Some(fresh)));
    let (retried, events) = next_request(&mut requests).await;
    assert_ne!(retried.diagnostic_request_id, first.diagnostic_request_id);
    assert_eq!(retried.selected_context, first.selected_context);
    assert!(retried.image.is_some());
    assert_eq!(native.captures.load(Ordering::Relaxed), 2);
    assert_eq!(native.config.lock().1, screen("fresh-source"));

    let cleanup = Gate::new();
    *provider.hold_cleanup.lock() = Some(cleanup.clone());
    let retried_generation = GenerationId::from_uuid(retried.diagnostic_request_id);
    events
        .send(Err(LlmError::Xai(XaiError::EarlyEof)))
        .await
        .unwrap();
    cleanup.wait_until_entered().await;
    let queued = coordinator.prepare_screen_consent(ScreenContextMode::Manual);
    assert!(coordinator.commit_screen_intent(queued));
    assert!(coordinator.retry_answer(retried_generation, Some(queued)));
    // Reapproving the same selection changes only the consent revision.
    let replaced = coordinator.prepare_screen_consent(ScreenContextMode::Manual);
    assert!(coordinator.commit_screen_intent(replaced));
    cleanup.open();
    eventually(|| {
        matches!(
            coordinator.slices.answer.borrow().controls.retry,
            Some(AnswerRetry::Screen(next)) if next != retried_generation
        )
    })
    .await;
    assert!(requests.try_recv().is_err());
    assert_eq!(native.captures.load(Ordering::Relaxed), 2);
    coordinator.stop().await;
}

#[tokio::test]
async fn owned_visual_retry_preserves_the_question_and_rebinds_stop_to_the_fresh_review() {
    let (provider, mut requests) = ControlledProvider::new();
    let native = Arc::new(MockScreen::default());
    let coordinator = session_fixture(
        MockCapture::new(false, false),
        native.clone(),
        provider,
        silent_model(),
    );
    coordinator.start(
        microphone_only(),
        String::new(),
        String::new(),
        false,
        false,
    );
    eventually(|| coordinator.phase() == SessionPhase::Running).await;

    let first_review = VisualSnapshotId::new();
    coordinator.select_screen(screen("first-scope"));
    coordinator.set_screen_mode(ScreenContextMode::Manual);
    assert!(coordinator.answer_reviewed_screen_question("Describe this chart", first_review));
    let (first, events) = next_request(&mut requests).await;
    let failed = GenerationId::from_uuid(first.diagnostic_request_id);
    events
        .send(Err(LlmError::Xai(XaiError::EarlyEof)))
        .await
        .unwrap();
    eventually(|| coordinator.can_retry_answer_with_screen(failed)).await;
    assert!(first.image.is_some());

    // Closing or replacing the old source discards its derived answer,
    // while the child retains the exact retry intent for a fresh review.
    coordinator.select_screen(None);
    coordinator.select_screen(screen("fresh-scope"));
    let consent = coordinator.prepare_screen_consent(ScreenContextMode::Manual);
    let fresh_review = VisualSnapshotId::new();
    assert!(!coordinator.retry_reviewed_screen_answer(failed, consent, fresh_review));
    assert!(coordinator.commit_screen_intent(consent));
    assert!(!coordinator.retry_reviewed_screen_answer(GenerationId::new(), consent, fresh_review));
    assert!(!coordinator.retry_reviewed_screen_answer(failed, consent, first_review));
    assert!(!coordinator.retry_answer(failed, None));
    assert!(requests.try_recv().is_err());

    assert!(coordinator.retry_reviewed_screen_answer(failed, consent, fresh_review));
    assert!(!coordinator.retry_reviewed_screen_answer(failed, consent, fresh_review));
    let (retried, _events) = next_request(&mut requests).await;
    let generation = GenerationId::from_uuid(retried.diagnostic_request_id);
    assert_ne!(generation, failed);
    assert_eq!(retried.selected_context, first.selected_context);
    assert!(retried.image.is_some());
    assert_eq!(native.captures.load(Ordering::Relaxed), 2);
    let answer = coordinator.slices.answer.borrow().clone();
    let identity = answer.presentation.displayed().unwrap().identity;
    assert_eq!(answer.controls.stop, Some(generation));
    assert_eq!(identity.question_id.raw_value(), fresh_review.raw_value());
    assert!(!coordinator.stop_answer(failed));
    assert!(coordinator.stop_answer(generation));
    coordinator.stop().await;
}

#[tokio::test]
async fn changing_screen_selection_fences_capture_before_the_new_native_commit() {
    let (provider, mut requests) = ControlledProvider::new();
    let native = Arc::new(MockScreen::default());
    let capture = Gate::new();
    *native.held_capture.lock() = Some(Arc::clone(&capture));
    let (coordinator, _, _) = generation_fixture(provider, native.clone());
    coordinator.prepare_screen_selection(screen("old"));
    let old = coordinator.prepare_screen_mode(ScreenContextMode::Manual);
    assert!(coordinator.commit_screen_configuration(old));
    coordinator.request(
        QuestionState::manual("Describe the selected screen"),
        true,
        true,
        false,
    );
    capture.wait_until_entered().await;

    let current = coordinator.prepare_screen_selection(screen("current"));
    assert!(!coordinator.commit_screen_configuration(old));
    assert_eq!(native.config.lock().1, screen("old"));
    capture.open();
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert!(requests.try_recv().is_err());

    assert!(coordinator.commit_screen_configuration(current));
    assert_eq!(native.config.lock().0, ScreenContextMode::Off);
    grant_screen(&coordinator, ScreenContextMode::Manual);
    coordinator.request(
        QuestionState::manual("Describe the current selection"),
        true,
        true,
        false,
    );
    let (request, events) = next_request(&mut requests).await;
    assert!(request.image.is_some());
    assert_eq!(native.config.lock().1, screen("current"));
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    coordinator.stop().await;
}

#[tokio::test]
async fn manual_screen_confirmation_is_committed_and_consumed_once() {
    let (provider, mut requests) = ControlledProvider::new();
    let native = Arc::new(MockScreen::default());
    let (coordinator, slices, _) = generation_fixture(provider, native.clone());
    coordinator.prepare_screen_selection(screen("fixture"));
    let consent = coordinator.prepare_screen_mode(ScreenContextMode::Manual);
    coordinator.request(QuestionState::manual("Before approval"), true, true, false);
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert!(requests.try_recv().is_err());
    assert_eq!(native.captures.load(Ordering::Relaxed), 0);

    assert!(coordinator.commit_screen_configuration(consent));
    coordinator.request(
        QuestionState::manual("Approved question"),
        true,
        true,
        false,
    );
    let (first, events) = next_request(&mut requests).await;
    assert!(first.image.is_some());
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| coordinator.owned_task_count() == 0).await;

    // Replaying an acknowledged consent revision cannot issue a second grant.
    assert!(coordinator.commit_screen_configuration(consent));
    coordinator.request(QuestionState::manual("Second question"), true, true, false);
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert!(requests.try_recv().is_err());
    assert_eq!(native.captures.load(Ordering::Relaxed), 1);
    assert!(slices
        .answer
        .borrow()
        .presentation
        .displayed()
        .is_some_and(|answer| answer.lifecycle == AnswerLifecycle::Failed));

    grant_screen(&coordinator, ScreenContextMode::Manual);
    coordinator.request(QuestionState::manual("New approval"), true, true, false);
    let (second, events) = next_request(&mut requests).await;
    assert!(second.image.is_some());
    assert_eq!(native.captures.load(Ordering::Relaxed), 2);
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    coordinator.stop().await;
}

#[tokio::test]
async fn owned_capture_receives_the_generation_and_transfers_its_specific_upload_lease() {
    let (provider, mut requests) = ControlledProvider::new();
    let native = Arc::new(OwnedMockScreen::default());
    let (coordinator, slices, _) = generation_fixture(provider, native.clone());
    coordinator.prepare_screen_selection(screen("window"));
    let consent_revision = coordinator.prepare_screen_mode(ScreenContextMode::Automatic);

    coordinator.request(
        QuestionState::manual("Explain the screen"),
        true,
        false,
        false,
    );
    let (before_consent, events) = next_request(&mut requests).await;
    assert!(before_consent.image.is_none());
    assert_eq!(native.direct.captures.load(Ordering::Relaxed), 0);
    assert!(native.request.lock().is_none());
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| coordinator.owned_task_count() == 0).await;

    assert!(coordinator.commit_screen_configuration(consent_revision));
    coordinator.request(
        QuestionState::manual("Explain the screen"),
        true,
        false,
        false,
    );
    let (mut after_consent, events) = next_request(&mut requests).await;
    let identity = slices
        .answer
        .borrow()
        .presentation
        .displayed()
        .unwrap()
        .identity;
    assert_eq!(
        identity.generation_id.raw_value(),
        after_consent.diagnostic_request_id
    );
    assert_eq!(
        *native.request.lock(),
        Some(ScreenCaptureRequest {
            identity,
            manual: true,
            mode: ScreenContextMode::Automatic,
            consent_revision,
        }),
    );
    let upload_lease = native.upload_lease.lock().clone().unwrap();
    assert_eq!(
        after_consent.image.as_ref().unwrap().bytes.as_ptr().addr(),
        native.image_allocation.load(Ordering::Relaxed),
        "the provider must receive the original PNG allocation",
    );
    assert!(upload_lease.upgrade().is_some());
    drop(after_consent.image.take().unwrap());
    assert!(upload_lease.upgrade().is_none());
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    coordinator.stop().await;
}

#[tokio::test]
async fn queued_visual_request_cannot_use_a_newer_manual_approval() {
    let (provider, mut requests) = ControlledProvider::new();
    let cleanup = Gate::new();
    *provider.hold_cleanup.lock() = Some(cleanup.clone());
    let native = Arc::new(MockScreen::default());
    let (coordinator, _, _) = generation_fixture(provider, native.clone());
    coordinator.request(QuestionState::manual("First"), true, false, false);
    let (_, _events) = next_request(&mut requests).await;
    coordinator.prepare_screen_selection(screen("fixture"));
    grant_screen(&coordinator, ScreenContextMode::Manual);
    coordinator.request(QuestionState::manual("Queued"), true, true, false);
    cleanup.wait_until_entered().await;

    // A second confirmation for the same source gets its own revision.
    grant_screen(&coordinator, ScreenContextMode::Manual);
    cleanup.open();
    eventually(|| coordinator.owned_task_count() == 0 || !requests.is_empty()).await;
    assert_eq!(native.captures.load(Ordering::Relaxed), 0);
    assert!(requests.try_recv().is_err());
    coordinator.request(QuestionState::manual("Fresh"), true, true, false);
    let (fresh, _events) = next_request(&mut requests).await;
    assert!(fresh.image.is_some());
    assert!(fresh.selected_context.contains("Fresh"));
    assert_eq!(native.captures.load(Ordering::Relaxed), 1);
    coordinator.stop().await;
}
