//! Serialize answer requests, speculation and background compaction for one meeting.
//!
//! The provider has one owner at a time. Superseding an answer invalidates its
//! publication fence immediately. The owner keeps the provider until cleanup
//! finishes, so cancellation cannot race a newer request's transport.
//!
//! When both locks are needed, take generation state before the conversation.
//! Never hold either mutex across an await.

mod context;
mod controls;
mod failure;
mod screen;
mod speculation;
mod stream;
mod summary;

pub use controls::AnswerEdit;
pub use screen::{
    CapturedVisualFrame, DisabledScreenCapture, ScreenCapture, ScreenCaptureRequest,
    ScreenCapturing, ScreenSelection,
};

use self::screen::{ScreenConsent, VisualIntent};
use self::speculation::Speculation;
use self::summary::SummarySchedule;
use crate::slices::{AppStateSlices, GenerationDiagnostics};
use freely_audio::monotonic_uptime_seconds;
use freely_core::{
    AnswerPresentation, AnswerStyle, ContextConfiguration, ContextSnapshot, ContextTask,
    ConversationEngine, GenerationFence, GenerationId, GenerationIdentity, MeetingPeriod,
    QuestionId, QuestionState, SessionEpoch, SessionId, TokenUsage,
};
use freely_diag::{
    DiagnosticField, DiagnosticLevel, DiagnosticName, DiagnosticScope, DiagnosticValue,
};
use freely_llm::{LlmProviding, LlmUsage, SharedRequestBudget};
use freely_storage::{AiPreferences, UserProfile};
use parking_lot::Mutex;
use std::sync::Arc;
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;
use uuid::Uuid;

const MAX_AUTOMATIC_WAIT_SECONDS: f64 = 5.0;

#[derive(Clone)]
struct PendingIntent {
    question: QuestionState,
    task: ContextTask,
    // Only the latest text request may be repeated. Never retain a frame or
    // admit later transcript, profile or suggestion text into that request.
    text_context: Option<Arc<TextContext>>,
    manual: bool,
    visual: VisualIntent,
    detailed: bool,
    speculative: bool,
    created_at: f64,
}

#[derive(Clone)]
struct TextContext {
    id: Uuid,
    snapshot: ContextSnapshot,
    limited: bool,
}

struct RetryAttempt {
    generation: GenerationId,
    intent: PendingIntent,
    available: bool,
}

#[derive(Clone, Copy)]
struct Foreground {
    identity: GenerationIdentity,
    manual: bool,
    visual: bool,
}

#[derive(Clone, Copy)]
enum Work {
    Answer(Foreground),
    Summary(Uuid),
}

struct ProviderTask {
    work: Work,
    task: JoinHandle<()>,
    cancel: Option<oneshot::Sender<()>>,
}

impl ProviderTask {
    fn cancel(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
    }
}

struct GenerationState {
    active: bool,
    shutdown: Option<watch::Receiver<bool>>,
    provider_task: Option<ProviderTask>,
    pending: Option<PendingIntent>,
    retry: Option<RetryAttempt>,
    fence: GenerationFence,
    summary: SummarySchedule,
    speculation: Speculation,
    screen: ScreenConsent,

    options: AiPreferences,
    context_config: ContextConfiguration,
    profile: Option<UserProfile>,
    // Hidden prefixes retain their own watch in Speculation until confirmed.
    answer_context_id: Option<Uuid>,

    presentation: AnswerPresentation,
    diagnostics: GenerationDiagnostics,
    output_pending: String,
    last_ui_update: f64,
    active_question_end: Option<f64>,
    completed_summary: Option<(GenerationIdentity, MeetingPeriod)>,
    visual_answers: Vec<GenerationIdentity>,
}

