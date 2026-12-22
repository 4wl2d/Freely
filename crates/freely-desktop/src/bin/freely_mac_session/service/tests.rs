use super::*;

#[test]
fn missing_cloud_key_returns_only_the_rejected_route_on_the_helper_pipe() {
    use freely_desktop::cloud_speech::{open_route, speech_route_id};
    use freely_llm::InMemoryCredentialStore;
    use freely_storage::{CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings};
    let settings = CloudSpeechSettings::new(
        CloudSpeechProvider::Deepgram,
        CloudSpeechRegion::EuropeanUnion,
        "fixture-model".into(),
    );
    let route = speech_route_id(&settings).unwrap();
    let error = open_route(&settings, "en", &InMemoryCredentialStore::default())
        .err()
        .unwrap();
    let error = anyhow::Error::new(error).context("Opening cloud speech");
    let snapshot = preparation_failure(&error, Some(route));
    let mut output = Vec::new();
    publish(&mut output, snapshot).unwrap();
    assert!(!String::from_utf8_lossy(&output).contains(&settings.credential_id.to_string()));
    let Some(SessionEvent::Snapshot(result)) = read_message(&mut output.as_slice()).unwrap() else {
        panic!("missing startup refusal");
    };
    assert_eq!(result.status, SessionStatus::Stopped);
    assert_eq!(result.rejected_speech_route, Some(route));
    assert!(!result.answer_access_denied);
}

#[test]
fn only_typed_speech_authentication_failures_invalidate_an_approved_route() {
    use freely_stt::CloudSpeechError;
    let route = Some([42; 32]);
    for error in [
        CloudSpeechError::RateLimited,
        CloudSpeechError::Unavailable,
        CloudSpeechError::TimedOut,
        CloudSpeechError::Disconnected,
        CloudSpeechError::Rejected,
    ] {
        assert!(preparation_failure(&error.into(), route)
            .rejected_speech_route
            .is_none());
    }
    let refusal = CloudSpeechError::Authentication;
    assert!(preparation_failure(&refusal.into(), None)
        .rejected_speech_route
        .is_none());
    let displayed = anyhow::Error::msg(refusal.to_string());
    assert!(preparation_failure(&displayed, route)
        .rejected_speech_route
        .is_none());
}

#[test]
fn control_reader_cuts_off_cloud_pcm_before_session_handles_stop_or_disconnect() {
    use freely_audio::AudioIngress;
    use std::os::unix::net::UnixStream;

    for stop in [
        Some(SessionCommand::RevokeCloudSpeech),
        Some(SessionCommand::End),
        None,
    ] {
        let authorization = Arc::new(AudioAuthorization::default());
        let ingress = AudioIngress::with_admission(authorization.cloud_speech_admission());
        let (send, mut events) = mpsc::channel(4);
        let (mut host, session) = UnixStream::pair().unwrap();
        let reader = std::thread::spawn(move || {
            read_commands(io::BufReader::new(session), send, authorization);
        });
        write_message(
            &mut host,
            &SessionCommand::TogglePause { power_revision: 0 },
        )
        .unwrap();
        assert!(matches!(
            events.blocking_recv(),
            Some(Input::Command(SessionCommand::TogglePause { .. }))
        ));
        ingress.offer(&[0.5], 16_000.0, 1.0);
        assert!(ingress.snapshot().queued_seconds > 0.0);
        if let Some(command) = stop {
            write_message(&mut host, &command).unwrap();
            assert!(matches!(events.blocking_recv(), Some(Input::Command(_))));
        } else {
            host.shutdown(std::net::Shutdown::Write).unwrap();
            assert!(matches!(
                events.blocking_recv(),
                Some(Input::Disconnected(Ok(())))
            ));
        }
        assert!(ingress.drain_batch().frames.is_empty());
        assert!(!ingress.is_accepting());
        drop(host);
        reader.join().unwrap();
    }
}

#[tokio::test]
async fn sleep_wins_over_an_already_queued_start_and_acknowledges_the_os() {
    let (sender, input) = mpsc::channel(1);
    let (power_sender, power) = mpsc::unbounded_channel();
    let (_sender, applied) = watch::channel(None);
    let mut channels = Channels {
        input,
        power,
        applied,
    };
    let (launched, ready) = oneshot::channel();
    launched.send(()).unwrap();
    sender
        .try_send(Input::Command(SessionCommand::Initialize(Box::default())))
        .unwrap();
    let (ack, stopped) = std::sync::mpsc::sync_channel(1);
    assert!(power_sender.send(PowerEvent::Sleep(ack)).is_ok());

    let mut output = Vec::new();
    assert!(channels
        .initialize(ready, &mut output)
        .await
        .unwrap()
        .is_none());
    stopped.try_recv().unwrap();
    let Some(SessionEvent::Snapshot(status)) = read_message(&mut output.as_slice()).unwrap() else {
        panic!("Expected an interrupted meeting");
    };
    assert_eq!(status.status, SessionStatus::Stopped);
    assert!(!status.capture_ready);
    assert!(status.error.unwrap().contains("Sleep"));
}

