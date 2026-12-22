use crate::*;

#[tokio::test]
async fn changing_the_crop_requires_new_automatic_consent_and_purges_pinned_frames() {
    let (provider, mut requests) = ControlledProvider::new();
    let native = Arc::new(MockScreen::default());
    let (coordinator, slices, _) = generation_fixture(provider, native.clone());
    coordinator.prepare_screen_selection(screen("display"));
    grant_screen(&coordinator, ScreenContextMode::Automatic);
    coordinator.request(
        QuestionState::manual("Explain the screen"),
        true,
        false,
        false,
    );
    let (visual, events) = next_request(&mut requests).await;
    assert!(visual.image.is_some());
    events
        .send(Ok(LlmEvent::TextDelta("Private screen detail".into())))
        .await
        .unwrap();
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| coordinator.owned_task_count() == 0).await;
    coordinator.pin();

    let crop = coordinator.prepare_screen_selection(Some(ScreenSelection {
        source_id: "display".into(),
        display_crop: Some([0, 0, 100, 100]),
    }));
    assert!(slices.answer.borrow().presentation.displayed().is_none());
    assert!(!slices.answer.borrow().presentation.is_pinned());
    assert!(coordinator.commit_screen_configuration(crop));
    coordinator.request(
        QuestionState::manual("Describe the screen"),
        true,
        false,
        false,
    );
    let (text, events) = next_request(&mut requests).await;
    assert!(text.image.is_none());
    assert_eq!(native.captures.load(Ordering::Relaxed), 1);
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    coordinator.stop().await;
}

#[tokio::test]
async fn native_screen_loss_removes_streamed_visual_text_and_revokes_automatic_capture() {
    let (provider, mut requests) = ControlledProvider::new();
    let native = Arc::new(MockScreen::default());
    let (coordinator, slices, _) = generation_fixture(provider, native.clone());
    coordinator.prepare_screen_selection(screen("window"));
    grant_screen(&coordinator, ScreenContextMode::Automatic);
    coordinator.request(
        QuestionState::manual("Explain the screen"),
        true,
        false,
        false,
    );
    let (visual, events) = next_request(&mut requests).await;
    assert!(visual.image.is_some());
    events
        .send(Ok(LlmEvent::TextDelta("Private material".into())))
        .await
        .unwrap();
    eventually(|| {
        slices
            .answer
            .borrow()
            .presentation
            .displayed()
            .is_some_and(|answer| answer.text == "Private material")
    })
    .await;

    native.clear();
    drop(events);
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert!(slices.answer.borrow().presentation.displayed().is_none());
    coordinator.request(
        QuestionState::manual("Describe the screen"),
        true,
        false,
        false,
    );
    let (text, events) = next_request(&mut requests).await;
    assert!(text.image.is_none());
    assert_eq!(native.captures.load(Ordering::Relaxed), 1);
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    coordinator.stop().await;
}

#[tokio::test]
async fn screen_revocation_rejects_late_visual_chunks_and_keeps_queued_text() {
    let (provider, mut requests) = ControlledProvider::new();
    let cleanup = Gate::new();
    *provider.hold_cleanup.lock() = Some(Arc::clone(&cleanup));
    let (coordinator, slices, _) = generation_fixture(provider, Arc::new(MockScreen::default()));
    coordinator.prepare_screen_selection(screen("fixture"));
    grant_screen(&coordinator, ScreenContextMode::Manual);
    coordinator.request(
        QuestionState::manual("Explain the slide"),
        true,
        true,
        false,
    );
    let (_, events) = next_request(&mut requests).await;
    events
        .send(Ok(LlmEvent::TextDelta("Private slide detail".into())))
        .await
        .unwrap();
    eventually(|| {
        slices
            .answer
            .borrow()
            .presentation
            .displayed()
            .is_some_and(|answer| answer.text == "Private slide detail")
    })
    .await;

    coordinator.request(
        QuestionState::manual("Text-only queued question"),
        true,
        false,
        false,
    );
    cleanup.wait_until_entered().await;
    coordinator.prepare_screen_mode(ScreenContextMode::Off);
    assert!(slices.answer.borrow().presentation.displayed().is_none());
    assert!(events
        .send(Ok(LlmEvent::TextDelta("Late visual content".into())))
        .await
        .is_err());
    cleanup.open();
    let (next, events) = next_request(&mut requests).await;
    assert!(next.selected_context.contains("Text-only queued question"));
    assert!(next.image.is_none());
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    coordinator.stop().await;
}

