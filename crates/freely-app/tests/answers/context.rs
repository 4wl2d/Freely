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
async fn every_refused_request_is_counted_even_when_its_words_repeat() {
    let (provider, mut requests) = ControlledProvider::new();
    let slices = Arc::new(AppStateSlices::new());
    let coordinator = SessionCoordinator::new(
        slices.clone(),
        MockCapture::new(false, false),
        Arc::new(MockScreen::default()),
        Arc::new(SharedRequestBudget::default()),
        silent_model(),
        Arc::new(move |_, _, _| provider.clone()),
    );
    let refusals = || slices.session_status.borrow().refusal_revision;
    // Before the meeting runs, a request is refused with its reason.
    coordinator.quick_action(QuickAction::Hint);
    assert_eq!(refusals(), 1);
    let mut prefs = microphone_only();
    prefs.ai.automatic_answers = false;
    coordinator.start(prefs, String::new(), String::new(), false, false);
    eventually(|| {
        slices
            .session_status
            .borrow()
            .sources
            .get(&AudioSource::LocalUser)
            == Some(&SourceStatus::Running)
    })
    .await;
    let before = refusals();
    let not_enough = "There is not enough finalized conversation for this action yet.";
    coordinator.quick_action(QuickAction::Summary);
    coordinator.quick_action(QuickAction::Summary);
    assert_eq!(
        slices.session_status.borrow().error.as_deref(),
        Some(not_enough)
    );
    assert_eq!(
        refusals(),
        before + 2,
        "the same words twice are two refusals"
    );
    coordinator.answer_now("", false, false);
    assert_eq!(
        slices.session_status.borrow().error.as_deref(),
        Some("Type a question or wait for conversation context.")
    );
    assert_eq!(refusals(), before + 3);
    // An accepted request clears the error but is not a refusal.
    coordinator.answer_now("What is the budget?", false, false);
    let (_, events) = next_request(&mut requests).await;
    assert_eq!(slices.session_status.borrow().error, None);
    assert_eq!(refusals(), before + 3);
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    // Republishing the status for another reason keeps the count.
    coordinator.toggle_source(AudioSource::LocalUser);
    eventually(|| {
        slices
            .session_status
            .borrow()
            .sources
            .get(&AudioSource::LocalUser)
            != Some(&SourceStatus::Running)
    })
    .await;
    assert_eq!(refusals(), before + 3);
    coordinator.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refusal_counted_while_the_status_is_republished_is_never_lost() {
    let (provider, _requests) = ControlledProvider::new();
    let slices = Arc::new(AppStateSlices::new());
    let coordinator = SessionCoordinator::new(
        slices.clone(),
        MockCapture::new(false, false),
        Arc::new(MockScreen::default()),
        Arc::new(SharedRequestBudget::default()),
        silent_model(),
        Arc::new(move |_, _, _| provider.clone()),
    );
    let mut prefs = microphone_only();
    prefs.ai.automatic_answers = false;
    coordinator.start(prefs, String::new(), String::new(), false, false);
    eventually(|| {
        slices
            .session_status
            .borrow()
            .sources
            .get(&AudioSource::LocalUser)
            == Some(&SourceStatus::Running)
    })
    .await;
    let refusals = || slices.session_status.borrow().refusal_revision;
    let before = refusals();
    // One thread refuses requests while this one keeps republishing the
    // status through pause and resume, so the two interleave many times.
    const REFUSED: u64 = 4_000;
    let refusing = {
        let coordinator = coordinator.clone();
        std::thread::spawn(move || {
            for _ in 0..REFUSED {
                coordinator.refuse_answer_request();
                std::thread::yield_now();
            }
        })
    };
    let mut published = 0;
    while !refusing.is_finished() {
        coordinator.pause_or_resume();
        published += 1;
    }
    refusing.join().unwrap();
    assert!(published > 0);
    assert_eq!(refusals(), before + REFUSED);
    coordinator.stop().await;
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
            assert!(slices.answer.borrow().written_summary.is_none());
            events
                .send(Ok(LlmEvent::TextDelta("Решение по отчёту.".into())))
                .await
                .unwrap();
        }
        events.send(Ok(LlmEvent::Completed)).await.unwrap();
        if action == QuickAction::Summary {
            eventually(|| slices.answer.borrow().written_summary.is_some()).await;
        }
    }
    let answer = slices.answer.borrow();
    let summary = answer.written_summary.clone().expect("written summary");
    assert!(summary.period.label().starts_with("00:00–"));
    assert_eq!(summary.text, "Решение по отчёту.");
    drop(answer);
    coordinator.pause_for_system_event().await;
    assert!(slices.answer.borrow().written_summary.is_some());
    coordinator.pause_or_resume_if(true);
    assert!(slices.answer.borrow().written_summary.is_some());
    coordinator.stop().await;
    assert!(slices.answer.borrow().written_summary.is_none());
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

