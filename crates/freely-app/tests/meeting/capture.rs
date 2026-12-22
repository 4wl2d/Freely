use crate::*;

#[cfg(feature = "speech-benchmark")]
#[tokio::test]
async fn benchmark_observer_receives_only_accepted_transcript_events() {
    let coordinator = transcription_fixture(MockCapture::new(false, false), silent_model());
    let (accepted, mut observations) = mpsc::unbounded_channel();
    assert!(
        coordinator.set_benchmark_transcript_observer(Arc::new(move |event, accepted_at| {
            accepted.send((event, accepted_at)).unwrap();
        }))
    );
    coordinator.start(microphone_only(), String::new(), String::new(), true, false);
    eventually(|| coordinator.phase() == SessionPhase::Running).await;

    let source = AudioSource::LocalUser;
    let stream = coordinator.current_source_epoch(source);
    let mut segment = final_segment(source, stream, 1, "Benchmark transcript");
    segment.start_time = 0.0;
    segment.end_time = 0.000_001;
    let event = TranscriptEvent::Upsert(segment.clone());
    let epoch = coordinator.active_epoch();
    let submitted = freely_audio::monotonic_uptime_seconds();
    coordinator.receive_event(event.clone(), source, epoch, stream);
    coordinator.receive_event(event, source, epoch, stream);
    let (observed, accepted_at) = observations.try_recv().unwrap();
    assert!(matches!(observed, TranscriptEvent::Upsert(value) if value == segment));
    assert!(submitted <= accepted_at && accepted_at <= freely_audio::monotonic_uptime_seconds());
    assert!(observations.try_recv().is_err());

    coordinator.stop().await;
}

#[tokio::test]
async fn session_coordinator_independent_source_failure_and_narrow_slice_isolation() {
    let coordinator = transcription_fixture(MockCapture::new(false, true), silent_model());
    let answer_rx = coordinator.slices.subscribe_answer();
    let metrics_rx = coordinator.slices.subscribe_source_metrics();
    let mut prefs = AppPreferences::default();
    prefs.audio.system_scope = SystemAudioScope::AllSystemAudio;
    coordinator.start(prefs, String::new(), String::new(), true, false);
    eventually(|| coordinator.phase() == SessionPhase::Running).await;
    let sources = coordinator.slices.session_status.borrow().sources.clone();
    assert_eq!(sources[&AudioSource::LocalUser], SourceStatus::Running);
    assert!(matches!(
        sources[&AudioSource::SystemAudio],
        SourceStatus::Failed(_)
    ));

    eventually(|| metrics_rx.has_changed().unwrap()).await;
    assert!(!answer_rx.has_changed().unwrap());

    coordinator.stop().await;
    assert_eq!(coordinator.phase(), SessionPhase::Idle);
    assert_eq!(coordinator.owned_task_count(), 0);
}

#[tokio::test]
async fn latest_source_intent_waits_for_old_capture_then_uses_updated_device() {
    let capture = MockCapture::new(false, false);
    let stop = Gate::new();
    *capture.hold_mic_stop.lock() = Some(Arc::clone(&stop));
    let coordinator = transcription_fixture(capture.clone(), silent_model());
    let source = AudioSource::LocalUser;
    let mut preferences = microphone_only();
    preferences.audio.microphone_device_uid = Some("fixture-A".into());
    coordinator.start(
        preferences.clone(),
        String::new(),
        String::new(),
        true,
        false,
    );
    eventually(|| coordinator.phase() == SessionPhase::Running).await;
    let old_epoch = coordinator.current_source_epoch(source);
    let mut next = preferences.audio;
    next.microphone_device_uid = Some("fixture-B".into());
    coordinator.update_source_settings(&next);
    assert_eq!(
        coordinator
            .slices
            .settings
            .borrow()
            .preferences
            .audio
            .microphone_device_uid
            .as_deref(),
        Some("fixture-A")
    );

    coordinator.toggle_source(source);
    stop.wait_until_entered().await;
    let obsolete = final_segment(source, old_epoch, 2, "Stale capture must never appear");
    coordinator.receive_event(
        TranscriptEvent::Upsert(obsolete),
        source,
        coordinator.active_epoch(),
        old_epoch,
    );
    assert!(coordinator.slices.transcript.borrow().segments.is_empty());
    coordinator.update_source_settings(&next);
    coordinator.pause_or_resume();
    assert_eq!(capture.mic_starts.lock().len(), 1);
    stop.open();
    eventually(|| {
        coordinator
            .slices
            .session_status
            .borrow()
            .sources
            .get(&source)
            == Some(&SourceStatus::Running)
    })
    .await;
    assert_eq!(
        &*capture.mic_starts.lock(),
        &[Some("fixture-A".into()), Some("fixture-B".into())]
    );
    assert_ne!(coordinator.current_source_epoch(source), old_epoch);
    assert!(capture.mic_ingress.lock().is_some());
    assert_eq!(coordinator.slices.transcript.borrow().gaps.len(), 1);
    coordinator.stop().await;
}

