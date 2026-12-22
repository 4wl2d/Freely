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
pub use failure::{CONVERSATION_CHANGED, LOCAL_SERVER_STOPPED, RECONNECT_LATER};
pub use screen::{
    CapturedVisualFrame, DisabledScreenCapture, ScreenCapture, ScreenCaptureRequest,
    ScreenCapturing, ScreenSelection,
};

use self::failure::RunError;
use self::screen::{ScreenConsent, VisualIntent};
use self::speculation::Speculation;
use self::summary::SummarySchedule;
use crate::slices::{AppStateSlices, GenerationDiagnostics, WrittenSummary};
use freely_audio::monotonic_uptime_seconds;
use freely_core::{
    AnswerLifecycle, AnswerPresentation, AnswerStyle, ContextConfiguration, ContextSnapshot,
    ContextTask, ConversationEngine, GenerationFence, GenerationId, GenerationIdentity, LiveSpeech,
    QuestionId, QuestionState, QuestionTrigger, SessionEpoch, SessionId, TokenUsage,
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

/// Status of a deliberate answer that starts over on the corrected words. It
/// stays until new text arrives, because the old text has just disappeared.
const ANSWERING_AGAIN: &str = "Selected conversation was corrected · answering again";

#[derive(Clone)]
struct PendingIntent {
    question: QuestionState,
    task: ContextTask,
    // Only the latest text request may be repeated. Never retain a frame or
    // admit later transcript, profile or suggestion text into that request,
    // unless a correction withdrew the saved context. It is rebuilt then.
    text_context: Option<Arc<TextContext>>,
    manual: bool,
    visual: VisualIntent,
    detailed: bool,
    /// The request expands an earlier answer, and says so in its directions.
    expanded: bool,
    speculative: bool,
    /// Set when this attempt starts an unfinished answer over, after a
    /// correction withdrew the words behind it. It takes this identity, which
    /// is the answer's own, so Stop and the request that asked for it stay
    /// bound to the same answer.
    renews: Option<GenerationIdentity>,
    created_at: f64,
}

impl PendingIntent {
    /// People ask while somebody speaks, and a recognizer rewords live speech
    /// until it is final. A deliberate question may use those words once. A
    /// renewed answer keeps to final ones, so it cannot be withdrawn again
    /// for the same reason. So does a question about a screen, because its
    /// approved frame is sent only once, and a summary, which people keep.
    fn live_speech(&self) -> LiveSpeech {
        if !self.manual {
            LiveSpeech::UntilFinal
        } else if self.renews.is_some()
            || self.visual.is_requested()
            || matches!(self.task, ContextTask::Summary(_))
        {
            LiveSpeech::Omit
        } else {
            LiveSpeech::MayContinue
        }
    }

    /// Whether this starts over a request about the conversation, rather than
    /// a typed question that can be answered without one.
    fn renews_help_with_conversation(&self) -> bool {
        self.renews.is_some() && self.question.text == conversation_question(self.task, false).text
    }

    /// Whether starting over left such a request with no conversation to rest on.
    fn lost_its_subject(&self, snapshot: &ContextSnapshot) -> bool {
        self.renews_help_with_conversation()
            && snapshot
                .provenance
                .iter()
                .all(|section| section.segment_ids.is_empty())
    }

    /// Whether the user asked for help with a question heard in the meeting.
    fn about_detected_question(&self) -> bool {
        self.manual && self.question.trigger_reason != QuestionTrigger::Manual
    }

    /// Ask about the conversation as a whole once the detected question
    /// behind a deliberate request is no longer what was said.
    fn ask_about_conversation(&mut self) {
        if self.about_detected_question() {
            self.question = conversation_question(self.task, self.visual.is_requested());
        }
    }
}

/// What a deliberate request asks when no typed or detected question does.
pub(crate) fn conversation_question(task: ContextTask, visual: bool) -> QuestionState {
    QuestionState::manual(match task {
        ContextTask::Answer if visual => {
            "Explain the selected screen and answer the current conversation question."
        }
        ContextTask::Answer => "What is the most useful response to the current conversation?",
        ContextTask::Hint => "Answer the current conversation question.",
        ContextTask::Say => "Suggest what I can say next.",
        ContextTask::Clarify => "Suggest questions I can ask to clarify.",
        ContextTask::Summary(_) => "Summarize the selected meeting period.",
    })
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
    written_summary: Option<Arc<WrittenSummary>>,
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
            written_summary: None,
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

    /// The conversation no longer asks this detected question. An automatic
    /// answer goes with it. A deliberate request stays, because the user
    /// asked for help and not for the detector's reading of a sentence. It
    /// rests on watched words, which [`Self::context_invalidated`] follows.
    pub fn question_invalidated(&self, id: QuestionId) {
        let mut st = self.state.lock();
        let mut changed = false;
        if let Some(mut intent) = st.pending.take_if(|intent| intent.question.id == id) {
            if intent.about_detected_question() {
                // A repeated request carries its question in the saved context.
                if intent.text_context.is_none() {
                    intent.ask_about_conversation();
                }
                st.pending = Some(intent);
            } else {
                st.discard_pending(&intent);
                changed = true;
            }
        }
        if let Some(mut attempt) = st.retry.take_if(|retry| retry.intent.question.id == id) {
            let unfinished = Self::stoppable_answer(&st) == Some(attempt.generation);
            if self.keeps_evidence(&st, &attempt) {
                st.retry = Some(attempt);
            } else if attempt.intent.about_detected_question() && (unfinished || attempt.available)
            {
                attempt.intent.text_context = None;
                attempt.intent.ask_about_conversation();
                st.retry = Some(attempt);
                if unfinished {
                    self.renew_or_explain(&mut st);
                    return;
                }
            } else {
                changed = true;
            }
        }
        // A deliberate answer keeps the identity it began with even after it
        // moves on to the conversation. The question in that name is no
        // longer what it answers, so only an attempt dropped above ends here.
        let current = st.fence.active().is_some_and(|active| {
            active.question_id == id
                && st
                    .retry
                    .as_ref()
                    .is_none_or(|retry| retry.generation != active.generation_id)
        });
        if current && st.speculation.is_pending() {
            self.invalidate_speculation(&mut st);
        } else if current {
            self.invalidate_foreground(&mut st, false);
            st.diagnostics.status = "Cancelled".into();
        }
        if current || changed {
            self.publish_answer(&st);
        }
    }

    /// Whether the words given to a deliberate request are still what was said.
    fn keeps_evidence(&self, st: &GenerationState, attempt: &RetryAttempt) -> bool {
        let context = match &attempt.intent.text_context {
            Some(saved) => Some(saved.id),
            None => st.answer_context_id,
        };
        attempt.intent.about_detected_question()
            && context.is_some_and(|id| self.conversation.lock().generation_context_is_current(id))
    }

    /// Whether the latest answer failed before its first word and may be
    /// asked again. An answer that was stopped or paused is left to its end.
    fn failed_without_text(st: &GenerationState) -> bool {
        let latest = st
            .presentation
            .latest_replacement()
            .or_else(|| st.presentation.displayed());
        st.retry.as_ref().is_some_and(|retry| {
            retry.available
                && latest.is_some_and(|answer| {
                    answer.id() == retry.generation && answer.lifecycle == AnswerLifecycle::Failed
                })
        })
    }

    /// Whether the user asked for the answer that is still being written.
    fn awaits_deliberate_answer(st: &GenerationState) -> bool {
        let unfinished = Self::stoppable_answer(st);
        st.retry
            .as_ref()
            .is_some_and(|retry| retry.intent.manual && Some(retry.generation) == unfinished)
    }

    /// The words behind an unfinished deliberate answer were corrected.
    /// Nothing written from them may stay, but the question was asked and is
    /// owed an answer. Start the same answer over once, on finalized words.
    /// When that is not possible, say what happened and offer a retry.
    fn renew_or_explain(&self, st: &mut GenerationState) {
        let Some(identity) = st.fence.active() else {
            return;
        };
        let Some(attempt) = st.retry.as_mut() else {
            return;
        };
        attempt.intent.text_context = None;
        let renewed = attempt.intent.renews.take().is_some();
        if renewed || attempt.intent.visual.is_requested() {
            self.fail_locked(st, identity, RunError::ConversationChanged);
            self.invalidate_foreground(st, false);
            return;
        }
        // Pinned words from the withdrawn part keep their name, and the
        // answer that replaces them behind the pin needs one of its own.
        let pinned = st.presentation.is_pinned()
            && st
                .presentation
                .displayed()
                .is_some_and(|answer| answer.identity == identity);
        let identity = if pinned {
            let question = &attempt.intent.question;
            GenerationIdentity::new(self.session_epoch, question.id, question.revision)
        } else {
            identity
        };
        attempt.generation = identity.generation_id;
        let intent = PendingIntent {
            renews: Some(identity),
            ..attempt.intent.clone()
        };
        self.invalidate_foreground(st, false);
        Self::begin_presentation(st, identity, intent.question.clone());
        // This takes the place of an automatic question waiting for the
        // answer to finish. By then that question would be out of date.
        st.pending = Some(intent);
        st.diagnostics.status = ANSWERING_AGAIN.into();
        self.publish_answer(st);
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
                expanded: false,
                question,
                manual,
                speculative: false,
                renews: None,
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
        if intent.renews_help_with_conversation()
            && self.conversation.lock().is_first_sentence_unfinished()
        {
            // The answer starts over on final words and there are none yet.
            st.pending = Some(intent);
            return;
        }
        if !intent.manual
            && monotonic_uptime_seconds() - intent.created_at > MAX_AUTOMATIC_WAIT_SECONDS
        {
            st.discard_pending(&intent);
            self.publish_answer(&st);
            return;
        }

        let identity = match intent.renews {
            Some(identity) => {
                st.fence.resume(identity);
                identity
            }
            None => st.fence.begin(self.session_epoch, &intent.question),
        };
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
            } else if intent.renews.is_some() {
                ANSWERING_AGAIN.to_string()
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

    /// Start over an answer that waited for the first sentence to end.
    fn start_renewed_if_possible(self: &Arc<Self>) {
        let waits = self
            .state
            .lock()
            .pending
            .as_ref()
            .is_some_and(|intent| intent.renews.is_some());
        if waits {
            self.start_pending_if_possible();
        }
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
                    st.written_summary = None;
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
