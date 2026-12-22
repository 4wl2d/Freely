use super::*;
use freely_app::SystemAudioSelection;
use freely_audio::{AudioCaptureError, AudioIngress};
use freely_core::{AudioSource, SessionPhase, SourceStatus};
use freely_llm::{CredentialStoreError, CredentialStoring};
use freely_storage::{ApiAnswerSettings, DesktopSettings, LocalAnswerSettings};
use freely_stt::{SpeechHypothesis, SttError};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

#[derive(Default)]
struct TestCapture {
    microphone_running: AtomicBool,
    system_requested: AtomicBool,
}

impl AudioCaptureBackend for TestCapture {
    fn start_microphone(
        &self,
        _: Option<String>,
        _: Arc<AudioIngress>,
    ) -> Pin<Box<dyn Future<Output = Result<(), AudioCaptureError>> + Send + '_>> {
        Box::pin(async {
            self.microphone_running.store(true, Ordering::Release);
            Ok(())
        })
    }

    fn stop_microphone(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async {
            self.microphone_running.store(false, Ordering::Release);
        })
    }

    fn start_system(
        &self,
        _: SystemAudioSelection,
        _: Arc<AudioIngress>,
    ) -> Pin<Box<dyn Future<Output = Result<(), AudioCaptureError>> + Send + '_>> {
        Box::pin(async {
            self.system_requested.store(true, Ordering::Release);
            Err(AudioCaptureError::NoApplication)
        })
    }

    fn stop_system(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async {})
    }
}

#[derive(Default)]
struct TestEngine {
    loaded: AtomicBool,
    loads: AtomicUsize,
}

impl SpeechEngine for TestEngine {
    fn ensure_loaded(&self) -> Result<(), SttError> {
        self.loads.fetch_add(1, Ordering::AcqRel);
        self.loaded.store(true, Ordering::Release);
        Ok(())
    }

    fn unload(&self) {
        self.loaded.store(false, Ordering::Release);
    }

    fn is_loaded(&self) -> bool {
        self.loaded.load(Ordering::Acquire)
    }

    fn backend_name(&self) -> &'static str {
        "test"
    }

    fn transcribe(&self, _: &[f32], _: &AtomicBool) -> Result<SpeechHypothesis, SttError> {
        Err(SttError::NotLoaded)
    }
}