impl GenerationState {
    fn new(options: AiPreferences, selection: Option<ScreenSelection>) -> Self {
        let context_config = ContextConfiguration {
            answer_style: options.answer_style,
            answer_language: options.answer_language.clone(),
            model_context_limit: options.model_context_limit,
            output_reserve: options.effective_normal_output_tokens(),
            ..Default::default()
        };
        Self {
            active: true,
            shutdown: None,
            provider_task: None,
            pending: None,
            retry: None,
            fence: GenerationFence::new(),
            summary: SummarySchedule::default(),
            speculation: Speculation::new(options.experimental_speculation),
            screen: ScreenConsent::new(selection),
            options,
            context_config,
            profile: None,
            answer_context_id: None,
            presentation: AnswerPresentation::default(),
            diagnostics: GenerationDiagnostics::idle(),
            output_pending: String::new(),
            last_ui_update: 0.0,
            active_question_end: None,
            completed_summary: None,
            visual_answers: Vec::new(),
        }
    }

    fn foreground(&self) -> Option<Foreground> {
        match self.provider_task.as_ref()?.work {
            Work::Answer(answer) => Some(answer),
            Work::Summary(_) => None,
        }
    }

    fn cancel_summary(&mut self) {
        if let Some(task) = self.provider_task.as_mut() {
            if matches!(task.work, Work::Summary(_)) {
                task.cancel();
            }
        }
    }

    fn discard_pending(&mut self, intent: &PendingIntent) {
        if intent.speculative {
            self.speculation.discard();
            return;
        }
        // An automatic question queued behind a manual answer must not
        // overwrite the visible answer's status if the question goes away.
        if self.fence.active().is_none() {
            self.diagnostics.status = "Cancelled".into();
        }
    }

    fn cancel_attempt(&mut self, clear_pending: bool) {
        self.fence.invalidate();
        self.output_pending.clear();
        if clear_pending {
            self.pending = None;
        }
        if let Some(task) = self.provider_task.as_mut() {
            if matches!(task.work, Work::Answer(_)) {
                task.cancel();
            }
        }
    }
}

/// Creates answers for one session and publishes them to [`AppStateSlices::answer`].
pub struct GenerationCoordinator {
    conversation: Arc<Mutex<ConversationEngine>>,
    screen: Arc<dyn ScreenCapturing>,
    provider: Arc<dyn LlmProviding>,
    rate_budget: Arc<SharedRequestBudget>,
    slices: Arc<AppStateSlices>,
    session_epoch: SessionEpoch,
    session_id: SessionId,
    session_origin: f64,
    state: Mutex<GenerationState>,
}

impl GenerationCoordinator {
    fn invalidate_foreground(&self, st: &mut GenerationState, clear_pending: bool) {
        self.retire_speculation(st);
        st.cancel_attempt(clear_pending);
        st.answer_context_id = None;
        st.completed_summary = None;
        st.presentation.invalidate();
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        conversation: Arc<Mutex<ConversationEngine>>,
        screen: Arc<dyn ScreenCapturing>,
        provider: Arc<dyn LlmProviding>,
        rate_budget: Arc<SharedRequestBudget>,
        slices: Arc<AppStateSlices>,
        session_epoch: SessionEpoch,
        session_id: SessionId,
        session_origin: f64,
        options: AiPreferences,
        initial_screen_selection: Option<ScreenSelection>,
    ) -> Arc<Self> {
        Arc::new(Self {
            conversation,
            screen,
            provider,
            rate_budget,
            slices,
            session_epoch,
            session_id,
            session_origin,
            state: Mutex::new(GenerationState::new(options, initial_screen_selection)),
        })
    }

    pub fn owned_task_count(&self) -> usize {
        let st = self.state.lock();
        usize::from(st.provider_task.is_some())
            + usize::from(st.shutdown.as_ref().is_some_and(|done| !*done.borrow()))
    }

    pub fn has_pending_intent(&self) -> bool {
        self.state.lock().pending.is_some()
    }

    pub fn question_invalidated(&self, id: QuestionId) {
        let mut st = self.state.lock();
        let pending = st.pending.take_if(|intent| intent.question.id == id);
        if let Some(intent) = &pending {
            st.discard_pending(intent);
        }
        let retry = st.retry.take_if(|retry| retry.intent.question.id == id);
        let current = st
            .fence
            .active()
            .is_some_and(|active| active.question_id == id);
        if current && st.speculation.is_pending() {
            self.invalidate_speculation(&mut st);
        } else if current {
            self.invalidate_foreground(&mut st, false);
            st.diagnostics.status = "Cancelled".into();
        }
        if current || pending.is_some() || retry.is_some() {
            self.publish_answer(&st);
        }
    }

