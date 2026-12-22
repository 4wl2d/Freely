use crate::*;

#[tokio::test]
async fn pausing_the_last_healthy_input_is_independent_of_when_the_other_failed() {
    for fail_at_start in [true, false] {
        let capture = MockCapture::new(false, fail_at_start);
        let (provider, mut requests) = ControlledProvider::new();
        let coordinator = session_fixture(
            capture.clone(),
            Arc::new(DisabledScreenCapture::default()),
            provider,
            silent_model(),
        );
        let mut preferences = microphone_only();
        preferences.audio.system_audio_enabled = true;
        preferences.audio.system_scope = SystemAudioScope::AllSystemAudio;
        coordinator.start(preferences, String::new(), String::new(), false, false);
        eventually(|| coordinator.phase() == SessionPhase::Running).await;
        let status = &coordinator.slices.session_status;
        if !fail_at_start {
            capture
                .sys_ingress
                .lock()
                .as_ref()
                .unwrap()
                .fail("output lost");
        }
        eventually(|| {
            matches!(
                status.borrow().sources[&AudioSource::SystemAudio],
                SourceStatus::Failed(_)
            )
        })
        .await;
        coordinator.answer_now("What changed?", false, false);
        let (_, events) = next_request(&mut requests).await;
        coordinator.toggle_source_if(AudioSource::LocalUser, false);
        assert_eq!(coordinator.phase(), SessionPhase::Paused);
        eventually(|| events.is_closed()).await;

        capture.sys_fail.store(false, Ordering::Release);
        coordinator.pause_or_resume_if(true);
        eventually(|| status.borrow().sources[&AudioSource::SystemAudio] == SourceStatus::Running)
            .await;
        assert_eq!(
            status.borrow().sources[&AudioSource::LocalUser],
            SourceStatus::Paused
        );
        assert_eq!(capture.mic_starts.lock().len(), 1);
        coordinator.stop().await;
    }
}