/// A meeting that listens to the microphone and answers only when asked.
async fn listening_session() -> (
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
    preferences.ai.automatic_answers = false;
    coordinator.start(preferences, String::new(), String::new(), false, false);
    let slices = coordinator.slices.clone();
    eventually(|| {
        let status = slices.session_status.borrow();
        [AudioSource::LocalUser, AudioSource::SystemAudio]
            .iter()
            .all(|source| status.sources.get(source) == Some(&SourceStatus::Running))
    })
    .await;
    (coordinator, requests)
}

/// Deliver the next wording of a segment the way a recognizer does.
fn hear(
    coordinator: &SessionCoordinator,
    segment: &mut TranscriptSegment,
    text: &str,
    finality: TranscriptFinality,
) {
    segment.revision += 1;
    segment.text = text.into();
    segment.finality = finality;
    coordinator.receive_event(
        TranscriptEvent::Upsert(segment.clone()),
        segment.source,
        coordinator.active_epoch(),
        segment.stream_epoch,
    );
}

fn live_segment(coordinator: &SessionCoordinator, source: AudioSource) -> TranscriptSegment {
    TranscriptSegment {
        revision: 0,
        ..final_segment(source, coordinator.current_source_epoch(source), 1, "")
    }
}

#[tokio::test]
async fn a_question_asked_while_someone_speaks_is_answered() {
    use TranscriptFinality::{Final, Partial};
    let (coordinator, mut requests) = listening_session().await;
    let answers = &coordinator.slices.answer;
    let refusals = coordinator.slices.session_status.borrow().refusal_revision;
    let mut earlier = live_segment(&coordinator, AudioSource::SystemAudio);
    earlier.sequence = 0;
    earlier.start_time = 0.0;
    earlier.end_time = 0.5;
    hear(&coordinator, &mut earlier, "The launch is in May.", Final);
    let mut live = live_segment(&coordinator, AudioSource::LocalUser);
    hear(&coordinator, &mut live, "So the budget for the", Partial);
    coordinator.answer_now("What is the budget?", false, false);
    let (first, first_events) = next_request(&mut requests).await;
    let id = GenerationId::from_uuid(first.diagnostic_request_id);
    assert!(first.selected_context.contains("So the budget for the"));

    // The recognizer hears more and changes its mind about the words.
    hear(&coordinator, &mut live, "So their budget is forty", Partial);
    let (second, events) = next_request(&mut requests).await;
    assert!(first_events.is_closed());
    // It is the same answer, now on words that will not change under it.
    assert_eq!(second.diagnostic_request_id, first.diagnostic_request_id);
    assert!(second.selected_context.contains("The launch is in May."));
    assert!(!second.selected_context.contains("So their budget"));
    assert!(!second.selected_context.contains("So the budget"));
    assert!(second
        .selected_context
        .ends_with("Current question:\nWhat is the budget?"));
    assert_eq!(answers.borrow().controls.stop, Some(id));
    // The reason stays on screen until the new answer has words of its own.
    assert_eq!(
        answers.borrow().diagnostics.status,
        "Selected conversation was corrected · answering again"
    );

    // The speaker goes on and finishes. The answer arrives all the same.
    hear(&coordinator, &mut live, "So there is a budget of", Partial);
    hear(&coordinator, &mut live, "There is a budget of 40.", Final);
    events
        .send(Ok(LlmEvent::TextDelta("Forty.".into())))
        .await
        .unwrap();
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| answers.borrow().diagnostics.status == "Completed").await;
    let answer = answers.borrow().clone();
    let displayed = answer.presentation.displayed().unwrap();
    assert_eq!(displayed.id(), id);
    assert_eq!(displayed.text, "Forty.");
    assert_eq!(displayed.lifecycle, AnswerLifecycle::Completed);
    assert!(answer.can_detail());
    assert!(requests.try_recv().is_err());
    assert_eq!(
        coordinator.slices.session_status.borrow().refusal_revision,
        refusals
    );
    coordinator.stop().await;
}