    pub fn request(
        self: &Arc<Self>,
        question: QuestionState,
        manual: bool,
        capture_visual: bool,
        detailed: bool,
    ) {
        self.request_with_task(
            question,
            manual,
            capture_visual,
            detailed,
            ContextTask::Answer,
        );
    }

    pub(crate) fn request_quick_action(
        self: &Arc<Self>,
        question: QuestionState,
        task: ContextTask,
    ) {
        self.request_with_task(question, true, false, false, task);
    }

    fn request_with_task(
        self: &Arc<Self>,
        question: QuestionState,
        manual: bool,
        capture_visual: bool,
        detailed: bool,
        task: ContextTask,
    ) {
        {
            let mut st = self.state.lock();
            if !st.active || (!manual && !st.options.automatic_answers) {
                return;
            }
            if !manual && st.pending.as_ref().is_some_and(|p| p.manual) {
                return;
            }
            if !manual && self.try_confirm_speculation(&mut st, &question) {
                return;
            }
            let visual = st
                .screen
                .admit(task, manual, capture_visual, &question.text);
            let intent = PendingIntent {
                task,
                visual,
                text_context: None,
                detailed: detailed || st.context_config.answer_style == AnswerStyle::Code,
                question,
                manual,
                speculative: false,
                created_at: monotonic_uptime_seconds(),
            };
            // Automatic questions may replace each other but cannot preempt a manual request.
            if !manual && st.foreground().is_some_and(|current| current.manual) {
                st.pending = Some(intent);
                return;
            }
            self.replace_pending(&mut st, intent);
        }
        self.start_pending_if_possible();
    }

    fn replace_pending(&self, st: &mut GenerationState, intent: PendingIntent) {
        st.retry = None;
        st.pending = Some(intent);
        self.invalidate_foreground(st, false);
        st.cancel_summary();
        if st.provider_task.is_some() {
            // Cleanup may take time. Withdraw stale Stop and Retry actions now.
            st.diagnostics.status = "Preparing context".into();
            self.publish_answer(st);
        }
    }

    fn start_pending_if_possible(self: &Arc<Self>) {
        let mut st = self.state.lock();
        if !st.active || st.provider_task.is_some() {
            return;
        }
        let Some(intent) = st.pending.take() else {
            return;
        };
        if !intent.manual
            && monotonic_uptime_seconds() - intent.created_at > MAX_AUTOMATIC_WAIT_SECONDS
        {
            st.discard_pending(&intent);
            self.publish_answer(&st);
            return;
        }

        let identity = st.fence.begin(self.session_epoch, &intent.question);
        st.output_pending.clear();
        st.active_question_end = None;
        if !intent.speculative {
            st.answer_context_id = None;
            st.retry = Some(RetryAttempt {
                generation: identity.generation_id,
                intent: intent.clone(),
                available: false,
            });
            Self::begin_presentation(&mut st, identity, intent.question.clone());
            if !intent.manual {
                self.trace_automatic_help(identity, &intent.question);
            }
        }
        st.diagnostics = GenerationDiagnostics {
            request_id: Some(identity.generation_id.raw_value()),
            status: if intent.speculative {
                "Experimental speculation".to_string()
            } else {
                "Preparing context".to_string()
            },
            ..Default::default()
        };
        self.trace_start(&intent, identity);
        self.publish_answer(&st);

        let work = Work::Answer(Foreground {
            identity,
            manual: intent.manual,
            visual: intent.visual.is_requested(),
        });
        let (cancel, cancelled) = oneshot::channel();
        let me = Arc::clone(self);
        let handle = tokio::spawn(async move {
            // Cancel the operation while preserving the cleanup owner.
            tokio::select! {
                biased;
                _ = cancelled => {}
                _ = me.run_attempt(intent, identity) => {}
            }
            me.provider.cancel_all().await;
            me.finish_owned_attempt(identity);
        });
        st.provider_task = Some(ProviderTask {
            work,
            task: handle,
            cancel: Some(cancel),
        });
    }