#[test]
fn only_a_confirmed_clean_end_can_acknowledge_hidden_idle() {
    for (retired, channel_ok) in [(true, true), (false, true), (true, false)] {
        let exit = SessionExit {
            terminal: SessionSnapshot {
                status: SessionStatus::Stopped,
                capture_ready: true,
                ..Default::default()
            },
            hidden_idle_end: true,
            command_result: if channel_ok {
                Ok(())
            } else {
                Err(io::ErrorKind::BrokenPipe.into())
            },
        };
        let mut output = Vec::new();
        exit.publish(&mut output, &AudioAuthorization::default(), retired)
            .unwrap();

        let mut frames = output.as_slice();
        let Some(SessionEvent::Snapshot(status)) = read_message(&mut frames).unwrap() else {
            panic!("Expected the terminal status before the hidden-idle receipt");
        };
        if retired {
            assert_eq!(status.status, SessionStatus::Stopped);
        } else {
            assert_eq!(status.status, SessionStatus::Failed);
            assert_eq!(status.error.as_deref(), Some(GROK_RETIREMENT_UNCONFIRMED));
        }
        if retired && channel_ok {
            assert!(matches!(
                read_message(&mut frames).unwrap(),
                Some(SessionEvent::HiddenIdleCaptureEnded)
            ));
        }
        assert!(frames.is_empty());
    }
}

// Exercise the real coordinator with fixture audio and an in-process recognizer.
pub(super) async fn start_streaming_fixture(ui: &SessionUi) -> preparation::StartedSession {
    use freely_app::{AppStateSlices, CloudSpeechRecipient, CloudSpeechRoute, SessionCoordinator};
    use freely_audio::{
        SpeechStreamFuture, StreamingSpeechIo, StreamingSpeechSource, StreamingSpeechTranscribing,
    };
    use freely_core::{AudioDiscontinuity, DiscontinuityCause, TranscriptEvent};
    use freely_desktop::macos_screen_context::MacScreenContext;
    use freely_storage::AppPreferences;
    use std::time::Duration;

    struct GapFixture;
    impl StreamingSpeechTranscribing for GapFixture {
        fn open(
            &self,
            source: StreamingSpeechSource,
            mut io: StreamingSpeechIo,
        ) -> SpeechStreamFuture<'_> {
            Box::pin(async move {
                if io.next_input().await.is_some() {
                    io.publish(TranscriptEvent::Gap(AudioDiscontinuity {
                        source: source.source,
                        stream_epoch: source.stream_epoch,
                        start_time: 0.0,
                        end_time: 0.02,
                        cause: DiscontinuityCause::Overflow,
                        lost_duration: Some(0.02),
                    }))
                    .await?;
                }
                while io.next_input().await.is_some() {}
                Ok(())
            })
        }
    }

    let directory = tempfile::tempdir().unwrap();
    for name in ["local.f32", "remote.f32"] {
        std::fs::write(directory.path().join(name), 0.0_f32.to_le_bytes()).unwrap();
    }
    let capture = fixture::FixtureCapture::open(directory.path()).unwrap();
    let screen_capture = Arc::new(MacScreenContext::new(None));
    let coordinator = SessionCoordinator::new(
        Arc::new(AppStateSlices::new()),
        Arc::new(capture),
        screen_capture.clone(),
        Arc::default(),
        Arc::new(|_, _, _| panic!("cloud speech cannot start a local model")),
        Arc::new(|_, _, _| panic!("transcription-only cannot open an answer provider")),
    );
    let mut prefs = AppPreferences::default();
    prefs.audio.microphone_enabled = true;
    prefs.audio.system_audio_enabled = false;
    let recipient = CloudSpeechRecipient {
        provider: "Fixture".into(),
        region: "Test".into(),
        endpoint: "wss://example.invalid".into(),
        model_id: "fixture".into(),
    };
    let grant = CloudSpeechRoute::new(recipient, Arc::new(GapFixture))
        .require_audio_admission(ui.audio_authorization.cloud_speech_admission())
        .confirm(prefs.audio.clone());
    assert!(coordinator.start_with_cloud_speech(
        prefs,
        String::new(),
        String::new(),
        true,
        false,
        grant
    ));
    let mut transcript = coordinator.slices.subscribe_transcript();
    tokio::time::timeout(
        Duration::from_secs(5),
        transcript.wait_for(|value| !value.gaps.is_empty()),
    )
    .await
    .expect("Streaming fixture did not publish")
    .unwrap();

    preparation::StartedSession {
        coordinator,
        screen_capture,
        transcription_only: true,
        local_speech: None,
    }
}