#[tokio::test]
async fn a_speaker_who_goes_on_does_not_restart_the_answer() {
    use TranscriptFinality::{Final, Partial};
    let (coordinator, mut requests) = listening_session().await;
    let answers = &coordinator.slices.answer;
    let mut live = live_segment(&coordinator, AudioSource::LocalUser);
    hear(&coordinator, &mut live, "The budget is", Partial);
    coordinator.answer_now("Summarize this", false, false);
    let (_, events) = next_request(&mut requests).await;
    events
        .send(Ok(LlmEvent::TextDelta("It is ".into())))
        .await
        .unwrap();
    eventually(|| answers.borrow().diagnostics.status == "Streaming").await;
    hear(&coordinator, &mut live, "The budget is about", Partial);
    hear(&coordinator, &mut live, "The budget is about forty.", Final);
    events
        .send(Ok(LlmEvent::TextDelta("open.".into())))
        .await
        .unwrap();
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| answers.borrow().diagnostics.status == "Completed").await;
    let answer = answers.borrow().clone();
    assert_eq!(answer.presentation.displayed().unwrap().text, "It is open.");
    assert!(requests.try_recv().is_err());
    coordinator.stop().await;
}

#[tokio::test]
async fn an_automatic_answer_still_ends_when_its_live_words_are_finalized_differently() {
    let (provider, mut requests) = ControlledProvider::new();
    let (coordinator, slices, conversation) =
        generation_fixture(provider, Arc::new(MockScreen::default()));
    let epoch = SessionEpoch::new(1);
    let question = conversation
        .lock()
        .apply(
            TranscriptEvent::Upsert(final_segment(
                AudioSource::SystemAudio,
                SourceEpoch::default(),
                1,
                "Should we retry failed requests?",
            )),
            epoch,
            3.0,
        )
        .new_question
        .expect("question");
    let mut live = final_segment(
        AudioSource::LocalUser,
        SourceEpoch::default(),
        3,
        "Well I think",
    );
    live.finality = TranscriptFinality::Partial;
    conversation
        .lock()
        .apply(TranscriptEvent::Upsert(live.clone()), epoch, 3.2);
    coordinator.request(question, false, false, false);
    let (request, events) = next_request(&mut requests).await;
    assert!(request.selected_context.contains("Well I think"));
    live.revision += 1;
    live.text = "Well I think we should.".into();
    live.finality = TranscriptFinality::Final;
    let update = conversation
        .lock()
        .apply(TranscriptEvent::Finalize(live), epoch, 4.0);
    coordinator.context_invalidated(update.invalidated_context_id.expect("strict evidence"));
    eventually(|| events.is_closed()).await;
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert!(requests.try_recv().is_err());
    let answer = slices.answer.borrow().clone();
    assert_eq!(
        answer.presentation.displayed().unwrap().lifecycle,
        AnswerLifecycle::Cancelled
    );
    assert!(answer.diagnostics.status.contains("corrected"));
    assert_eq!(answer.controls.retry, None);
    coordinator.stop().await;
}

#[tokio::test]
async fn a_question_whose_final_words_are_corrected_twice_explains_itself_and_can_be_retried() {
    use TranscriptFinality::Final;
    let (coordinator, mut requests) = listening_session().await;
    let answers = &coordinator.slices.answer;
    let mut fact = live_segment(&coordinator, AudioSource::SystemAudio);
    hear(&coordinator, &mut fact, "The launch is in May.", Final);
    coordinator.answer_now("When is the launch?", false, false);
    let (first, _) = next_request(&mut requests).await;
    let id = GenerationId::from_uuid(first.diagnostic_request_id);
    hear(&coordinator, &mut fact, "The launch is in June.", Final);
    let (second, events) = next_request(&mut requests).await;
    assert!(second.selected_context.contains("in June"));
    events
        .send(Ok(LlmEvent::TextDelta("June, but".into())))
        .await
        .unwrap();
    // Text not yet shown must not surface once its evidence is withdrawn.
    hear(&coordinator, &mut fact, "The launch is in July.", Final);
    {
        let answer = answers.borrow();
        let displayed = answer.presentation.displayed().unwrap();
        assert_eq!(displayed.id(), id);
        let error = displayed.error.as_ref().expect("explained refusal");
        assert_eq!(error.user_action, CONVERSATION_CHANGED);
        assert_eq!(answer.diagnostics.status, CONVERSATION_CHANGED);
        assert_eq!(answer.controls.stop, None);
        assert_eq!(answer.controls.retry, Some(AnswerRetry::Text(id)));
    }
    eventually(|| events.is_closed()).await;
    assert!(requests.try_recv().is_err());

    // Try again asks about the conversation as it now stands.
    assert!(coordinator.retry_answer(id, None));
    let (retry, _events) = next_request(&mut requests).await;
    assert_ne!(retry.diagnostic_request_id, first.diagnostic_request_id);
    assert!(retry.selected_context.contains("in July"));
    assert!(!retry.selected_context.contains("in June"));
    coordinator.stop().await;
}

