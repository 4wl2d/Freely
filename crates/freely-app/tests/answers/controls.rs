use crate::*;

#[tokio::test]
async fn rejected_api_access_keeps_the_session_and_allows_one_explicit_retry() {
    let (provider, mut requests) = ControlledProvider::new();
    let coordinator = session_fixture(
        MockCapture::new(false, false),
        Arc::new(MockScreen::default()),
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
    let epoch = coordinator.active_epoch();
    coordinator.answer_now("What should we do next?", false, false);
    let (first, events) = next_request(&mut requests).await;
    let id = GenerationId::from_uuid(first.diagnostic_request_id);
    events
        .send(Err(
            freely_llm::OpenAiError::Unauthorized { status: 401 }.into()
        ))
        .await
        .unwrap();
    drop(events);
    let answers = &coordinator.slices.answer;
    eventually(|| answers.borrow().controls.retry == Some(AnswerRetry::Text(id))).await;
    {
        let answer = answers.borrow();
        let error = answer
            .presentation
            .displayed()
            .unwrap()
            .error
            .as_ref()
            .unwrap();
        assert_eq!(error.domain, freely_core::AppErrorDomain::Credentials);
        assert_eq!(
            error.category,
            freely_core::AppErrorCategory::PermissionDenied
        );
        assert!(error.user_action.contains("Reconnect"));
        assert_eq!(error.diagnostic_code, "answer_access_denied");
    }
    assert!(requests.try_recv().is_err());
    assert!(coordinator.retry_answer(id, None));
    assert!(!coordinator.retry_answer(id, None));
    let (next, events) = next_request(&mut requests).await;
    assert_ne!(next.diagnostic_request_id, first.diagnostic_request_id);
    assert_eq!(next.selected_context, first.selected_context);
    events
        .send(Ok(LlmEvent::TextDelta("Resumed".into())))
        .await
        .unwrap();
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| {
        answers
            .borrow()
            .presentation
            .displayed()
            .is_some_and(|answer| {
                answer.lifecycle == AnswerLifecycle::Completed
                    && answer.text == "Resumed"
                    && answer.error.is_none()
            })
    })
    .await;
    assert_eq!(coordinator.phase(), SessionPhase::Running);
    assert_eq!(coordinator.active_epoch(), epoch);
    coordinator.stop().await;
}

#[tokio::test]
async fn local_stream_errors_distinguish_disconnect_from_display_capacity() {
    for oversized in [false, true] {
        let (provider, mut requests) = ControlledProvider::new();
        let (coordinator, slices, _) =
            generation_fixture(provider, Arc::new(MockScreen::default()));
        coordinator.request(QuestionState::manual("What changed?"), true, false, false);
        let (request, events) = next_request(&mut requests).await;
        if oversized {
            let limit = slices.answer.borrow().presentation.maximum_answer_bytes;
            events
                .send(Ok(LlmEvent::TextDelta("x".repeat(limit + 1))))
                .await
                .unwrap();
        }
        drop(events);
        eventually(|| coordinator.owned_task_count() == 0).await;
        let answer = slices.answer.borrow().clone();
        let error = answer
            .presentation
            .displayed()
            .unwrap()
            .error
            .as_ref()
            .unwrap();
        let code = if oversized {
            "answer_buffer_overflow"
        } else {
            "answer_stream_closed"
        };
        assert_eq!(error.diagnostic_code, code);
        assert_eq!(
            answer.controls.retry,
            Some(AnswerRetry::Text(GenerationId::from_uuid(
                request.diagnostic_request_id
            )))
        );
        coordinator.stop().await;
    }
}

