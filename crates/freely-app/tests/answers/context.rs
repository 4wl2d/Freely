use crate::*;

#[tokio::test]
async fn rejected_question_retains_local_error_without_contacting_the_provider() {
    let (provider, requests) = ControlledProvider::new();
    let (coordinator, slices, _) = generation_fixture(provider, Arc::new(MockScreen::default()));
    coordinator.request(
        QuestionState::manual("word ".repeat(2_000)),
        true,
        false,
        false,
    );
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert!(requests.is_empty());
    let answer = slices.answer.borrow().clone();
    let error = answer
        .presentation
        .displayed()
        .unwrap()
        .error
        .as_ref()
        .unwrap();
    assert_eq!(error.domain, freely_core::AppErrorDomain::Context);
    assert_eq!(error.category, freely_core::AppErrorCategory::Capacity);
    assert_eq!(error.diagnostic_code, "question_budget_exceeded");
    assert_eq!(error.user_action, answer.diagnostics.status);
    coordinator.stop().await;
}

#[tokio::test]
async fn active_meeting_keeps_its_preset_and_discards_notes_before_the_next_start() {
    let (provider, mut requests) = ControlledProvider::new();
    let coordinator = session_fixture(
        MockCapture::new(false, false),
        Arc::new(DisabledScreenCapture::default()),
        provider,
        silent_model(),
    );
    let mut settings = microphone_only();
    let preset = MeetingContextPreset::WorkMeeting;
    settings
        .save_meeting_preset(preset, "Initial meeting instructions.".into())
        .unwrap();
    settings
        .save_meeting_preset(
            MeetingContextPreset::Interview,
            "Other preset instructions.".into(),
        )
        .unwrap();
    settings.select_meeting_preset(preset).unwrap();
    coordinator.start(
        settings.clone(),
        "Notes for the first meeting.".into(),
        "Facts for the first meeting.".into(),
        false,
        false,
    );
    eventually(|| coordinator.phase() == SessionPhase::Running).await;
    settings
        .save_meeting_preset(preset, "Updated meeting instructions.".into())
        .unwrap();
    settings.ai.answer_language = "Russian".into();

    coordinator.answer_now("What is the next step?", false, false);
    let (initial, active_stream) = next_request(&mut requests).await;
    assert!(initial
        .selected_context
        .contains("Initial meeting instructions."));
    assert!(initial
        .selected_context
        .contains("Answer language: English"));
    assert!(initial
        .selected_context
        .contains("Notes for the first meeting."));
    assert!(initial
        .selected_context
        .contains("Facts for the first meeting."));
    assert!(!initial
        .selected_context
        .contains("Updated meeting instructions."));
    assert!(!initial
        .selected_context
        .contains("Other preset instructions."));
    coordinator.stop().await;
    assert!(active_stream.is_closed());

    coordinator.start(settings, String::new(), String::new(), false, false);
    eventually(|| coordinator.phase() == SessionPhase::Running).await;
    coordinator.answer_now("What is the next step?", false, false);
    let (next, active_stream) = next_request(&mut requests).await;
    assert!(next
        .selected_context
        .contains("Updated meeting instructions."));
    assert!(next.selected_context.contains("Answer language: Russian"));
    assert!(!next
        .selected_context
        .contains("Initial meeting instructions."));
    assert!(!next.selected_context.contains("Other preset instructions."));
    assert!(!next.selected_context.contains("for the first meeting."));
    coordinator.stop().await;
    assert!(active_stream.is_closed());
}