#[tokio::test]
async fn a_hint_survives_the_speaker_going_on_after_the_question() {
    use TranscriptFinality::Final;
    let (coordinator, mut requests) = listening_session().await;
    let answers = &coordinator.slices.answer;
    let source = AudioSource::SystemAudio;
    let mut asked = live_segment(&coordinator, source);
    asked.start_time = 0.000_001;
    asked.end_time = 0.000_002;
    let question = "Which dashboard should we review first?";
    hear(&coordinator, &mut asked, question, Final);
    let last_question = || coordinator.slices.transcript.borrow().last_question.clone();
    eventually(|| last_question().is_some()).await;
    coordinator.quick_action(QuickAction::Hint);
    let (request, events) = next_request(&mut requests).await;
    assert!(request.selected_context.ends_with(question));

    // The same turn goes on, so the detected question is replaced.
    let mut more = live_segment(&coordinator, source);
    more.sequence = 2;
    more.start_time = 0.000_003;
    more.end_time = 0.000_004;
    hear(&coordinator, &mut more, "I have an hour.", Final);
    eventually(|| last_question().is_none_or(|asked| asked.text != question)).await;
    assert!(!events.is_closed());
    events
        .send(Ok(LlmEvent::TextDelta("The sales one.".into())))
        .await
        .unwrap();
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| answers.borrow().diagnostics.status == "Completed").await;
    assert!(answers.borrow().can_detail());

    // A correction of the question itself starts the answer over, and the
    // next request asks about the conversation instead of the old words.
    coordinator.quick_action(QuickAction::Hint);
    let (_, _events) = next_request(&mut requests).await;
    hear(
        &coordinator,
        &mut asked,
        "We reviewed the dashboard.",
        Final,
    );
    let (renewed, events) = next_request(&mut requests).await;
    assert!(!renewed.selected_context.contains("Which dashboard"));
    assert!(renewed
        .selected_context
        .contains("We reviewed the dashboard."));
    assert!(renewed
        .selected_context
        .ends_with("Current question:\nAnswer the current conversation question."));
    events
        .send(Ok(LlmEvent::TextDelta("Nothing is open.".into())))
        .await
        .unwrap();
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| answers.borrow().diagnostics.status == "Completed").await;
    coordinator.stop().await;
}

#[tokio::test]
async fn a_detailed_answer_waiting_for_the_provider_takes_the_corrected_words() {
    use TranscriptFinality::Final;
    let (provider, mut requests) = ControlledProvider::new();
    let coordinator = session_fixture(
        MockCapture::new(false, false),
        Arc::new(DisabledScreenCapture::default()),
        provider.clone(),
        silent_model(),
    );
    let mut preferences = microphone_only();
    preferences.ai.automatic_answers = false;
    coordinator.start(preferences, String::new(), String::new(), false, false);
    let slices = coordinator.slices.clone();
    let source = AudioSource::LocalUser;
    eventually(|| {
        slices.session_status.borrow().sources.get(&source) == Some(&SourceStatus::Running)
    })
    .await;
    let mut fact = live_segment(&coordinator, source);
    hear(&coordinator, &mut fact, "The launch is in May.", Final);
    coordinator.answer_now("When is the launch?", false, false);
    let (first, events) = next_request(&mut requests).await;
    let cleanup = Gate::new();
    *provider.hold_cleanup.lock() = Some(cleanup.clone());
    events
        .send(Ok(LlmEvent::TextDelta("May.".into())))
        .await
        .unwrap();
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    cleanup.wait_until_entered().await;
    let id = GenerationId::from_uuid(first.diagnostic_request_id);
    assert!(coordinator.edit_displayed_answer(id, AnswerEdit::Detailed));
    hear(&coordinator, &mut fact, "The launch is in June.", Final);
    assert_eq!(
        slices.answer.borrow().diagnostics.status,
        "Preparing context"
    );
    cleanup.open();
    let (detail, _events) = next_request(&mut requests).await;
    assert!(detail.detailed);
    assert!(detail.selected_context.contains("in June"));
    assert!(!detail.selected_context.contains("in May"));
    assert!(detail.trusted_instructions.ends_with(
        "expand the answer with relevant reasoning and concrete examples where supported."
    ));
    coordinator.stop().await;
}