#[tokio::test]
async fn explicit_microphone_retry_preserves_its_uid_and_the_other_source() {
    let capture = MockCapture::new(false, false);
    let coordinator = transcription_fixture(capture.clone(), silent_model());
    let source = AudioSource::LocalUser;
    let status = &coordinator.slices.session_status;
    let mut preferences = microphone_only();
    preferences.audio.microphone_device_uid = Some("selected-microphone".into());
    preferences.audio.system_audio_enabled = true;
    preferences.audio.system_scope = SystemAudioScope::AllSystemAudio;
    coordinator.start(preferences, String::new(), String::new(), true, false);
    eventually(|| {
        AudioSource::ALL
            .iter()
            .all(|source| status.borrow().sources.get(source) == Some(&SourceStatus::Running))
    })
    .await;

    let microphone = capture.mic_ingress.lock().as_ref().unwrap().clone();
    let system_audio = capture.sys_ingress.lock().as_ref().unwrap().clone();
    for ingress in [&microphone, &system_audio] {
        assert_eq!(ingress.maximum_duration, LOCAL_QUEUE_SECONDS);
    }
    coordinator.resume_failed_source(source);
    microphone.fail("microphone disconnected");
    eventually(|| {
        matches!(
            status.borrow().sources.get(&source),
            Some(SourceStatus::Failed(_))
        )
    })
    .await;
    assert_eq!(
        *capture.mic_starts.lock(),
        [Some("selected-microphone".into())]
    );
    assert_eq!(
        status.borrow().sources.get(&AudioSource::SystemAudio),
        Some(&SourceStatus::Running)
    );

    let revision = status.borrow().interruption_revision;
    let failed_epoch = coordinator.current_source_epoch(source);
    coordinator.resume_failed_source_if_current(source, revision.wrapping_sub(1));
    assert_eq!(coordinator.current_source_epoch(source), failed_epoch);
    coordinator.resume_failed_source_if_current(source, revision);
    coordinator.resume_failed_source_if_current(source, revision);
    eventually(|| status.borrow().sources.get(&source) == Some(&SourceStatus::Running)).await;
    assert_eq!(
        *capture.mic_starts.lock(),
        [
            Some("selected-microphone".into()),
            Some("selected-microphone".into())
        ],
    );
    assert_eq!(capture.sys_starts.lock().len(), 1);
    assert!(Arc::ptr_eq(
        &system_audio,
        capture.sys_ingress.lock().as_ref().unwrap()
    ));
    assert!(!microphone.is_accepting());
    coordinator.stop().await;
}

#[tokio::test]
async fn application_audio_retry_waits_for_release_and_preserves_the_healthy_microphone() {
    let capture = MockCapture::new(false, false);
    let coordinator = transcription_fixture(capture.clone(), silent_model());
    let source = AudioSource::SystemAudio;
    let status = &coordinator.slices.session_status;
    let selected = "C:/meeting/meeting.exe".to_owned();
    let mut preferences = microphone_only();
    preferences.audio.system_audio_enabled = true;
    preferences.audio.system_scope = SystemAudioScope::Application;
    preferences.audio.application_bundle_id = Some(selected.clone());
    coordinator.start(preferences, String::new(), String::new(), true, false);
    eventually(|| {
        AudioSource::ALL
            .iter()
            .all(|source| status.borrow().sources.get(source) == Some(&SourceStatus::Running))
    })
    .await;

    let old = capture.sys_ingress.lock().as_ref().unwrap().clone();
    let mic = capture.mic_ingress.lock().as_ref().unwrap().clone();
    let mic_epoch = coordinator.current_source_epoch(AudioSource::LocalUser);
    let stop_gate = Gate::new();
    *capture.hold_sys_stop.lock() = Some(stop_gate.clone());
    old.fail("selected application exited");
    stop_gate.wait_until_entered().await;
    assert!(matches!(
        status.borrow().sources.get(&source),
        Some(SourceStatus::Failed(_))
    ));
    coordinator.resume_failed_source(source);
    coordinator.resume_failed_source(source);
    assert_eq!(capture.sys_starts.lock().len(), 1);
    assert!(!old.is_accepting());

    stop_gate.open();
    eventually(|| status.borrow().sources.get(&source) == Some(&SourceStatus::Running)).await;
    let expected = SystemAudioSelection::Application {
        bundle_id: selected,
    };
    assert_eq!(*capture.sys_starts.lock(), [expected.clone(), expected]);
    assert_eq!(capture.mic_starts.lock().len(), 1);
    assert_eq!(
        coordinator.current_source_epoch(AudioSource::LocalUser),
        mic_epoch
    );
    assert!(Arc::ptr_eq(
        &mic,
        capture.mic_ingress.lock().as_ref().unwrap()
    ));
    assert!(mic.is_accepting());
    coordinator.stop().await;
}