#[tokio::test]
async fn displayed_answer_controls_follow_the_generation_and_repeat_only_its_text_context() {
    let (provider, mut requests) = ControlledProvider::new();
    let screen_capture = Arc::new(MockScreen::default());
    let coordinator = session_fixture(
        MockCapture::new(false, false),
        screen_capture.clone(),
        provider,
        silent_model(),
    );
    let mut prefs = microphone_only();
    prefs.ai.automatic_answers = false;
    coordinator.start(
        prefs,
        "Use the test plan".into(),
        String::new(),
        false,
        false,
    );
    eventually(|| coordinator.phase() == SessionPhase::Running).await;
    coordinator.answer_now("What changed on this screen?", false, false);
    let (first, events) = next_request(&mut requests).await;
    let id = GenerationId::from_uuid(first.diagnostic_request_id);
    assert!(!coordinator.edit_displayed_answer(id, AnswerEdit::Detailed));
    assert!(!coordinator.edit_displayed_answer(id, AnswerEdit::Clear));
    events
        .send(Ok(LlmEvent::TextDelta("First answer".into())))
        .await
        .unwrap();
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    let answer = &coordinator.slices.answer;
    eventually(|| answer.borrow().can_detail()).await;
    assert!(coordinator.edit_displayed_answer(id, AnswerEdit::Freeze));
    assert!(!answer.borrow().can_detail());
    for stale in [AnswerEdit::Clear, AnswerEdit::Freeze, AnswerEdit::Detailed] {
        assert!(!coordinator.edit_displayed_answer(id, stale));
    }
    assert!(coordinator.edit_displayed_answer(id, AnswerEdit::Unfreeze));
    assert!(!coordinator.edit_displayed_answer(id, AnswerEdit::Unfreeze));

    let source = AudioSource::LocalUser;
    let stream = coordinator.current_source_epoch(source);
    coordinator.receive_event(
        TranscriptEvent::Insert(final_segment(
            source,
            stream,
            1,
            "New unrelated meeting topic",
        )),
        source,
        coordinator.active_epoch(),
        stream,
    );
    assert_eq!(coordinator.slices.transcript.borrow().segments.len(), 1);
    coordinator.select_screen(screen("later-selection"));
    coordinator.set_screen_mode(ScreenContextMode::Automatic);
    assert!(coordinator.edit_displayed_answer(id, AnswerEdit::Detailed));
    assert!(!coordinator.edit_displayed_answer(id, AnswerEdit::Detailed));
    let (detail, events) = next_request(&mut requests).await;
    assert!(detail.detailed);
    assert_ne!(detail.diagnostic_request_id, first.diagnostic_request_id);
    assert_eq!(detail.selected_context, first.selected_context);
    assert!(detail.image.is_none());
    assert_eq!(screen_capture.captures.load(Ordering::Relaxed), 0);
    events
        .send(Ok(LlmEvent::TextDelta("Expanded".into())))
        .await
        .unwrap();
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| {
        answer
            .borrow()
            .presentation
            .displayed()
            .is_some_and(|displayed| {
                displayed.text == "Expanded" && displayed.lifecycle == AnswerLifecycle::Completed
            })
    })
    .await;
    assert!(!answer.borrow().can_detail());
    for stale in [
        AnswerEdit::Clear,
        AnswerEdit::Freeze,
        AnswerEdit::Unfreeze,
        AnswerEdit::Detailed,
    ] {
        assert!(!coordinator.edit_displayed_answer(id, stale));
    }
    let detailed_id = GenerationId::from_uuid(detail.diagnostic_request_id);
    assert!(coordinator.edit_displayed_answer(detailed_id, AnswerEdit::Clear));
    assert!(answer.borrow().presentation.displayed().is_none());
    assert_eq!(coordinator.slices.transcript.borrow().segments.len(), 1);
    coordinator.stop().await;
    assert!(!coordinator.edit_displayed_answer(detailed_id, AnswerEdit::Detailed));
}