#[tokio::test]
async fn a_screen_question_rests_on_finalized_words_and_never_sends_its_frame_twice() {
    let (provider, mut requests) = ControlledProvider::new();
    let native = Arc::new(MockScreen::default());
    let (coordinator, slices, conversation) = generation_fixture(provider, native.clone());
    let epoch = SessionEpoch::new(1);
    let apply = |segment: &TranscriptSegment, now| {
        conversation
            .lock()
            .apply(TranscriptEvent::Upsert(segment.clone()), epoch, now)
    };
    let source = AudioSource::SystemAudio;
    let mut settled = final_segment(source, SourceEpoch::default(), 1, "The chart shows May.");
    let mut live = final_segment(source, SourceEpoch::default(), 2, "And the budget");
    live.finality = TranscriptFinality::Partial;
    live.start_time = 1.2;
    apply(&settled, 2.0);
    apply(&live, 2.1);
    coordinator.prepare_screen_selection(screen("fixture"));
    grant_screen(&coordinator, ScreenContextMode::Manual);
    coordinator.request(QuestionState::manual("Explain this"), true, true, false);
    let (request, events) = next_request(&mut requests).await;
    assert!(request.image.is_some());
    assert!(request.selected_context.contains("The chart shows May."));
    assert!(!request.selected_context.contains("And the budget"));
    live.revision += 1;
    live.text = "And a budget".into();
    assert_eq!(apply(&live, 2.3).invalidated_context_id, None);
    assert!(!events.is_closed());

    settled.revision += 1;
    settled.text = "The chart shows June.".into();
    let update = apply(&settled, 2.4);
    coordinator.context_invalidated(update.invalidated_context_id.unwrap());
    let id = GenerationId::from_uuid(request.diagnostic_request_id);
    {
        let answer = slices.answer.borrow();
        assert_eq!(answer.diagnostics.status, CONVERSATION_CHANGED);
        assert_eq!(answer.controls.retry, Some(AnswerRetry::Screen(id)));
    }
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert!(requests.try_recv().is_err());
    assert_eq!(native.captures.load(Ordering::Relaxed), 1);
    coordinator.stop().await;
}

