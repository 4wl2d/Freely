use crate::*;

struct StreamingFixture {
    opened: Semaphore,
    closed: Semaphore,
}

impl StreamingSpeechTranscribing for StreamingFixture {
    fn open(
        &self,
        _source: StreamingSpeechSource,
        io: StreamingSpeechIo,
    ) -> SpeechStreamFuture<'_> {
        Box::pin(async move {
            struct NotifyOnDrop<'a>(&'a Semaphore);
            impl Drop for NotifyOnDrop<'_> {
                fn drop(&mut self) {
                    self.0.add_permits(1);
                }
            }
            let _io = io;
            let _notify_closed = NotifyOnDrop(&self.closed);
            self.opened.add_permits(1);
            std::future::pending().await
        })
    }
}

fn cloud_fixture(
    capture: Arc<MockCapture>,
) -> (
    Arc<SessionCoordinator>,
    Arc<StreamingFixture>,
    CloudSpeechRecipient,
) {
    let coordinator = transcription_fixture(
        capture,
        Arc::new(|_, _, _| panic!("cloud speech must not fall back to a local model")),
    );
    let recognizer = Arc::new(StreamingFixture {
        opened: Semaphore::new(0),
        closed: Semaphore::new(0),
    });
    let recipient = CloudSpeechRecipient {
        provider: "Synthetic speech fixture".into(),
        region: "Test".into(),
        endpoint: "wss://example.invalid/listen".into(),
        model_id: "fixture-model".into(),
    };
    (coordinator, recognizer, recipient)
}