#[tokio::test]
async fn quick_actions_require_observed_conversation_and_use_distinct_trusted_directions() {
    let (provider, mut requests) = ControlledProvider::new();
    let slices = Arc::new(AppStateSlices::new());
    let screen_capture = Arc::new(MockScreen::default());
    let coordinator = SessionCoordinator::new(
        slices.clone(),
        MockCapture::new(false, false),
        screen_capture,
        Arc::new(SharedRequestBudget::default()),
        silent_model(),
        Arc::new(move |_, _, _| provider.clone()),
    );
    let mut prefs = microphone_only();
    prefs.audio.system_audio_enabled = true;
    prefs.audio.system_scope = SystemAudioScope::AllSystemAudio;
    prefs.ai.automatic_answers = false;
    prefs.ai.answer_language = "Russian".into();
    coordinator.start(
        prefs,
        "Do not include this private planning note in summaries.".into(),
        "Private fact outside the observed conversation.".into(),
        false,
        false,
    );
    eventually(|| {
        let status = slices.session_status.borrow();
        [AudioSource::LocalUser, AudioSource::SystemAudio]
            .iter()
            .all(|source| status.sources.get(source) == Some(&SourceStatus::Running))
    })
    .await;
    coordinator.quick_action(QuickAction::Summary);
    assert!(requests.try_recv().is_err());
    assert_eq!(
        slices.session_status.borrow().error.as_deref(),
        Some("There is not enough finalized conversation for this action yet."),
    );

    let source = AudioSource::LocalUser;
    let stream = coordinator.current_source_epoch(source);
    let mut segment = final_segment(
        source,
        stream,
        1,
        "We decided to review the dashboard first.",
    );
    segment.start_time = 0.0;
    segment.end_time = 0.000_001;
    coordinator.receive_event(
        TranscriptEvent::Insert(segment),
        source,
        coordinator.active_epoch(),
        stream,
    );
    let observed_question = "Which dashboard should we review first?";
    let source = AudioSource::SystemAudio;
    let stream = coordinator.current_source_epoch(source);
    let mut segment = final_segment(source, stream, 1, observed_question);
    segment.start_time = 0.000_001;
    segment.end_time = 0.000_002;
    coordinator.receive_event(
        TranscriptEvent::Insert(segment),
        source,
        coordinator.active_epoch(),
        stream,
    );
    eventually(|| {
        slices
            .transcript
            .borrow()
            .last_question
            .as_ref()
            .is_some_and(|question| question.text == observed_question)
    })
    .await;
    let selection = coordinator.prepare_screen_selection(screen("fixture"));
    assert!(coordinator.commit_screen_intent(selection));
    let mode = coordinator.prepare_screen_consent(ScreenContextMode::Automatic);
    assert!(coordinator.commit_screen_intent(mode));

    for (action, directions) in [
        (
            QuickAction::Hint,
            "Answer the current conversation question directly",
        ),
        (
            QuickAction::Say,
            "reply the user can say in the first person",
        ),
        (QuickAction::Clarify, "Suggest up to three short"),
        (
            QuickAction::Summary,
            "Decisions, Open questions, and Next steps",
        ),
    ] {
        coordinator.quick_action(action);
        let (request, events) = next_request(&mut requests).await;
        assert!(request.trusted_instructions.contains(directions));
        assert!(request
            .selected_context
            .contains("Answer language: Russian"));
        assert!(request.selected_context.contains("review the dashboard"));
        assert!(request.image.is_none());
        let expected_anchor = match action {
            QuickAction::Hint | QuickAction::Say => observed_question,
            QuickAction::Clarify => "Suggest questions I can ask to clarify.",
            QuickAction::Summary => "Summarize the selected meeting period.",
        };
        if action == QuickAction::Clarify {
            assert_eq!(
                request.selected_context.matches(observed_question).count(),
                1
            );
        }
        assert!(
            request
                .selected_context
                .ends_with(&format!("Current question:\n{expected_anchor}")),
            "{action:?} used the wrong request anchor"
        );
        if action == QuickAction::Summary {
            assert!(request.trusted_instructions.contains("00:00–"));
            assert!(!request.selected_context.contains("private planning note"));
            assert!(!request.selected_context.contains("Private fact"));
            assert!(slices.answer.borrow().completed_summary().is_none());
            events
                .send(Ok(LlmEvent::TextDelta("Решение по отчёту.".into())))
                .await
                .unwrap();
        }
        events.send(Ok(LlmEvent::Completed)).await.unwrap();
        if action == QuickAction::Summary {
            eventually(|| slices.answer.borrow().completed_summary().is_some()).await;
        }
    }
    let answer = slices.answer.borrow();
    let (period, text) = answer.completed_summary().expect("completed summary");
    assert!(period.label().starts_with("00:00–"));
    assert_eq!(text, "Решение по отчёту.");
    drop(answer);
    coordinator.pause_for_system_event().await;
    assert!(slices.answer.borrow().completed_summary().is_some());
    coordinator.pause_or_resume_if(true);
    assert!(slices.answer.borrow().completed_summary().is_some());
    coordinator.stop().await;
    assert!(slices.answer.borrow().completed_summary().is_none());
}

