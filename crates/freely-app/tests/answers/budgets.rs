use crate::*;

struct SmallModel(Arc<ControlledProvider>);
impl LlmProviding for SmallModel {
    fn input_token_limit(&self, detailed: bool) -> usize {
        if detailed {
            1_700
        } else {
            3_500
        }
    }
    fn visual_input_token_limit(&self, detailed: bool) -> usize {
        if detailed {
            1_500
        } else {
            2_200
        }
    }

    fn stream(
        &self,
        request: LlmRequest,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        self.0.stream(request)
    }

    fn cancel_all(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        self.0.cancel_all()
    }
}

fn fill_transcript(conversation: &Mutex<ConversationEngine>) {
    for sequence in 1..=10 {
        let segment = final_segment(
            if sequence % 2 == 0 {
                AudioSource::SystemAudio
            } else {
                AudioSource::LocalUser
            },
            SourceEpoch::default(),
            sequence,
            &format!("Decision {sequence}: {}", "notes ".repeat(100)),
        );
        conversation.lock().apply(
            TranscriptEvent::Insert(segment),
            SessionEpoch::new(1),
            sequence as f64 + 0.5,
        );
    }
}

#[tokio::test]
async fn small_model_budget_keeps_the_question_and_bounds_background_summaries() {
    let (provider, mut requests) = ControlledProvider::new();
    let (coordinator, slices, conversation) = generation_fixture(
        Arc::new(SmallModel(provider)),
        Arc::new(MockScreen::default()),
    );
    fill_transcript(&conversation);
    coordinator.request(
        QuestionState::manual("What did we decide?"),
        true,
        false,
        false,
    );
    let (request, events) = next_request(&mut requests).await;
    assert!(request.estimated_input_tokens <= 3_500);
    assert!(request.selected_context.contains("What did we decide?"));
    assert!(request.selected_context.contains("Decision"));
    events
        .send(Ok(LlmEvent::TextDelta("We agreed to wait.".into())))
        .await
        .unwrap();
    events.send(Ok(LlmEvent::Completed)).await.unwrap();
    eventually(|| coordinator.owned_task_count() == 0).await;
    assert!(!slices.answer.borrow().can_detail());
    coordinator.compact_if_needed(310.0);
    let (summary, _) = next_request(&mut requests).await;
    assert!(summary.estimated_input_tokens <= 3_500);
    assert!(summary.selected_context.contains("Decision 1:"));
    assert!(!summary.selected_context.contains("Decision 10:"));
    coordinator.stop().await;
}

#[tokio::test]
async fn visual_budget_leaves_room_for_the_image_before_capture() {
    for (detailed, limit) in [(false, 2_200), (true, 1_500)] {
        let (provider, mut requests) = ControlledProvider::new();
        let native = Arc::new(MockScreen::default());
        let (coordinator, _, conversation) =
            generation_fixture(Arc::new(SmallModel(provider)), native.clone());
        fill_transcript(&conversation);
        coordinator.prepare_screen_selection(screen("fixture"));
        grant_screen(&coordinator, ScreenContextMode::Manual);
        coordinator.request(
            QuestionState::manual("What did we decide?"),
            true,
            true,
            detailed,
        );
        let (request, _events) = next_request(&mut requests).await;
        assert!(request.image.is_some());
        assert_eq!(request.detailed, detailed);
        assert_eq!(native.captures.load(Ordering::Relaxed), 1);
        assert!(request.selected_context.contains("What did we decide?"));
        assert!(
            request.estimated_input_tokens <= limit,
            "estimated {} text tokens for a {limit} token visual allowance",
            request.estimated_input_tokens
        );
        coordinator.stop().await;
    }
}

#[tokio::test]
async fn legacy_normal_budget_keeps_the_question_without_changing_saved_settings() {
    let (provider, mut requests) = ControlledProvider::new();
    let coordinator = session_fixture(
        MockCapture::new(false, false),
        Arc::new(DisabledScreenCapture::default()),
        provider,
        silent_model(),
    );
    let mut preferences = microphone_only();
    preferences.ai.model_context_limit = 4_096;
    preferences.ai.normal_output_tokens = 8_192;
    preferences.ai.detailed_output_tokens = 1_024;
    let saved = preferences.ai.clone();
    coordinator.start(preferences, String::new(), String::new(), false, false);
    eventually(|| coordinator.phase() == SessionPhase::Running).await;
    coordinator.answer_now("What is the plan?", false, false);

    eventually(|| {
        !requests.is_empty()
            || coordinator
                .slices
                .answer
                .borrow()
                .presentation
                .displayed()
                .is_some_and(|answer| answer.lifecycle == AnswerLifecycle::Failed)
    })
    .await;
    let answer = coordinator.slices.answer.borrow().clone();
    assert!(!requests.is_empty(), "{}", answer.diagnostics.status);
    let (request, _events) = next_request(&mut requests).await;
    assert!(request.selected_context.contains("What is the plan?"));
    assert!(
        request.estimated_input_tokens + saved.detailed_output_tokens <= saved.model_context_limit
    );
    assert_eq!(coordinator.slices.settings.borrow().preferences.ai, saved);
    coordinator.stop().await;
}