#[tokio::test]
async fn cloud_speech_grant_matches_sources_and_revocation_closes_transport_without_fallback() {
    let capture = MockCapture::new(false, false);
    let (coordinator, recognizer, recipient) = cloud_fixture(capture.clone());
    let mut prefs = AppPreferences::default();
    prefs.audio.microphone_device_uid = Some("approved-mic".into());
    prefs.audio.system_audio_enabled = false;
    let mut changed = prefs.clone();
    changed.audio.microphone_device_uid = Some("different-mic".into());
    changed.audio.system_audio_enabled = true;
    changed.audio.system_scope = SystemAudioScope::AllSystemAudio;
    let unmodified_grant = || {
        CloudSpeechRoute::new(recipient.clone(), recognizer.clone()).confirm(prefs.audio.clone())
    };

    assert!(!coordinator.start_with_cloud_speech(
        changed.clone(),
        String::new(),
        String::new(),
        true,
        false,
        unmodified_grant(),
    ));
    assert_eq!(coordinator.phase(), SessionPhase::Idle);
    assert!(capture.mic_starts.lock().is_empty());

    assert!(coordinator.start_with_cloud_speech(
        prefs.clone(),
        String::new(),
        String::new(),
        true,
        false,
        unmodified_grant(),
    ));
    tokio::time::timeout(Duration::from_secs(1), recognizer.opened.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    assert!(coordinator.cloud_speech_active());
    assert_eq!(coordinator.cloud_speech_recipient(), Some(recipient));
    coordinator.update_source_settings(&changed.audio);
    coordinator.toggle_source(AudioSource::SystemAudio);
    assert!(capture.sys_starts.lock().is_empty());

    let ingress = capture.mic_ingress.lock().clone().unwrap();
    assert!(coordinator.revoke_cloud_speech());
    assert!(!ingress.is_accepting());
    assert!(!coordinator.cloud_speech_active());
    assert_eq!(coordinator.cloud_speech_recipient(), None);
    tokio::time::timeout(Duration::from_secs(1), recognizer.closed.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    coordinator.pause_or_resume();
    assert_eq!(coordinator.phase(), SessionPhase::Paused);
    coordinator.stop().await;
    assert_eq!(
        capture.mic_starts.lock().as_slice(),
        &[Some("approved-mic".into())]
    );
    assert!(capture.sys_starts.lock().is_empty());
}

#[tokio::test]
async fn cloud_speech_revocation_acknowledges_both_sources_after_they_stop() {
    let capture = MockCapture::new(false, false);
    let (coordinator, recognizer, recipient) = cloud_fixture(capture.clone());
    let mut prefs = AppPreferences::default();
    prefs.audio.application_bundle_id = Some("fixture-meeting".into());
    let grant = CloudSpeechRoute::new(recipient, recognizer.clone()).confirm(prefs.audio.clone());
    let mut status = coordinator.slices.subscribe_session_status();
    assert!(coordinator.start_with_cloud_speech(
        prefs,
        String::new(),
        String::new(),
        true,
        false,
        grant,
    ));
    let timeout = Duration::from_secs(3);
    tokio::time::timeout(timeout, recognizer.opened.acquire_many(2))
        .await
        .unwrap()
        .unwrap()
        .forget();

    let mic_stop = Gate::new();
    let sys_stop = Gate::new();
    *capture.hold_mic_stop.lock() = Some(mic_stop.clone());
    *capture.hold_sys_stop.lock() = Some(sys_stop.clone());
    assert!(coordinator.revoke_cloud_speech());
    assert!(!coordinator.cloud_speech_active());
    tokio::join!(mic_stop.wait_until_entered(), sys_stop.wait_until_entered());
    tokio::time::timeout(timeout, recognizer.closed.acquire_many(2))
        .await
        .unwrap()
        .unwrap()
        .forget();
    assert_eq!(status.borrow().phase, SessionPhase::Paused);
    assert!(!status.borrow().cloud_speech_revoked);

    mic_stop.open();
    {
        let state = tokio::time::timeout(
            timeout,
            status.wait_for(|status| {
                status.cloud_speech_revoked || capture.mic_ingress.lock().is_none()
            }),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(!state.cloud_speech_revoked);
    }
    assert!(capture.sys_ingress.lock().is_some());
    sys_stop.open();
    tokio::time::timeout(
        timeout,
        status.wait_for(|status| status.cloud_speech_revoked),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(capture.mic_ingress.lock().is_none());
    assert!(capture.sys_ingress.lock().is_none());

    coordinator.pause_or_resume();
    assert_eq!(status.borrow().phase, SessionPhase::Paused);
    assert!(status.borrow().cloud_speech_revoked);
    coordinator.stop().await;
    assert!(!status.borrow().cloud_speech_revoked);
}

#[tokio::test]
async fn questions_go_on_after_the_meeting_stops_sending_audio() {
    let (provider, mut requests) = ControlledProvider::new();
    let coordinator = session_fixture(
        MockCapture::new(false, false),
        Arc::new(MockScreen::default()),
        provider,
        Arc::new(|_, _, _| panic!("cloud speech must not fall back to a local model")),
    );
    let (_, recognizer, recipient) = cloud_fixture(MockCapture::new(false, false));
    let mut prefs = AppPreferences::default();
    prefs.audio.system_audio_enabled = false;
    let grant = CloudSpeechRoute::new(recipient, recognizer.clone()).confirm(prefs.audio.clone());
    assert!(coordinator.start_with_cloud_speech(
        prefs,
        String::new(),
        String::new(),
        false,
        false,
        grant,
    ));
    tokio::time::timeout(Duration::from_secs(3), recognizer.opened.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    let refusals = || coordinator.slices.session_status.borrow().refusal_revision;
    coordinator.pause_or_resume();
    coordinator.answer_now("While it is paused?", false, false);
    assert_eq!(refusals(), 1);
    coordinator.pause_or_resume();

    assert!(coordinator.revoke_cloud_speech());
    assert_eq!(coordinator.phase(), SessionPhase::Paused);
    coordinator.answer_now("What did we agree on?", false, false);
    assert_eq!(refusals(), 1);
    let (request, _events) = next_request(&mut requests).await;
    assert!(request.selected_context.contains("What did we agree on?"));
    // A locked Mac answers nobody.
    coordinator.pause_for_system_event().await;
    coordinator.answer_now("Anything else?", false, false);
    assert_eq!(refusals(), 2);
    coordinator.stop().await;
}

#[tokio::test]
async fn cloud_speech_audio_admission_blocks_start_and_resume_after_signal() {
    let capture = MockCapture::new(false, false);
    let (coordinator, recognizer, recipient) = cloud_fixture(capture.clone());
    let mut prefs = AppPreferences::default();
    prefs.audio.application_bundle_id = Some("fixture-meeting".into());
    let start = |revoked: Arc<AtomicBool>| {
        let grant = CloudSpeechRoute::new(recipient.clone(), recognizer.clone())
            .require_audio_admission(Arc::new(move || !revoked.load(Ordering::Acquire)))
            .confirm(prefs.audio.clone());
        coordinator.start_with_cloud_speech(
            prefs.clone(),
            String::new(),
            String::new(),
            true,
            false,
            grant,
        )
    };

    assert!(!start(Arc::new(AtomicBool::new(true))));
    assert_eq!(coordinator.phase(), SessionPhase::Idle);
    assert!(capture.mic_starts.lock().is_empty());
    assert!(capture.sys_starts.lock().is_empty());
    assert_eq!(recognizer.opened.available_permits(), 0);

    let revoked = Arc::new(AtomicBool::new(false));
    assert!(start(revoked.clone()));
    let timeout = Duration::from_secs(3);
    tokio::time::timeout(timeout, recognizer.opened.acquire_many(2))
        .await
        .unwrap()
        .unwrap()
        .forget();
    coordinator.pause_or_resume_if(false);
    tokio::time::timeout(timeout, recognizer.closed.acquire_many(2))
        .await
        .unwrap()
        .unwrap()
        .forget();
    let mut status = coordinator.slices.subscribe_session_status();
    tokio::time::timeout(
        timeout,
        status.wait_for(|status| {
            status.phase == SessionPhase::Paused
                && capture.mic_ingress.lock().is_none()
                && capture.sys_ingress.lock().is_none()
        }),
    )
    .await
    .unwrap()
    .unwrap();

    revoked.store(true, Ordering::Release);
    coordinator.pause_or_resume_if(true);
    assert_eq!(coordinator.phase(), SessionPhase::Paused);
    assert_eq!(coordinator.cloud_speech_recipient(), Some(recipient));
    assert!(!status.borrow().cloud_speech_revoked);
    coordinator.stop().await;
    assert_eq!(capture.mic_starts.lock().len(), 1);
    assert_eq!(capture.sys_starts.lock().len(), 1);
    assert_eq!(recognizer.opened.available_permits(), 0);
}