#[tokio::test]
async fn generation_coordinator_streams_and_respects_context_privacy_and_invalidation() {
    let (provider, mut requests) = ControlledProvider::new();
    let (coord, slices, conv) =
        generation_fixture(provider, Arc::new(DisabledScreenCapture::default()));
    let epoch = SessionEpoch::new(1);
    let seg = final_segment(
        AudioSource::SystemAudio,
        SourceEpoch::default(),
        1,
        "Should we retry failed requests?",
    );
    let q = conv
        .lock()
        .apply(TranscriptEvent::Upsert(seg), epoch, 3.0)
        .new_question
        .expect("question");

    let mut selected = UserProfile::new("Selected");
    selected.role = "Systems engineer".into();
    coord.configure_context(
        Some(selected),
        "Focus on durability".into(),
        "No global locks".into(),
        AnswerStyle::Concise,
        "English".into(),
    );

    coord.request(q, true, false, false);
    let (sent, events) = next_request(&mut requests).await;
    for event in [
        LlmEvent::TextDelta("Retry with ".into()),
        LlmEvent::TextDelta("exponential backoff.".into()),
        LlmEvent::Completed,
    ] {
        events.send(Ok(event)).await.unwrap();
    }

    eventually(|| {
        slices
            .answer
            .borrow()
            .presentation
            .displayed()
            .is_some_and(|answer| answer.lifecycle == AnswerLifecycle::Completed)
    })
    .await;

    let final_answer = slices.answer.borrow().clone();
    assert_eq!(
        final_answer.presentation.displayed().unwrap().text,
        "Retry with exponential backoff."
    );
    assert!(sent.selected_context.contains("Systems engineer"));
    assert!(sent.selected_context.contains("Focus on durability"));

    // Deselecting the profile removes its derived answer.
    coord.configure_context(
        None,
        String::new(),
        String::new(),
        AnswerStyle::Concise,
        "English".into(),
    );
    assert!(slices.answer.borrow().presentation.displayed().is_none());

    coord.stop().await;
    assert_eq!(coord.owned_task_count(), 0);
}

#[tokio::test]
async fn selected_context_correction_invalidates_active_generation() {
    let (provider, mut requests) = ControlledProvider::new();
    let (coord, slices, conv) =
        generation_fixture(provider, Arc::new(DisabledScreenCapture::default()));
    let epoch = SessionEpoch::new(1);
    let seg = final_segment(
        AudioSource::SystemAudio,
        SourceEpoch::default(),
        1,
        "We should delete failed items.",
    );
    conv.lock()
        .apply(TranscriptEvent::Upsert(seg.clone()), epoch, 3.0);
    coord.request(
        QuestionState::manual("What did we decide?"),
        true,
        false,
        false,
    );
    let (_, events) = next_request(&mut requests).await;

    let mut revised = seg;
    revised.revision = 2;
    revised.text = "We should NOT delete failed items.".into();
    let upd = conv
        .lock()
        .apply(TranscriptEvent::Revise(revised), epoch, 4.0);
    let invalidated_cid = upd
        .invalidated_context_id
        .expect("must invalidate active context");
    coord.context_invalidated(invalidated_cid);

    let ans = slices.answer.borrow().clone();
    assert!(ans.diagnostics.status.contains("corrected"));
    eventually(|| events.is_closed()).await;
    coord.stop().await;
}

#[tokio::test]
async fn deselection_during_capture_keeps_profile_and_derived_history_out_of_later_requests() {
    let (provider, mut requests) = ControlledProvider::new();
    let native = Arc::new(MockScreen::default());
    let capture = Gate::new();
    *native.held_capture.lock() = Some(Arc::clone(&capture));
    let (coordinator, _, conversation) = generation_fixture(provider, native);
    let mut selected = UserProfile::new("Synthetic profile");
    selected.role = "PRIVATE-PROFILE-CANARY".into();
    coordinator.configure_context(
        Some(selected),
        String::new(),
        String::new(),
        AnswerStyle::Concise,
        "English".into(),
    );
    conversation.lock().record_suggestion(
        QuestionState::manual("What did my profile say?"),
        "DERIVED-PROFILE-CANARY",
        SessionEpoch::new(1),
    );
    conversation.lock().apply(
        TranscriptEvent::Upsert(final_segment(
            AudioSource::SystemAudio,
            SourceEpoch::default(),
            1,
            "The test queue contains twenty items.",
        )),
        SessionEpoch::new(1),
        2.0,
    );
    coordinator.prepare_screen_selection(screen("fixture"));
    grant_screen(&coordinator, ScreenContextMode::Manual);
    coordinator.request(
        QuestionState::manual("Explain the current image"),
        true,
        true,
        false,
    );
    capture.wait_until_entered().await;

    coordinator.configure_context(
        None,
        String::new(),
        String::new(),
        AnswerStyle::Concise,
        "English".into(),
    );
    capture.open();
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert!(requests.try_recv().is_err());
    coordinator.request(
        QuestionState::manual("Continue without my profile"),
        true,
        false,
        false,
    );
    let (request, events) = next_request(&mut requests).await;
    assert!(!request.selected_context.contains("PROFILE-CANARY"));
    assert!(request
        .selected_context
        .contains("The test queue contains twenty items."));
    assert!(request.image.is_none());
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    coordinator.stop().await;
}