#[tokio::test]
async fn pausing_keeps_the_words_on_screen_and_the_retry_that_rests_on_them() {
    let (provider, mut requests) = ControlledProvider::new();
    let coordinator = session_fixture(
        MockCapture::new(false, false),
        Arc::new(DisabledScreenCapture::default()),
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
    let source = AudioSource::LocalUser;
    let stream = coordinator.current_source_epoch(source);
    let epoch = coordinator.active_epoch();
    let mut partial = final_segment(source, stream, 2, "Unconfirmed wording");
    partial.finality = TranscriptFinality::Partial;
    for segment in [
        final_segment(source, stream, 1, "Committed text"),
        partial.clone(),
    ] {
        coordinator.receive_event(TranscriptEvent::Insert(segment), source, epoch, stream);
    }
    coordinator.answer_now("Summarize this exchange", false, false);
    let (first, events) = next_request(&mut requests).await;
    assert!(first.selected_context.contains("Unconfirmed wording"));
    let generation = GenerationId::from_uuid(first.diagnostic_request_id);
    coordinator.pause_for_system_event().await;
    eventually(|| events.is_closed()).await;
    // The recognizer finishes the sentence too late to be heard.
    partial.finality = TranscriptFinality::Final;
    partial.revision += 2;
    partial.text = "Late wording".into();
    coordinator.receive_event(TranscriptEvent::Finalize(partial), source, epoch, stream);
    {
        let transcript = coordinator.slices.transcript.borrow();
        assert_eq!(transcript.segments.len(), 2);
        assert!(transcript
            .segments
            .iter()
            .all(|segment| segment.finality == TranscriptFinality::Final));
        assert_eq!(transcript.turns.len(), 1);
        assert_eq!(
            transcript.turns[0].text,
            "Committed text Unconfirmed wording"
        );
    }
    assert_eq!(
        coordinator.slices.answer.borrow().controls.retry,
        Some(AnswerRetry::Text(generation))
    );
    coordinator.pause_or_resume_if(true);
    assert!(coordinator.retry_answer(generation, None));
    let (again, _) = next_request(&mut requests).await;
    assert_eq!(again.selected_context, first.selected_context);
    coordinator.stop().await;
}

#[tokio::test]
async fn global_resume_preserves_each_individual_pause_through_repeated_interruptions() {
    for paused in AudioSource::ALL {
        let capture = MockCapture::new(false, false);
        let coordinator = transcription_fixture(capture.clone(), silent_model());
        let mut preferences = microphone_only();
        preferences.audio.system_audio_enabled = true;
        preferences.audio.system_scope = SystemAudioScope::AllSystemAudio;
        coordinator.start(preferences, String::new(), String::new(), true, false);
        eventually(|| coordinator.phase() == SessionPhase::Running).await;
        coordinator.toggle_source(paused);
        let other = if paused == AudioSource::LocalUser {
            AudioSource::SystemAudio
        } else {
            AudioSource::LocalUser
        };
        let status = &coordinator.slices.session_status;
        for system in [false, true] {
            if system {
                coordinator.pause_for_system_event().await;
                coordinator.pause_for_system_event().await;
            } else {
                coordinator.pause_or_resume_if(false);
            }
            assert_eq!(coordinator.phase(), SessionPhase::Paused);
            coordinator.pause_or_resume_if(true);
            eventually(|| status.borrow().sources[&other] == SourceStatus::Running).await;
            assert_eq!(status.borrow().sources[&paused], SourceStatus::Paused);
        }
        assert_eq!(
            capture.mic_starts.lock().len(),
            if paused == AudioSource::LocalUser {
                1
            } else {
                3
            }
        );
        assert_eq!(
            capture.sys_starts.lock().len(),
            if paused == AudioSource::SystemAudio {
                1
            } else {
                3
            }
        );
        coordinator.stop().await;
    }
}

#[tokio::test]
async fn interrupted_recovery_retries_a_failed_source_without_unmuting_the_other() {
    let capture = MockCapture::new(false, false);
    let coordinator = transcription_fixture(capture.clone(), silent_model());
    let mut preferences = microphone_only();
    preferences.audio.system_audio_enabled = true;
    preferences.audio.system_scope = SystemAudioScope::AllSystemAudio;
    coordinator.start(preferences, String::new(), String::new(), true, false);
    eventually(|| coordinator.phase() == SessionPhase::Running).await;
    coordinator.toggle_source(AudioSource::LocalUser);
    capture
        .sys_ingress
        .lock()
        .as_ref()
        .unwrap()
        .fail("output lost");
    eventually(|| coordinator.phase() == SessionPhase::Recovering).await;
    coordinator.pause_for_system_event().await;
    coordinator.pause_or_resume_if(true);
    let status = &coordinator.slices.session_status;
    eventually(|| status.borrow().sources[&AudioSource::SystemAudio] == SourceStatus::Running)
        .await;
    assert_eq!(capture.sys_starts.lock().len(), 2);
    assert_eq!(capture.mic_starts.lock().len(), 1);
    assert_eq!(
        status.borrow().sources[&AudioSource::LocalUser],
        SourceStatus::Paused
    );
    coordinator.stop().await;
}

#[tokio::test]
async fn individual_controls_reject_duplicates_and_cannot_override_a_system_pause() {
    let capture = MockCapture::new(false, false);
    let coordinator = transcription_fixture(capture.clone(), silent_model());
    coordinator.start(microphone_only(), String::new(), String::new(), true, false);
    eventually(|| coordinator.phase() == SessionPhase::Running).await;
    let mic = AudioSource::LocalUser;
    coordinator.toggle_source_if(AudioSource::SystemAudio, true);
    coordinator.toggle_source_if(mic, false);
    coordinator.toggle_source_if(mic, false);
    assert_eq!(coordinator.phase(), SessionPhase::Paused);
    coordinator.toggle_source_if(mic, true);
    eventually(|| capture.mic_starts.lock().len() == 2).await;
    coordinator.toggle_source_if(mic, true);
    assert_eq!(coordinator.phase(), SessionPhase::Running);
    coordinator.pause_for_system_event().await;
    coordinator.toggle_source_if(mic, true);
    assert_eq!(coordinator.phase(), SessionPhase::Paused);
    assert!(capture.mic_ingress.lock().is_none());
    assert!(capture.sys_starts.lock().is_empty());
    coordinator.stop().await;
}

#[tokio::test]
async fn system_pause_closes_the_current_input_and_answer_until_explicit_resume() {
    let capture = MockCapture::new(false, false);
    let (provider, mut requests) = ControlledProvider::new();
    let coordinator = session_fixture(
        Arc::clone(&capture),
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
    let ingress = capture.mic_ingress.lock().clone().unwrap();
    coordinator.answer_now("What is the current topic?", false, false);
    let (_, answer) = next_request(&mut requests).await;

    coordinator.pause_for_system_event().await;
    let status = &coordinator.slices.session_status;
    let stale = status.borrow().interruption_revision;
    coordinator.pause_for_system_event().await;
    let current = status.borrow().interruption_revision;
    assert_ne!(stale, current);
    coordinator.pause_or_resume_if_current(true, stale);
    assert_eq!(coordinator.phase(), SessionPhase::Paused);
    assert!(coordinator.slices.session_status.borrow().system_paused);
    assert!(!ingress.is_accepting());
    assert!(capture.mic_ingress.lock().is_none());
    eventually(|| answer.is_closed()).await;
    coordinator.answer_now("Do not send this while paused", false, false);
    assert!(requests.try_recv().is_err());

    coordinator.pause_or_resume_if(false);
    assert_eq!(coordinator.phase(), SessionPhase::Paused);
    assert!(capture.mic_ingress.lock().is_none());
    coordinator.pause_or_resume_if_current(true, current);
    eventually(|| capture.mic_ingress.lock().is_some()).await;
    assert!(!coordinator.slices.session_status.borrow().system_paused);
    coordinator.toggle_source_if_current(AudioSource::LocalUser, false, stale);
    assert_eq!(coordinator.phase(), SessionPhase::Running);
    assert!(requests.try_recv().is_err());

    coordinator.pause_for_system_event().await;
    assert!(coordinator.slices.session_status.borrow().system_paused);
    assert!(capture.mic_ingress.lock().is_none());
    coordinator.toggle_source(AudioSource::LocalUser);
    eventually(|| capture.mic_ingress.lock().is_some()).await;
    assert!(!coordinator.slices.session_status.borrow().system_paused);

    coordinator.stop().await;
}