#[tokio::test]
async fn active_input_levels_follow_their_own_capture_and_clear_on_pause() {
    let capture = MockCapture::new(false, false);
    let coordinator = transcription_fixture(capture.clone(), silent_model());
    let status = &coordinator.slices.session_status;
    assert!(status.borrow().input_levels.is_empty());
    assert!(capture.mic_starts.lock().is_empty());
    assert!(capture.sys_starts.lock().is_empty());

    let mut preferences = microphone_only();
    preferences.audio.system_audio_enabled = true;
    preferences.audio.system_scope = SystemAudioScope::AllSystemAudio;
    coordinator.start(preferences, String::new(), String::new(), true, false);
    eventually(|| coordinator.phase() == SessionPhase::Running).await;
    assert!(status
        .borrow()
        .input_levels
        .contains_key(&AudioSource::SystemAudio));
    capture.mic_ingress.lock().as_ref().unwrap().offer(
        &[0.1; 320],
        16_000.0,
        freely_audio::monotonic_uptime_seconds(),
    );
    eventually(|| {
        status.borrow().input_levels.get(&AudioSource::LocalUser) == Some(&AudioInputLevel::Medium)
    })
    .await;
    assert_ne!(
        status.borrow().input_levels[&AudioSource::SystemAudio],
        AudioInputLevel::Medium,
    );

    coordinator.toggle_source(AudioSource::LocalUser);
    {
        let snapshot = status.borrow();
        assert_eq!(
            snapshot.sources[&AudioSource::LocalUser],
            SourceStatus::Paused
        );
        assert!(!snapshot.input_levels.contains_key(&AudioSource::LocalUser));
        assert!(snapshot
            .input_levels
            .contains_key(&AudioSource::SystemAudio));
    }
    coordinator.stop().await;
    assert!(status.borrow().input_levels.is_empty());
}

#[tokio::test]
async fn successful_capture_acknowledgement_survives_end_and_resets_on_new_start() {
    let capture = MockCapture::new(false, false);
    let coordinator = transcription_fixture(capture.clone(), silent_model());
    for _ in 0..2 {
        let pending_capture = Gate::new();
        *capture.hold_mic_start.lock() = Some(pending_capture.clone());
        coordinator.start(microphone_only(), String::new(), String::new(), true, false);
        pending_capture.wait_until_entered().await;
        assert!(!coordinator.slices.session_status.borrow().capture_started);
        pending_capture.open();
        eventually(|| coordinator.slices.session_status.borrow().capture_started).await;
        coordinator.stop().await;
        let stopped = coordinator.slices.session_status.borrow();
        assert_eq!(stopped.phase, SessionPhase::Idle);
        assert!(stopped.capture_started);
    }
}

#[tokio::test]
async fn missing_application_scope_never_widens_and_recovers_only_after_explicit_change() {
    let capture = MockCapture::new(false, false);
    let coordinator = transcription_fixture(capture.clone(), silent_model());
    let mut preferences = microphone_only();
    preferences.audio.system_audio_enabled = true;
    preferences.audio.system_scope = SystemAudioScope::Application;
    preferences.audio.application_bundle_id = None;
    coordinator.start(
        preferences.clone(),
        String::new(),
        String::new(),
        true,
        false,
    );
    eventually(|| coordinator.phase() == SessionPhase::Running).await;
    assert!(matches!(
        coordinator
            .slices
            .session_status
            .borrow()
            .sources
            .get(&AudioSource::SystemAudio),
        Some(SourceStatus::Failed(_))
    ));
    assert!(capture.sys_starts.lock().is_empty());
    let epoch = coordinator.active_epoch();
    preferences.audio.system_scope = SystemAudioScope::AllSystemAudio;
    coordinator.update_source_settings(&preferences.audio);
    coordinator.toggle_source(AudioSource::SystemAudio);
    eventually(|| {
        coordinator
            .slices
            .session_status
            .borrow()
            .sources
            .get(&AudioSource::SystemAudio)
            == Some(&SourceStatus::Running)
    })
    .await;
    assert_eq!(
        &*capture.sys_starts.lock(),
        &[SystemAudioSelection::AllSystemAudio]
    );
    assert_eq!(coordinator.active_epoch(), epoch);
    assert_eq!(capture.mic_starts.lock().len(), 1);
    coordinator.stop().await;
}