#[tokio::test]
async fn an_answer_that_starts_over_can_be_stopped_before_the_provider_is_free() {
    use TranscriptFinality::Partial;
    let (provider, mut requests) = ControlledProvider::new();
    let coordinator = session_fixture(
        MockCapture::new(false, false),
        Arc::new(DisabledScreenCapture::default()),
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
    let slices = coordinator.slices.clone();
    let source = AudioSource::LocalUser;
    eventually(|| {
        slices.session_status.borrow().sources.get(&source) == Some(&SourceStatus::Running)
    })
    .await;
    let mut live = live_segment(&coordinator, source);
    hear(&coordinator, &mut live, "So the budget for the", Partial);
    coordinator.answer_now("What is the budget?", false, false);
    let (first, events) = next_request(&mut requests).await;
    let id = GenerationId::from_uuid(first.diagnostic_request_id);
    events
        .send(Ok(LlmEvent::TextDelta("From withdrawn words".into())))
        .await
        .unwrap();
    eventually(|| slices.answer.borrow().diagnostics.status == "Streaming").await;
    let cleanup = Gate::new();
    *provider.hold_cleanup.lock() = Some(cleanup.clone());
    hear(&coordinator, &mut live, "So their budget is", Partial);
    cleanup.wait_until_entered().await;
    {
        // Progress stays visible, and nothing written from the old words does.
        let answer = slices.answer.borrow();
        let displayed = answer.presentation.displayed().unwrap();
        assert_eq!(displayed.lifecycle, AnswerLifecycle::Waiting);
        assert!(displayed.text.is_empty());
        assert!(answer.diagnostics.status.ends_with("answering again"));
        assert_eq!(answer.controls.stop, Some(id));
    }
    assert!(coordinator.stop_answer(id));
    cleanup.open();
    eventually(|| coordinator.slices.answer.borrow().controls.retry == Some(AnswerRetry::Text(id)))
        .await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(requests.try_recv().is_err());
    assert!(coordinator.retry_answer(id, None));
    let (retry, _events) = next_request(&mut requests).await;
    assert!(retry.selected_context.contains("So their budget is"));
    coordinator.stop().await;
}

#[tokio::test]
async fn asking_about_a_first_sentence_that_is_reworded_waits_for_its_end() {
    use TranscriptFinality::{Final, Partial};
    for (hint, ends) in [(false, true), (true, true), (true, false)] {
        let (coordinator, mut requests) = listening_session().await;
        let answers = &coordinator.slices.answer;
        let mut live = live_segment(&coordinator, AudioSource::LocalUser);
        hear(&coordinator, &mut live, "So the budget for the", Partial);
        eventually(|| !coordinator.slices.transcript.borrow().turns.is_empty()).await;
        // Nothing is typed, and no finalized words are left to answer from.
        if hint {
            coordinator.quick_action(QuickAction::Hint);
        } else {
            coordinator.answer_now("", false, false);
        }
        let (first, events) = next_request(&mut requests).await;
        assert!(first.selected_context.contains("So the budget for the"));
        let id = GenerationId::from_uuid(first.diagnostic_request_id);
        hear(&coordinator, &mut live, "So their budget is", Partial);
        eventually(|| events.is_closed()).await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(requests.try_recv().is_err());
        assert!(answers
            .borrow()
            .diagnostics
            .status
            .ends_with("answering again"));
        assert_eq!(answers.borrow().controls.stop, Some(id));
        if ends {
            hear(&coordinator, &mut live, "So their budget is forty.", Final);
            let (second, _events) = next_request(&mut requests).await;
            assert_eq!(second.diagnostic_request_id, first.diagnostic_request_id);
            assert!(second
                .selected_context
                .contains("So their budget is forty."));
            coordinator.stop().await;
            continue;
        }
        // The sentence is withdrawn, so there is nothing left to help with.
        coordinator.receive_event(
            TranscriptEvent::Retract {
                id: live.id,
                source: live.source,
                stream_epoch: live.stream_epoch,
                revision: live.revision + 1,
                sequence: Some(live.sequence),
            },
            live.source,
            coordinator.active_epoch(),
            live.stream_epoch,
        );
        eventually(|| answers.borrow().diagnostics.status == CONVERSATION_CHANGED).await;
        assert_eq!(answers.borrow().controls.retry, Some(AnswerRetry::Text(id)));
        assert!(requests.try_recv().is_err());
        coordinator.stop().await;
    }
}

#[tokio::test]
async fn help_is_there_as_soon_as_the_first_words_are() {
    use TranscriptFinality::Partial;
    let (coordinator, mut requests) = listening_session().await;
    let refusals = || coordinator.slices.session_status.borrow().refusal_revision;
    let before = refusals();
    let mut live = live_segment(&coordinator, AudioSource::SystemAudio);
    hear(&coordinator, &mut live, "So the", Partial);
    coordinator.quick_action(QuickAction::Hint);
    assert_eq!(refusals(), before + 1, "two words are not a conversation");
    hear(&coordinator, &mut live, "So the launch moved", Partial);
    for action in [QuickAction::Hint, QuickAction::Say, QuickAction::Clarify] {
        coordinator.quick_action(action);
        let (request, events) = next_request(&mut requests).await;
        assert!(request.selected_context.contains("So the launch moved"));
        events.send(Ok(LlmEvent::Completed)).await.unwrap();
    }
    assert_eq!(refusals(), before + 1);
    // People keep a summary, so it waits for words that will not change.
    coordinator.quick_action(QuickAction::Summary);
    assert_eq!(refusals(), before + 2);
    assert!(requests.try_recv().is_err());
    coordinator.stop().await;
}

const DASHBOARD: &str = "Which dashboard should we review first?";

/// Say the question every case below corrects, and wait until it is heard.
async fn ask_about_the_dashboard(coordinator: &SessionCoordinator) -> TranscriptSegment {
    let mut asked = live_segment(coordinator, AudioSource::SystemAudio);
    asked.start_time = 0.000_001;
    asked.end_time = 0.000_002;
    hear(
        coordinator,
        &mut asked,
        DASHBOARD,
        TranscriptFinality::Final,
    );
    eventually(|| {
        coordinator
            .slices
            .transcript
            .borrow()
            .last_question
            .is_some()
    })
    .await;
    asked
}

#[tokio::test]
async fn a_hint_that_moved_on_to_the_conversation_outlives_the_question_it_began_with() {
    use TranscriptFinality::Final;
    let (coordinator, mut requests) = listening_session().await;
    let answers = &coordinator.slices.answer;
    let mut asked = ask_about_the_dashboard(&coordinator).await;
    coordinator.quick_action(QuickAction::Hint);
    let (first, _) = next_request(&mut requests).await;
    let id = GenerationId::from_uuid(first.diagnostic_request_id);
    let corrected = "Which report should we review first?";
    hear(&coordinator, &mut asked, corrected, Final);
    let (renewed, events) = next_request(&mut requests).await;
    assert_eq!(renewed.diagnostic_request_id, first.diagnostic_request_id);
    assert!(renewed.selected_context.contains(corrected));

    // The speaker goes on, which replaces the corrected question as well. It
    // keeps the name of the first one, and so does the answer.
    let mut more = live_segment(&coordinator, AudioSource::SystemAudio);
    more.sequence = 2;
    more.start_time = 0.000_003;
    more.end_time = 0.000_004;
    hear(&coordinator, &mut more, "I have an hour.", Final);
    let last_question = coordinator.slices.transcript.borrow().last_question.clone();
    assert!(last_question.is_none_or(|question| question.text != corrected));
    assert_eq!(answers.borrow().controls.stop, Some(id));
    events
        .send(Ok(LlmEvent::TextDelta("The sales one.".into())))
        .await
        .unwrap();
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| answers.borrow().diagnostics.status == "Completed").await;
    let answer = answers.borrow().clone();
    let displayed = answer.presentation.displayed().unwrap();
    assert_eq!(displayed.id(), id);
    assert_eq!(displayed.text, "The sales one.");
    assert_eq!(displayed.lifecycle, AnswerLifecycle::Completed);
    coordinator.stop().await;
}