#[tokio::test]
async fn no_visible_text_before_a_terminal_event_or_disconnect_requires_explicit_retry() {
    for terminal in [
        None,
        Some(Err(LlmError::Xai(XaiError::Network))),
        Some(Ok(LlmEvent::Completed)),
    ] {
        let (provider, mut requests) = ControlledProvider::new();
        let cleanup = Gate::new();
        *provider.hold_cleanup.lock() = Some(cleanup.clone());
        let coordinator = session_fixture(
            MockCapture::new(false, false),
            Arc::new(MockScreen::default()),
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
        coordinator.answer_now("How should we order the requests?", false, false);
        let (first, events) = next_request(&mut requests).await;
        let first_id = GenerationId::from_uuid(first.diagnostic_request_id);

        let whitespace = " \n";
        events
            .send(Ok(LlmEvent::TextDelta(whitespace.into())))
            .await
            .unwrap();
        eventually(|| {
            coordinator
                .slices
                .answer
                .borrow()
                .presentation
                .displayed()
                .is_some_and(|answer| answer.text == whitespace)
        })
        .await;
        assert!(coordinator
            .slices
            .answer
            .borrow()
            .diagnostics
            .first_text_seconds
            .is_none());

        if let Some(terminal) = terminal {
            events.send(terminal).await.unwrap();
        }
        drop(events);
        cleanup.wait_until_entered().await;
        {
            let answer = coordinator.slices.answer.borrow();
            let displayed = answer.presentation.displayed().unwrap();
            assert_eq!(displayed.id(), first_id);
            assert_eq!(displayed.lifecycle, AnswerLifecycle::Failed);
            assert!(displayed.text.trim().is_empty());
            assert!(displayed.error.is_some());
            assert_eq!(answer.controls.retry, Some(AnswerRetry::Text(first_id)));
        }
        assert!(coordinator.retry_answer(first_id, None));
        assert!(!coordinator.retry_answer(first_id, None));
        assert!(requests.try_recv().is_err());
        cleanup.open();

        let (retry, _) = next_request(&mut requests).await;
        assert_ne!(first.diagnostic_request_id, retry.diagnostic_request_id);
        assert_eq!(first.selected_context, retry.selected_context);
        coordinator.stop().await;
    }
}

#[tokio::test]
async fn partial_answer_waits_for_explicit_retry_and_stop_is_generation_scoped() {
    let (provider, mut requests) = ControlledProvider::new();
    let cleanup = Gate::new();
    *provider.hold_cleanup.lock() = Some(cleanup.clone());
    let coordinator = session_fixture(
        MockCapture::new(false, false),
        Arc::new(MockScreen::default()),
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
    coordinator.answer_now("What does this diagram show?", false, false);
    let (first, events) = next_request(&mut requests).await;
    let first_id = GenerationId::from_uuid(first.diagnostic_request_id);
    assert!(first.image.is_none());
    assert_eq!(
        coordinator.slices.answer.borrow().controls.stop,
        Some(first_id)
    );
    events
        .send(Ok(LlmEvent::TextDelta("First visible fragment.".into())))
        .await
        .unwrap();
    events
        .send(Err(LlmError::Xai(XaiError::EarlyEof)))
        .await
        .unwrap();
    cleanup.wait_until_entered().await;
    {
        let answer = coordinator.slices.answer.borrow();
        let displayed = answer.presentation.displayed().unwrap();
        assert_eq!(displayed.text, "First visible fragment.");
        assert_eq!(displayed.lifecycle, AnswerLifecycle::Interrupted);
        assert_eq!(answer.controls.retry, Some(AnswerRetry::Text(first_id)));
    }
    assert!(requests.try_recv().is_err());

    // A newly enabled automatic screen route cannot change a text retry.
    coordinator.select_screen(screen("new-source"));
    coordinator.set_screen_mode(ScreenContextMode::Automatic);
    assert!(coordinator.retry_answer(first_id, None));
    assert!(!coordinator.retry_answer(first_id, None));
    assert!(requests.try_recv().is_err());
    cleanup.open();
    let (retry, events) = next_request(&mut requests).await;
    let retry_id = GenerationId::from_uuid(retry.diagnostic_request_id);
    assert_ne!(first_id, retry_id);
    assert_eq!(first.trusted_instructions, retry.trusted_instructions);
    assert_eq!(first.selected_context, retry.selected_context);
    assert!(retry.image.is_none());
    assert!(!coordinator.stop_answer(first_id));
    events
        .send(Ok(LlmEvent::TextDelta("Second visible fragment.".into())))
        .await
        .unwrap();
    eventually(|| {
        coordinator
            .slices
            .answer
            .borrow()
            .presentation
            .displayed()
            .is_some_and(|answer| answer.lifecycle == AnswerLifecycle::Streaming)
    })
    .await;
    assert!(coordinator.stop_answer(retry_id));
    let answer = coordinator.slices.answer.borrow().clone();
    let displayed = answer.presentation.displayed().unwrap();
    assert_eq!(displayed.text, "Second visible fragment.");
    assert_eq!(displayed.lifecycle, AnswerLifecycle::Cancelled);
    assert_eq!(answer.controls.retry, Some(AnswerRetry::Text(retry_id)));
    coordinator.stop().await;
    assert!(events.is_closed());
}

#[tokio::test]
async fn accepted_manual_answer_restores_only_current_source_errors() {
    for fail_system in [false, true] {
        let (provider, mut requests) = ControlledProvider::new();
        let coordinator = session_fixture(
            MockCapture::new(false, fail_system),
            Arc::new(MockScreen::default()),
            provider,
            silent_model(),
        );
        let mut preferences = microphone_only();
        preferences.audio.system_audio_enabled = true;
        preferences.audio.system_scope = SystemAudioScope::AllSystemAudio;
        coordinator.start(preferences, String::new(), String::new(), false, false);
        eventually(|| coordinator.phase() == SessionPhase::Running).await;
        let status = &coordinator.slices.session_status;
        let source_error = status.borrow().error.clone();
        assert_eq!(source_error.is_some(), fail_system);
        coordinator.answer_now(" ", false, false);
        assert!(status
            .borrow()
            .error
            .as_deref()
            .unwrap()
            .contains("Type a question"));
        coordinator.answer_now("What is the plan?", false, false);
        let (_, _events) = next_request(&mut requests).await;
        assert_eq!(status.borrow().error, source_error);
        coordinator.stop().await;
    }
}