async fn run_fixture_commands(
    ui: &SessionUi,
    session: preparation::StartedSession,
    commands: Vec<SessionCommand>,
) -> Vec<SessionEvent> {
    let (sender, input) = mpsc::channel(commands.len());
    let (_power_sender, power) = mpsc::unbounded_channel();
    let mut channels = Channels {
        input,
        power,
        applied: ui.applied_modes(),
    };
    for command in commands {
        sender.try_send(Input::Command(command)).unwrap();
    }
    drop(sender);
    let mut output = Vec::new();
    let result = Meeting::new(&session, ui)
        .run(&mut channels, &mut output)
        .await;
    session.coordinator.stop().await;
    assert!(matches!(result, Ok(EndReason::Requested)));
    assert_eq!(session.coordinator.owned_task_count(), 0);

    let mut frames = output.as_slice();
    let mut events = Vec::new();
    while let Some(event) = read_message(&mut frames).unwrap() {
        events.push(event);
    }
    events
}

#[tokio::test]
async fn stopping_withdraws_export_and_diagnostics_before_native_teardown() {
    let ui = SessionUi::new();
    let session = start_streaming_fixture(&ui).await;
    let events = run_fixture_commands(&ui, session, vec![SessionCommand::End]).await;
    let [SessionEvent::Snapshot(active), SessionEvent::Snapshot(stopping)] = events.as_slice()
    else {
        panic!("Expected an active snapshot followed by an ending snapshot");
    };
    assert_eq!(active.status, SessionStatus::Running);
    assert!(active.cloud_speech_active && active.transcription_only);
    assert_eq!(active.transcript_export_id.is_some(), DESKTOP_RELEASE);
    assert_eq!(stopping.status, SessionStatus::Stopping);
    assert!(!stopping.cloud_speech_active);
    assert!(stopping.transcript_export_id.is_none());
    assert!(stopping.diagnostics_session_id.is_none());
}

#[tokio::test]
async fn answer_requests_in_a_transcription_only_meeting_are_counted_as_refused() {
    use freely_mac_host::protocol::{AnswerEdit, MeetingQuickAction};

    let ui = SessionUi::new();
    let session = start_streaming_fixture(&ui).await;
    let commands = [
        SessionCommand::Ask {
            question: "What is the budget?".into(),
        },
        SessionCommand::QuickAction {
            action: MeetingQuickAction::Hint,
        },
        SessionCommand::RetryAnswer {
            generation: [1; 16],
        },
        // Only a request for a detailed answer is waited for.
        SessionCommand::EditAnswer {
            generation: [1; 16],
            edit: AnswerEdit::Clear,
        },
        SessionCommand::End,
    ];
    let (sender, input) = mpsc::channel(commands.len());
    let (_power_sender, power) = mpsc::unbounded_channel();
    let mut channels = Channels {
        input,
        power,
        applied: ui.applied_modes(),
    };
    for command in commands {
        sender.try_send(Input::Command(command)).unwrap();
    }
    drop(sender);
    let result = Meeting::new(&session, &ui)
        .run(&mut channels, &mut Vec::new())
        .await;
    assert!(matches!(result, Ok(EndReason::Requested)));
    {
        // The panel stops waiting for these answers. The meeting adds no
        // words of its own: transcription-only meetings offer no requests.
        let status = session.coordinator.slices.session_status.borrow();
        assert_eq!(status.refusal_revision, 3);
        assert!(status.error.is_none());
    }
    session.coordinator.stop().await;
}

#[tokio::test]
async fn failed_save_keeps_the_session_available_to_the_next_command() {
    use freely_mac_host::protocol::{
        ExportDocument, MeetingLanguage, TranscriptExport, TranscriptExportError,
        TranscriptExportFormat,
    };

    let directory = tempfile::tempdir().unwrap();
    let ui = SessionUi::new();
    let session = start_streaming_fixture(&ui).await;
    let current = session
        .coordinator
        .slices
        .session_status
        .borrow()
        .session_id
        .unwrap();
    let save = |id: uuid::Uuid, name: &str| {
        SessionCommand::SaveTranscriptAndEnd(TranscriptExport {
            session_id: id.to_string(),
            document: ExportDocument::Transcript,
            format: TranscriptExportFormat::Text,
            language: MeetingLanguage::English,
            destination: directory.path().join(name).to_str().unwrap().to_owned(),
        })
    };
    let commands = vec![
        save(uuid::Uuid::new_v4(), "stale.txt"),
        save(current, "meeting.txt"),
        SessionCommand::End,
    ];
    let events = run_fixture_commands(&ui, session, commands).await;
    let [SessionEvent::Snapshot(_), SessionEvent::TranscriptExportResult(Err(TranscriptExportError::Unavailable)), SessionEvent::TranscriptExportResult(saved), SessionEvent::Snapshot(stopping)] =
        events.as_slice()
    else {
        panic!("Expected both export replies before teardown");
    };
    assert_eq!(stopping.status, SessionStatus::Stopping);
    assert!(!directory.path().join("stale.txt").exists());
    assert_eq!(saved.is_ok(), DESKTOP_RELEASE);
    let destination = directory.path().join("meeting.txt");
    if DESKTOP_RELEASE {
        assert!(std::fs::read_to_string(destination)
            .unwrap()
            .contains("Audio gap"));
    } else {
        assert!(!destination.exists());
    }
}