#[tokio::test]
async fn an_explained_refusal_keeps_its_retry_when_the_question_itself_was_corrected() {
    use TranscriptFinality::Final;
    let (coordinator, mut requests) = listening_session().await;
    let answers = &coordinator.slices.answer;
    let mut fact = live_segment(&coordinator, AudioSource::LocalUser);
    fact.start_time = 0.000_000_1;
    fact.end_time = 0.000_000_2;
    hear(&coordinator, &mut fact, "The launch is in May.", Final);
    let mut asked = ask_about_the_dashboard(&coordinator).await;
    coordinator.quick_action(QuickAction::Hint);
    let (first, _) = next_request(&mut requests).await;
    let id = GenerationId::from_uuid(first.diagnostic_request_id);
    assert!(first.selected_context.contains("in May"));

    // The first correction leaves the question as it was.
    hear(&coordinator, &mut fact, "The launch is in June.", Final);
    let (second, _events) = next_request(&mut requests).await;
    assert!(second.selected_context.contains("in June"));
    assert!(second.selected_context.ends_with(DASHBOARD));

    // The second one withdraws the question in the same update.
    let statement = "We reviewed the dashboard.";
    hear(&coordinator, &mut asked, statement, Final);
    {
        let answer = answers.borrow();
        let displayed = answer.presentation.displayed().unwrap();
        assert_eq!(displayed.id(), id);
        assert_eq!(
            displayed.error.as_ref().unwrap().user_action,
            CONVERSATION_CHANGED
        );
        assert_eq!(answer.diagnostics.status, CONVERSATION_CHANGED);
        assert_eq!(answer.controls.retry, Some(AnswerRetry::Text(id)));
    }
    assert!(coordinator.retry_answer(id, None));
    let (retry, _events) = next_request(&mut requests).await;
    assert!(retry.selected_context.contains(statement));
    assert!(!retry.selected_context.contains(DASHBOARD));
    coordinator.stop().await;
}

#[tokio::test]
async fn an_answer_that_failed_without_text_can_be_retried_on_the_corrected_words() {
    use TranscriptFinality::Final;
    let (coordinator, mut requests) = listening_session().await;
    let answers = &coordinator.slices.answer;
    let mut fact = live_segment(&coordinator, AudioSource::SystemAudio);
    hear(&coordinator, &mut fact, "The launch is in May.", Final);
    coordinator.answer_now("When is the launch?", false, false);
    let (first, events) = next_request(&mut requests).await;
    let id = GenerationId::from_uuid(first.diagnostic_request_id);
    let offline = LlmError::Xai(XaiError::Offline);
    events.send(Err(offline)).await.unwrap();
    let offer = Some(AnswerRetry::Text(id));
    eventually(|| answers.borrow().controls.retry == offer).await;
    let reason = answers.borrow().diagnostics.status.clone();

    // No words were written from the old ones, so nothing is out of date.
    hear(&coordinator, &mut fact, "The launch is in June.", Final);
    assert_eq!(answers.borrow().controls.retry, offer);
    assert_eq!(answers.borrow().diagnostics.status, reason);
    assert!(coordinator.retry_answer(id, None));
    let (retry, _events) = next_request(&mut requests).await;
    assert!(retry.selected_context.contains("in June"));
    assert!(!retry.selected_context.contains("in May"));
    coordinator.stop().await;
}

#[tokio::test]
async fn a_question_corrected_while_its_request_starts_is_not_answered_in_its_old_words() {
    let (provider, mut requests) = ControlledProvider::new();
    let (coordinator, slices, conversation) =
        generation_fixture(provider, Arc::new(MockScreen::default()));
    let epoch = SessionEpoch::new(1);
    let source = AudioSource::SystemAudio;
    let mut asked = final_segment(source, SourceEpoch::default(), 1, DASHBOARD);
    let question = conversation
        .lock()
        .apply(TranscriptEvent::Upsert(asked.clone()), epoch, 3.0)
        .new_question
        .expect("question");
    let id = question.id;
    asked.revision += 1;
    asked.text = "We reviewed the dashboard.".into();
    // The conversation takes the correction before the answers hear of it.
    let update = conversation
        .lock()
        .apply(TranscriptEvent::Upsert(asked), epoch, 4.0);
    assert!(update.invalidated_question_ids.contains(&id));
    coordinator.request(question, true, false, false);
    let (request, events) = next_request(&mut requests).await;
    assert!(!request.selected_context.contains(DASHBOARD));
    assert!(request
        .selected_context
        .contains("We reviewed the dashboard."));
    coordinator.question_invalidated(id);
    events
        .send(Ok(LlmEvent::TextDelta("Nothing is open.".into())))
        .await
        .unwrap();
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| slices.answer.borrow().diagnostics.status == "Completed").await;
    assert!(requests.try_recv().is_err());
    coordinator.stop().await;
}