    fn finish_owned_attempt(self: &Arc<Self>, identity: GenerationIdentity) {
        let mut st = self.state.lock();
        if st.foreground().map(|answer| answer.identity) != Some(identity) {
            return;
        }
        st.provider_task = None;
        drop(st);
        self.start_pending_if_possible();
    }

    pub(crate) fn cancel_background_summary(&self) {
        self.state.lock().cancel_summary();
    }

    pub fn invalidate_session(&self) {
        let mut st = self.state.lock();
        if !st.active {
            return;
        }
        st.active = false;
        st.retry = None;
        st.screen = ScreenConsent::default();
        self.invalidate_visual_locked(&mut st);
        self.invalidate_foreground(&mut st, true);
        st.cancel_summary();
        self.publish_answer(&st);
    }

    /// All callers await the same cleanup, including when an earlier caller is dropped.
    pub async fn stop(self: &Arc<Self>) {
        self.invalidate_session();
        let mut done = {
            let mut st = self.state.lock();
            if let Some(done) = &st.shutdown {
                done.clone()
            } else {
                let task = st.provider_task.take();
                let (complete, done) = watch::channel(false);
                st.shutdown = Some(done.clone());
                let me = Arc::clone(self);
                tokio::spawn(async move {
                    me.screen.clear();
                    if let Some(task) = task {
                        let _ = task.task.await;
                    }
                    let mut st = me.state.lock();
                    st.presentation.clear();
                    st.visual_answers.clear();
                    st.profile = None;
                    st.context_config = ContextConfiguration::default();
                    st.diagnostics = GenerationDiagnostics {
                        status: "Session ended".to_string(),
                        ..Default::default()
                    };
                    me.publish_answer(&st);
                    complete.send_replace(true);
                });
                done
            }
        };
        let _ = done.wait_for(|done| *done).await;
    }

    fn accepts_locked(
        st: &GenerationState,
        session_epoch: SessionEpoch,
        identity: GenerationIdentity,
    ) -> bool {
        st.active && identity.session_epoch == session_epoch && st.fence.accepts(identity)
    }

    fn trace_start(&self, intent: &PendingIntent, identity: GenerationIdentity) {
        self.trace(
            DiagnosticName::GenerationStarted,
            identity,
            DiagnosticLevel::Info,
            &[
                (
                    DiagnosticField::QuestionId,
                    DiagnosticValue::id(intent.question.id.raw_value()),
                ),
                (
                    DiagnosticField::Revision,
                    DiagnosticValue::int(intent.question.revision),
                ),
                (
                    DiagnosticField::Manual,
                    DiagnosticValue::flag(intent.manual),
                ),
                (
                    DiagnosticField::Visual,
                    DiagnosticValue::flag(intent.visual.is_requested()),
                ),
                (
                    DiagnosticField::Speculative,
                    DiagnosticValue::flag(intent.speculative),
                ),
            ],
            None,
        );
    }

    fn trace_automatic_help(&self, identity: GenerationIdentity, question: &QuestionState) {
        self.trace(
            DiagnosticName::AutomaticHelpAdmitted,
            identity,
            DiagnosticLevel::Info,
            &[
                (
                    DiagnosticField::QuestionId,
                    DiagnosticValue::id(question.id.raw_value()),
                ),
                (
                    DiagnosticField::Revision,
                    DiagnosticValue::int(question.revision),
                ),
                (
                    DiagnosticField::CaptureClockSeconds,
                    DiagnosticValue::number(monotonic_uptime_seconds()),
                ),
            ],
            None,
        );
    }

    fn trace(
        &self,
        name: DiagnosticName,
        identity: GenerationIdentity,
        level: DiagnosticLevel,
        fields: &[(DiagnosticField, DiagnosticValue)],
        duration: Option<f64>,
    ) {
        freely_diag::record(
            name,
            level,
            DiagnosticScope {
                session: Some(self.session_id.raw_value()),
                request: Some(identity.generation_id.raw_value()),
                source: None,
            },
            fields,
            duration,
        );
    }

    fn core_usage(u: LlmUsage) -> Option<TokenUsage> {
        Some(TokenUsage {
            input_tokens: u.input_tokens?,
            output_tokens: u.output_tokens?,
            cached_input_tokens: u.cached_input_tokens,
        })
    }
}