#[tokio::test]
async fn revoking_screen_consent_clears_pinned_visual_output_even_after_text_request() {
    let (provider, mut requests) = ControlledProvider::new();
    let native = Arc::new(MockScreen::default());
    let (coordinator, slices, _) = generation_fixture(provider, native);
    coordinator.prepare_screen_selection(screen("fixture"));
    grant_screen(&coordinator, ScreenContextMode::Manual);
    coordinator.request(
        QuestionState::manual("Explain the diagram"),
        true,
        true,
        false,
    );
    let (_, visual_events) = next_request(&mut requests).await;
    visual_events
        .send(Ok(LlmEvent::TextDelta("Private diagram detail".into())))
        .await
        .unwrap();
    visual_events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| coordinator.owned_task_count() == 0).await;
    coordinator.pin();

    coordinator.request(
        QuestionState::manual("Text-only follow-up"),
        true,
        false,
        false,
    );
    let (text, text_events) = next_request(&mut requests).await;
    assert!(text.image.is_none());
    coordinator.prepare_screen_mode(ScreenContextMode::Off);
    assert_ne!(
        slices
            .answer
            .borrow()
            .presentation
            .displayed()
            .unwrap()
            .text,
        "Private diagram detail"
    );
    text_events
        .send(Ok(LlmEvent::TextDelta("Text-only output".into())))
        .await
        .unwrap();
    text_events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert_eq!(
        slices
            .answer
            .borrow()
            .presentation
            .displayed()
            .unwrap()
            .text,
        "Text-only output"
    );
    coordinator.stop().await;
}

#[tokio::test]
async fn revoking_screen_consent_keeps_pinned_text_and_discards_visual_replacement() {
    let (provider, mut requests) = ControlledProvider::new();
    let (coordinator, slices, _) = generation_fixture(provider, Arc::new(MockScreen::default()));
    coordinator.request(QuestionState::manual("Text question"), true, false, false);
    let (_, text_events) = next_request(&mut requests).await;
    text_events
        .send(Ok(LlmEvent::TextDelta("Pinned text".into())))
        .await
        .unwrap();
    text_events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| coordinator.owned_task_count() == 0).await;
    coordinator.pin();

    coordinator.prepare_screen_selection(screen("fixture"));
    grant_screen(&coordinator, ScreenContextMode::Manual);
    coordinator.request(QuestionState::manual("Visual question"), true, true, false);
    let (request, visual_events) = next_request(&mut requests).await;
    assert!(request.image.is_some());
    visual_events
        .send(Ok(LlmEvent::TextDelta("Private chart".into())))
        .await
        .unwrap();
    visual_events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert!(slices.answer.borrow().controls.new_answer_available);
    assert!(slices
        .answer
        .borrow()
        .presentation
        .latest_replacement()
        .is_some_and(|answer| answer.text == "Private chart"));

    grant_screen(&coordinator, ScreenContextMode::Off);
    {
        let answer = slices.answer.borrow();
        assert!(answer.presentation.is_pinned());
        assert_eq!(answer.presentation.displayed().unwrap().text, "Pinned text");
        assert!(answer.presentation.latest_replacement().is_none());
        assert!(!answer.controls.new_answer_available);
        assert!(!answer.diagnostics.uses_visual);
    }
    coordinator.stop().await;
}

#[tokio::test]
async fn choosing_the_next_picture_keeps_finished_answers_until_sharing_is_withdrawn() {
    let (provider, mut requests) = ControlledProvider::new();
    let native = Arc::new(MockScreen::default());
    let (coordinator, slices, _) = generation_fixture(provider, native);
    let choose = |source: Option<&str>| {
        let revision = coordinator.prepare_screen_review(source.and_then(screen));
        assert!(coordinator.commit_screen_configuration(revision));
    };
    let shown = || {
        let answer = slices.answer.borrow();
        answer.presentation.displayed().map(|a| a.text.to_string())
    };
    choose(Some("first"));
    grant_screen(&coordinator, ScreenContextMode::Manual);
    coordinator.request(QuestionState::manual("What is this?"), true, true, false);
    let (request, events) = next_request(&mut requests).await;
    assert!(request.image.is_some());
    events
        .send(Ok(LlmEvent::TextDelta("First picture".into())))
        .await
        .unwrap();
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| coordinator.owned_task_count() == 0).await;

    // The list opens, another picture is looked at and approved.
    choose(None);
    assert_eq!(shown().as_deref(), Some("First picture"));
    choose(Some("second"));
    assert_eq!(shown().as_deref(), Some("First picture"));
    grant_screen(&coordinator, ScreenContextMode::Manual);
    assert_eq!(shown().as_deref(), Some("First picture"));
    coordinator.pin();
    coordinator.request(QuestionState::manual("And this?"), true, true, false);
    let (request, events) = next_request(&mut requests).await;
    assert!(request.image.is_some());
    events
        .send(Ok(LlmEvent::TextDelta("Second picture".into())))
        .await
        .unwrap();
    eventually(|| {
        let answer = slices.answer.borrow();
        answer.presentation.latest_replacement().is_some()
    })
    .await;

    // Choosing again gives up the one being written and keeps the first.
    choose(None);
    drop(events);
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert_eq!(shown().as_deref(), Some("First picture"));
    assert!(slices
        .answer
        .borrow()
        .presentation
        .latest_replacement()
        .is_none());

    // Withdrawing screen context takes the kept answer too.
    grant_screen(&coordinator, ScreenContextMode::Off);
    assert_eq!(shown(), None);
    coordinator.stop().await;
}