#[tokio::test]
async fn follow_ups_never_see_an_answer_to_earlier_words_of_the_question() {
    for goes_on in [false, true] {
        let (provider, mut requests) = ControlledProvider::new();
        let (coordinator, slices, conversation) =
            generation_fixture(provider, Arc::new(MockScreen::default()));
        let source = AudioSource::SystemAudio;
        let hear = |sequence, start_time, text: &str, now| {
            let segment = TranscriptSegment {
                start_time,
                end_time: start_time + 0.1,
                ..final_segment(source, SourceEpoch::default(), sequence, text)
            };
            let event = TranscriptEvent::Upsert(segment);
            let update = conversation.lock().apply(event, SessionEpoch::new(1), now);
            assert_eq!(update.invalidated_context_id, None);
            for id in &update.invalidated_question_ids {
                coordinator.question_invalidated(*id);
            }
            update.new_question
        };
        let question = hear(1, 1.0, DASHBOARD, 3.0).expect("question");
        coordinator.request(question.clone(), true, false, false);
        let (_, events) = next_request(&mut requests).await;
        if goes_on {
            let replaced = hear(2, 1.2, "Or the sales report?", 4.0).expect("longer question");
            assert_eq!(replaced.id, question.id);
        }
        events
            .send(Ok(LlmEvent::TextDelta("Start with uptime.".into())))
            .await
            .unwrap();
        events.send(Ok(LlmEvent::Completed)).await.unwrap();
        eventually(|| slices.answer.borrow().diagnostics.status == "Completed").await;

        let follow_up = hear(3, 8.0, "Why?", 10.0).expect("follow-up");
        assert_eq!(follow_up.related_prior_question, Some(question.id));
        coordinator.request(follow_up, true, false, false);
        let (request, _events) = next_request(&mut requests).await;
        assert_eq!(
            request.selected_context.contains("Start with uptime."),
            !goes_on
        );
        coordinator.stop().await;
    }
}

#[tokio::test]
async fn a_pinned_part_of_an_answer_keeps_its_name_when_the_answer_starts_over() {
    use TranscriptFinality::Final;
    let (coordinator, mut requests) = listening_session().await;
    let answers = &coordinator.slices.answer;
    let mut fact = live_segment(&coordinator, AudioSource::SystemAudio);
    hear(&coordinator, &mut fact, "The launch is in May.", Final);
    coordinator.answer_now("When is the launch?", false, false);
    let (first, events) = next_request(&mut requests).await;
    let pinned = GenerationId::from_uuid(first.diagnostic_request_id);
    events
        .send(Ok(LlmEvent::TextDelta("In May, which".into())))
        .await
        .unwrap();
    eventually(|| answers.borrow().diagnostics.status == "Streaming").await;
    assert!(coordinator.edit_displayed_answer(pinned, AnswerEdit::Freeze));

    hear(&coordinator, &mut fact, "The launch is in June.", Final);
    let (second, events) = next_request(&mut requests).await;
    assert!(second.selected_context.contains("in June"));
    let renewed = GenerationId::from_uuid(second.diagnostic_request_id);
    {
        // The pinned words stay as they were and have ended. Stop belongs to
        // the answer behind them, so the two cannot share one name.
        let answer = answers.borrow();
        let displayed = answer.presentation.displayed().unwrap();
        assert_eq!(displayed.id(), pinned);
        assert_eq!(displayed.text, "In May, which");
        assert_eq!(displayed.lifecycle, AnswerLifecycle::Cancelled);
        assert_ne!(renewed, pinned);
        assert_eq!(answer.controls.stop, Some(renewed));
        assert_eq!(
            answer.presentation.latest_replacement().unwrap().id(),
            renewed
        );
    }
    events
        .send(Ok(LlmEvent::TextDelta("In June.".into())))
        .await
        .unwrap();
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| answers.borrow().diagnostics.status == "Completed").await;
    assert!(answers.borrow().controls.new_answer_available);
    assert!(coordinator.edit_displayed_answer(pinned, AnswerEdit::Unfreeze));
    let answer = answers.borrow().clone();
    let displayed = answer.presentation.displayed().unwrap();
    assert_eq!(displayed.id(), renewed);
    assert_eq!(displayed.text, "In June.");
    assert!(answer.can_detail());
    coordinator.stop().await;
}