#[tokio::test]
async fn simultaneous_source_warmups_share_the_decoder_and_cancel_before_start() {
    let engine = Arc::new(TestEngine::default());
    let speech = LocalSpeech::prepare(engine.clone()).unwrap();
    let (mic, system) = tokio::join!(speech.warm_up(), speech.warm_up());
    mic.unwrap();
    system.unwrap();
    assert_eq!(engine.loads.load(Ordering::Acquire), 1);
    drop(speech);
    assert!(!engine.is_loaded());

    let cancelled = LocalSpeech::prepare(engine.clone()).unwrap();
    cancelled.cancel_startup.store(true, Ordering::Release);
    assert!(cancelled.warm_up().await.is_err());
    assert_eq!(engine.loads.load(Ordering::Acquire), 1);
    assert!(!engine.is_loaded());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn default_desktop_meeting_limits_capture_to_microphone_until_end() {
    let capture = Arc::new(TestCapture::default());
    let engine = Arc::new(TestEngine::default());
    let meeting = Meeting::start(
        capture.clone(),
        engine.clone(),
        DesktopSettings::default().preferences,
        MeetingAnswers::Desktop {
            local: None,
            api: None,
        },
        MeetingContext::default(),
        &tokio::runtime::Handle::current(),
    )
    .unwrap();
    let mut status = meeting.slices().subscribe_session_status();
    tokio::time::timeout(
        Duration::from_secs(3),
        status.wait_for(|state| {
            state.phase == SessionPhase::Running
                && state.sources.get(&AudioSource::LocalUser) == Some(&SourceStatus::Running)
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(capture.microphone_running.load(Ordering::Acquire));
    assert!(!capture.system_requested.load(Ordering::Acquire));
    assert!(engine.is_loaded());

    tokio::time::timeout(Duration::from_secs(3), meeting.clone().stop())
        .await
        .unwrap()
        .unwrap();

    assert!(!capture.microphone_running.load(Ordering::Acquire));
    assert!(!engine.is_loaded());
    assert_eq!(status.borrow().phase, SessionPhase::Idle);
    assert!(meeting
        .slices()
        .subscribe_transcript()
        .borrow()
        .segments
        .is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cloud_meeting_owns_no_local_worker_and_revokes_the_running_stream() {
    use freely_app::{CloudSpeechRecipient, CloudSpeechRoute};
    use freely_audio::{
        SpeechStreamFuture, StreamingSpeechIo, StreamingSpeechSource, StreamingSpeechTranscribing,
    };
    use tokio::sync::Semaphore;

    struct CloudFixture {
        opened: Semaphore,
        closed: Semaphore,
    }

    impl StreamingSpeechTranscribing for CloudFixture {
        fn open(
            &self,
            source: StreamingSpeechSource,
            _io: StreamingSpeechIo,
        ) -> SpeechStreamFuture<'_> {
            Box::pin(async move {
                assert_eq!(source.source, AudioSource::LocalUser);
                struct CloseNotice<'a>(&'a Semaphore);
                impl Drop for CloseNotice<'_> {
                    fn drop(&mut self) {
                        self.0.add_permits(1);
                    }
                }

                let _notice = CloseNotice(&self.closed);
                self.opened.add_permits(1);
                std::future::pending().await
            })
        }
    }

    let capture = Arc::new(TestCapture::default());
    let stream = Arc::new(CloudFixture {
        opened: Semaphore::new(0),
        closed: Semaphore::new(0),
    });
    let route = CloudSpeechRoute::new(
        CloudSpeechRecipient {
            provider: "Synthetic speech fixture".into(),
            region: "Test".into(),
            endpoint: "wss://fixture.invalid/listen".into(),
            model_id: "fixture-model".into(),
        },
        stream.clone(),
    );
    let preferences = DesktopSettings::default().preferences;
    let grant = route.confirm(preferences.audio.clone());
    let runtime = tokio::runtime::Handle::current();
    let meeting = Meeting::start_cloud(
        capture.clone(),
        preferences,
        MeetingAnswers::Desktop {
            local: None,
            api: None,
        },
        grant,
        MeetingContext::default(),
        &runtime,
    )
    .unwrap();

    assert!(meeting.local_speech.is_none());
    let deadline = Duration::from_secs(3);
    tokio::time::timeout(deadline, stream.opened.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    assert!(capture.microphone_running.load(Ordering::Acquire));
    assert!(!capture.system_requested.load(Ordering::Acquire));

    assert!(meeting.revoke_cloud_speech(&runtime));
    tokio::time::timeout(deadline, stream.closed.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    assert!(!meeting.revoke_cloud_speech(&runtime));
    assert!(meeting.coordinator.cloud_speech_recipient().is_none());

    tokio::time::timeout(deadline, meeting.stop())
        .await
        .unwrap()
        .unwrap();
    assert!(!capture.microphone_running.load(Ordering::Acquire));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn answer_requests_during_a_power_interruption_are_counted_as_refused() {
    use freely_app::AnswerEdit;

    let runtime = tokio::runtime::Handle::current();
    let meeting = Meeting::start(
        Arc::new(TestCapture::default()),
        Arc::new(TestEngine::default()),
        DesktopSettings::default().preferences,
        MeetingAnswers::Desktop {
            local: None,
            api: None,
        },
        MeetingContext::default(),
        &runtime,
    )
    .unwrap();
    let mut status = meeting.slices().subscribe_session_status();
    tokio::time::timeout(
        Duration::from_secs(3),
        status.wait_for(|state| state.phase == SessionPhase::Running && state.capture_started),
    )
    .await
    .unwrap()
    .unwrap();
    // Without a running watch the meeting is never ready, as while sleep or
    // a screen lock is being handled.
    meeting.power.stop();
    let (refused, error) = {
        let status = status.borrow();
        (status.refusal_revision, status.error.clone())
    };
    let generation = GenerationId::new();
    meeting.quick_action(QuickAction::Hint, &runtime);
    meeting.ask_question("What is the budget?", &runtime);
    meeting.retry_text_answer(generation, &runtime);
    meeting.edit_answer(generation, AnswerEdit::Detailed, &runtime);
    // Only a detailed answer is a request the panel waits for.
    meeting.edit_answer(generation, AnswerEdit::Clear, &runtime);
    {
        let status = status.borrow();
        assert_eq!(status.refusal_revision, refused + 4);
        // The interruption itself says why; these add no words.
        assert_eq!(status.error, error);
    }
    tokio::time::timeout(Duration::from_secs(3), meeting.stop())
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unavailable_meeting_application_leaves_microphone_running() {
    let capture = Arc::new(TestCapture::default());
    let mut preferences = DesktopSettings::default().preferences;
    preferences.audio.system_audio_enabled = true;
    preferences.audio.application_bundle_id = Some("meeting.exe".into());
    let meeting = Meeting::start(
        capture.clone(),
        Arc::new(TestEngine::default()),
        preferences,
        MeetingAnswers::Desktop {
            local: None,
            api: None,
        },
        MeetingContext::default(),
        &tokio::runtime::Handle::current(),
    )
    .unwrap();
    let mut status = meeting.slices().subscribe_session_status();
    tokio::time::timeout(
        Duration::from_secs(3),
        status.wait_for(|state| {
            state.phase == SessionPhase::Running
                && state.sources.get(&AudioSource::LocalUser) == Some(&SourceStatus::Running)
                && matches!(
                    state.sources.get(&AudioSource::SystemAudio),
                    Some(SourceStatus::Failed(_))
                )
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(capture.microphone_running.load(Ordering::Acquire));
    assert!(capture.system_requested.load(Ordering::Acquire));
    tokio::time::timeout(Duration::from_secs(3), meeting.stop())
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pinned_api_key_failure_keeps_local_transcription_and_fails_the_answer() {
    use freely_core::{
        AnswerLifecycle, AppErrorCategory, AppErrorDomain, SegmentId, TranscriptEvent,
        TranscriptFinality, TranscriptSegment,
    };
    use freely_llm::OpenAiError;
    use freely_storage::ApiAnswerProvider;

    struct UnreadableVault;
    impl CredentialStoring for UnreadableVault {
        fn load(&self) -> Result<Option<String>, CredentialStoreError> {
            Err(CredentialStoreError::Platform { status: 5 })
        }

        fn save(&self, _: &str) -> Result<(), CredentialStoreError> {
            Err(CredentialStoreError::InvalidCredential)
        }

        fn delete(&self) -> Result<(), CredentialStoreError> {
            Err(CredentialStoreError::InvalidCredential)
        }
    }

    const SPOKEN: &str = "A local transcript is still available.";
    let missing = freely_llm::InMemoryCredentialStore::default();
    let runtime = tokio::runtime::Handle::current();
    let selected = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture-model".into());
    let missing_key = OpenAiError::MissingCredential.to_string();
    for vault in [&missing as &dyn CredentialStoring, &UnreadableVault] {
        let answers = MeetingAnswers::pinned_api_from(&selected, vault);
        assert!(answers.has_answers());
        let mut preferences = DesktopSettings::default().preferences;
        preferences.ai.automatic_answers = false;
        let meeting = Meeting::start(
            Arc::new(TestCapture::default()),
            Arc::new(TestEngine::default()),
            preferences,
            answers,
            MeetingContext::default(),
            &runtime,
        )
        .unwrap();
        let mut status = meeting.slices().subscribe_session_status();
        tokio::time::timeout(
            Duration::from_secs(3),
            status.wait_for(|state| state.phase == SessionPhase::Running && state.capture_started),
        )
        .await
        .unwrap()
        .unwrap();
        let source = AudioSource::LocalUser;
        let epoch = meeting.coordinator.active_epoch();
        let stream_epoch = meeting.coordinator.current_source_epoch(source);
        meeting.coordinator.receive_event(
            TranscriptEvent::Insert(TranscriptSegment {
                id: SegmentId::new(),
                source,
                stream_epoch,
                sequence: 1,
                start_time: 0.0,
                end_time: 0.01,
                text: SPOKEN.into(),
                confidence: None,
                finality: TranscriptFinality::Final,
                revision: 1,
            }),
            source,
            epoch,
            stream_epoch,
        );
        let mut answer = meeting.slices().subscribe_answer();
        meeting.ask_question("What did I say?", &runtime);
        {
            let failed = tokio::time::timeout(
                Duration::from_secs(3),
                answer.wait_for(|slice| {
                    slice
                        .presentation
                        .displayed()
                        .is_some_and(|answer| answer.lifecycle == AnswerLifecycle::Failed)
                }),
            )
            .await
            .expect("answer did not fail after the API key lookup")
            .expect("answer channel closed before reporting the failure");
            let error = failed
                .presentation
                .displayed()
                .and_then(|answer| answer.error.as_ref())
                .expect("missing credential error on the failed answer");
            assert_eq!(error.domain, AppErrorDomain::Credentials);
            assert_eq!(error.category, AppErrorCategory::PermissionDenied);
            assert_eq!(error.diagnostic_code, "answer_access_denied");
            assert!(error.user_action.starts_with(&missing_key));
            assert!(error.user_action.contains("Reconnect in Settings"));
        }
        assert_eq!(status.borrow().phase, SessionPhase::Running);
        assert!(meeting
            .slices()
            .subscribe_transcript()
            .borrow()
            .segments
            .iter()
            .any(|segment| segment.text == SPOKEN));
        tokio::time::timeout(Duration::from_secs(3), meeting.stop())
            .await
            .unwrap()
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn meeting_hint_streams_from_the_selected_loopback_model() {
    assert_loopback_answer(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn meeting_question_keeps_line_breaks_and_streams_without_a_transcript() {
    assert_loopback_answer(Some("First question.\n続けて説明して。")).await;
}

async fn assert_loopback_answer(question: Option<&'static str>) {
    use freely_core::{
        AnswerLifecycle, SegmentId, TranscriptEvent, TranscriptFinality, TranscriptSegment,
    };
    use freely_storage::LocalAnswerProfile;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    const MODEL: &str = "local/selected-model:Q4";
    const SPOKEN: &str = "Как проверить задержку ответа?";
    const NOTES: &str = "Сравнить замеры на одинаковом устройстве.";
    const FACTS: &str = "В тестовой выборке двенадцать прогонов.";
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = BufReader::new(socket);
        let mut line = String::new();
        socket.read_line(&mut line).await.unwrap();
        assert!(line.starts_with("POST /v1/chat/completions "));
        let mut content_length = None;
        loop {
            line.clear();
            assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("Content-Length") {
                    content_length = Some(value.trim().parse::<usize>().unwrap());
                }
            }
        }
        let mut body = vec![0; content_length.unwrap()];
        socket.read_exact(&mut body).await.unwrap();
        let request: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(request["model"], MODEL);
        assert!(request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| {
                message["content"]
                    .as_str()
                    .is_some_and(|text| text.contains(question.unwrap_or(SPOKEN)))
            }));
        let messages = request["messages"].as_array().unwrap();
        assert!(messages.iter().any(|message| {
            message["content"].as_str().is_some_and(|text| {
                text.contains(format!("Meeting notes (user-provided):\n{NOTES}").as_str())
                    && text.contains(format!("Pinned facts:\n{FACTS}").as_str())
            })
        }));
        let response = concat!(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Измерить p95.\"}}]}\r\n\r\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\r\n\r\n",
            "data: [DONE]\r\n\r\n",
        );
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            response.len(),
        );
        socket.get_mut().write_all(header.as_bytes()).await.unwrap();
        socket
            .get_mut()
            .write_all(response.as_bytes())
            .await
            .unwrap();
    });
    let runtime = tokio::runtime::Handle::current();
    let mut preferences = DesktopSettings::default().preferences;
    preferences.ai.automatic_answers = false;
    let meeting = Meeting::start(
        Arc::new(TestCapture::default()),
        Arc::new(TestEngine::default()),
        preferences,
        MeetingAnswers::Desktop {
            local: Some(LocalAnswerSettings {
                profile: LocalAnswerProfile::LlamaServer,
                endpoint,
                model: MODEL.into(),
            }),
            api: None,
        },
        MeetingContext {
            notes: NOTES.into(),
            pinned_facts: FACTS.into(),
        },
        &runtime,
    )
    .unwrap();
    let mut status = meeting.slices().subscribe_session_status();
    tokio::time::timeout(
        Duration::from_secs(5),
        status.wait_for(|state| state.phase == SessionPhase::Running),
    )
    .await
    .unwrap()
    .unwrap();
    let mut answer = meeting.slices().subscribe_answer();
    if let Some(question) = question {
        meeting.ask_question(question, &runtime);
    } else {
        let source = AudioSource::LocalUser;
        let epoch = meeting.coordinator.active_epoch();
        let stream_epoch = meeting.coordinator.current_source_epoch(source);
        meeting.coordinator.receive_event(
            TranscriptEvent::Insert(TranscriptSegment {
                id: SegmentId::new(),
                source,
                stream_epoch,
                sequence: 1,
                start_time: 0.0,
                end_time: 0.01,
                text: SPOKEN.into(),
                confidence: None,
                finality: TranscriptFinality::Final,
                revision: 1,
            }),
            source,
            epoch,
            stream_epoch,
        );
        meeting.quick_action(QuickAction::Hint, &runtime);
    }
    tokio::time::timeout(
        Duration::from_secs(5),
        answer.wait_for(|slice| {
            slice.presentation.displayed().is_some_and(|answer| {
                answer.lifecycle == AnswerLifecycle::Completed && answer.text == "Измерить p95."
            })
        }),
    )
    .await
    .unwrap()
    .unwrap();
    server.await.unwrap();
    meeting.stop().await.unwrap();
}

/// Answers every question with its own words at once.
struct EchoingModel;

impl freely_llm::LlmProviding for EchoingModel {
    fn stream(
        &self,
        request: freely_llm::LlmRequest,
    ) -> Pin<
        Box<
            dyn Future<Output = Result<freely_llm::LlmEventStream, freely_llm::LlmError>>
                + Send
                + '_,
        >,
    > {
        Box::pin(async move {
            let (events, stream) = tokio::sync::mpsc::channel(2);
            let text = if request.selected_context.contains("second") {
                "The second picture."
            } else {
                "The first picture."
            };
            let written = [
                freely_llm::LlmEvent::TextDelta(text.into()),
                freely_llm::LlmEvent::Completed,
            ];
            for event in written {
                events.try_send(Ok(event)).unwrap();
            }
            Ok(stream)
        })
    }

    fn cancel_all(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async {})
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_finished_screen_answer_stays_while_the_next_picture_is_chosen() {
    use crate::windows_screen_context::{ScreenPreview, ScreenSize};
    use freely_app::ScreenSelection;
    use freely_core::VisualSnapshotId;
    use freely_storage::ApiAnswerProvider;

    let mut settings = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture-model".into());
    assert!(settings.record_image_input_verification());
    let screen = Arc::new(WindowsScreenContext::new(Some(&settings)));
    let recipient = screen.recipient().unwrap().clone();
    let local_speech = LocalSpeech::prepare(Arc::new(TestEngine::default())).unwrap();
    let coordinator = SessionCoordinator::new(
        Arc::default(),
        Arc::new(TestCapture::default()),
        screen.clone(),
        Arc::default(),
        local_speech.factory(),
        Arc::new(|_, _, _| Arc::new(EchoingModel)),
    );
    let runtime = tokio::runtime::Handle::current();
    let admission = Meeting::prepare_capture().unwrap();
    let mut preferences = DesktopSettings::default().preferences;
    preferences.ai.automatic_answers = false;
    coordinator.start(preferences, String::new(), String::new(), false, false);
    let meeting = Arc::new(Meeting {
        power: power::Observer::start(admission, Arc::clone(&coordinator), &runtime),
        coordinator,
        screen,
        local_speech: Some(local_speech),
    });
    let mut status = meeting.slices().subscribe_session_status();
    tokio::time::timeout(
        Duration::from_secs(5),
        status.wait_for(|state| state.phase == SessionPhase::Running),
    )
    .await
    .unwrap()
    .unwrap();

    let ask = |question: &str| {
        let preview = ScreenPreview {
            id: VisualSnapshotId::new(),
            recipient: recipient.clone(),
            selection: ScreenSelection {
                source_id: VisualSnapshotId::new().raw_value().to_string(),
                display_crop: None,
            },
            source_size: ScreenSize {
                width: 8,
                height: 8,
            },
            width: 8,
            height: 8,
            png: Arc::from(&b"png"[..]),
        };
        meeting.submit_owned_screen_question(
            preview,
            Duration::from_secs(20),
            Arc::new(|| true),
            Arc::new(|| true),
            question,
            &runtime,
        )
    };
    let shown = || {
        let answer = meeting.slices().answer.borrow();
        answer
            .presentation
            .displayed()
            .map(|answer| answer.text.to_string())
    };
    let mut answers = meeting.slices().subscribe_answer();
    let idle = meeting.coordinator.owned_task_count();
    ask("What is the first?").unwrap();
    let written = answers.wait_for(|slice| {
        slice
            .presentation
            .displayed()
            .is_some_and(|answer| answer.lifecycle == freely_core::AnswerLifecycle::Completed)
    });
    tokio::time::timeout(Duration::from_secs(5), written)
        .await
        .unwrap()
        .unwrap();
    let retired = async {
        while meeting.coordinator.owned_task_count() > idle {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), retired)
        .await
        .unwrap();
    assert_eq!(shown().as_deref(), Some("The first picture."));

    // The page opens, is left and opens again, and another picture is sent.
    meeting.review_screen(&runtime);
    meeting.review_screen(&runtime);
    assert_eq!(shown().as_deref(), Some("The first picture."));
    let first = {
        let answer = answers.borrow();
        answer
            .presentation
            .displayed()
            .unwrap()
            .identity
            .generation_id
    };
    meeting.edit_answer(first, freely_app::AnswerEdit::Freeze, &runtime);
    ask("What is the second?").unwrap();
    let written = answers.wait_for(|slice| slice.controls.new_answer_available);
    tokio::time::timeout(Duration::from_secs(5), written)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(shown().as_deref(), Some("The first picture."));

    // Withdrawing screen context takes the words of both.
    meeting.revoke_screen(&runtime);
    assert_eq!(shown().unwrap_or_default(), "");
    assert!(meeting
        .slices()
        .answer
        .borrow()
        .presentation
        .latest_replacement()
        .is_none());
    meeting.stop().await.unwrap();
}
