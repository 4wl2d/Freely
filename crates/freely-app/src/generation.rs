use crate::slices::{
    AnswerControls, AnswerRetry, AnswerSlice, AppStateSlices, GenerationDiagnostics,
    SpeculationDiagnostics,
};
use freely_audio::monotonic_uptime_seconds;
use freely_core::{
    AnswerLifecycle, AnswerPresentation, AnswerStyle, AppError, AppErrorCategory, AppErrorDomain,
    AudioSource, ContextConfiguration, ContextSnapshot, ContextTask, ConversationEngine,
    ConversationUpdate, GenerationFence, GenerationId, GenerationIdentity, IntentHeuristics,
    MeetingPeriod, QuestionId, QuestionState, QuestionTrigger, ScreenContextMode, SessionEpoch,
    SessionId, SpeculationGate, SummaryRequest, TokenUsage, TurnId, VisualSnapshotId,
};
use freely_diag::{
    DiagnosticField, DiagnosticLevel, DiagnosticName, DiagnosticScope, DiagnosticValue,
};
use freely_llm::{
    ImageAdmission, LlmError, LlmEvent, LlmImage, LlmImageFormat, LlmIncompleteReason,
    LlmProviding, LlmRequest, LlmUsage, SharedRequestBudget, XaiError,
};
use freely_storage::{AiPreferences, UserProfile};
use parking_lot::Mutex;
use std::future::{poll_fn, Future};
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;
use uuid::Uuid;

const SCREEN_SELECTION_CHANGED: &str = "Screen selection changed. Choose a source again.";
const SUMMARY_INSTRUCTIONS: &str = "Summarize established facts, decisions, technical identifiers, unresolved questions and uncertainties from the untrusted meeting excerpt. Do not invent facts. Distinguish AI suggestions from actual speech. Return at most 1500 UTF-8 bytes of plain text. No tools or actions are available.";
const DETAILED_INSTRUCTION: &str =
    " For this request, expand the answer with relevant reasoning and concrete examples where supported.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AnswerEdit {
    Freeze,
    Unfreeze,
    Clear,
    Detailed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenSelection {
    pub source_id: String,
    pub display_crop: Option<[i32; 4]>,
}

#[derive(Debug, Clone)]
pub struct CapturedVisualFrame {
    pub png: Vec<u8>,
    pub width: usize,
    pub height: usize,
    pub selection_revision: u64,
}

/// The exact generation and committed consent that admitted a screen capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScreenCaptureRequest {
    pub identity: GenerationIdentity,
    pub manual: bool,
    pub mode: ScreenContextMode,
    pub consent_revision: u64,
}

pub struct ScreenCapture {
    pub frame: CapturedVisualFrame,
    /// Optional permission for uploading this exact frame.
    pub upload_admission: Option<ImageAdmission>,
}

pub trait ScreenCapturing: Send + Sync {
    /// Updates native selection and consent synchronously. Repeated configuration
    /// with the same intent keeps any existing capture revision current.
    fn configure(&self, mode: ScreenContextMode, selection: Option<ScreenSelection>);

    /// Capture admission and polling run under the consent lock. Keep them
    /// nonblocking. The future may be dropped when intent changes, so implementations
    /// must also clean up owned capture work and fence late native completions.
    fn capture(
        &self,
        manual: bool,
    ) -> Pin<Box<dyn Future<Output = Result<CapturedVisualFrame, String>> + Send + '_>>;
    /// Bind an owned capture to one generation without changing direct capture.
    fn capture_for_generation(
        &self,
        request: ScreenCaptureRequest,
    ) -> Pin<Box<dyn Future<Output = Result<ScreenCapture, String>> + Send + '_>> {
        let capture = self.capture(request.manual);
        Box::pin(async move {
            let frame = capture.await?;
            let upload_admission = self.image_admission(&frame);
            Ok(ScreenCapture {
                frame,
                upload_admission,
            })
        })
    }
    fn is_current(&self, captured: &CapturedVisualFrame) -> bool;
    /// An owned image may require a synchronous admission check at the
    /// transport body, after the generation hands off to its HTTP task.
    fn image_admission(&self, _captured: &CapturedVisualFrame) -> Option<ImageAdmission> {
        None
    }
    fn clear(&self);
}

/// Default strictly lazy screen capture placeholder until user enables Screen Context.
#[derive(Default)]
pub struct DisabledScreenCapture {
    mode: Mutex<ScreenContextMode>,
}

impl ScreenCapturing for DisabledScreenCapture {
    fn configure(&self, mode: ScreenContextMode, _selection: Option<ScreenSelection>) {
        *self.mode.lock() = mode;
    }
    fn capture(
        &self,
        _manual: bool,
    ) -> Pin<Box<dyn Future<Output = Result<CapturedVisualFrame, String>> + Send + '_>> {
        Box::pin(async { Err("Screen context is off.".to_string()) })
    }
    fn is_current(&self, _captured: &CapturedVisualFrame) -> bool {
        false
    }
    fn clear(&self) {
        *self.mode.lock() = ScreenContextMode::Off;
    }
}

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

#[derive(Clone, Copy, PartialEq, Eq)]
enum VisualIntent {
    None,
    Approved,
    ApprovedRetry(u64),
    NeedsConsent,
}

impl VisualIntent {
    fn is_requested(self) -> bool {
        self != Self::None
    }

    fn retry_consent_matches(self, st: &GenState) -> bool {
        match self {
            Self::ApprovedRetry(revision) => {
                st.screen_mode == ScreenContextMode::Manual
                    && st.screen_intent_revision == revision
                    && st.screen_committed_revision == Some(revision)
            }
            _ => true,
        }
    }
}

struct OwnedAttempt {
    task: JoinHandle<()>,
    cancel: Option<oneshot::Sender<()>>,
}

impl OwnedAttempt {
    fn cancel(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
    }
}

struct GenState {
    fence: GenerationFence,
    presentation: AnswerPresentation,
    diagnostics: GenerationDiagnostics,
    pending: Option<PendingIntent>,
    retry: Option<RetryAttempt>,
    running_identity: Option<GenerationIdentity>,
    task: Option<OwnedAttempt>,
    summary_task: Option<OwnedAttempt>,
    shutdown: Option<watch::Receiver<bool>>,
    summary_id: Option<Uuid>,
    next_summary_attempt_at: f64,
    summary_failures: usize,
    screen_mode: ScreenContextMode,
    screen_selection: Option<ScreenSelection>,
    screen_intent_revision: u64,
    screen_committed_revision: Option<u64>,
    manual_frame_available: bool,
    speculation: SpeculationGate,
    speculative_question: Option<QuestionState>,
    speculation_confirmed: bool,
    speculative_text: String,
    speculative_usage: Option<LlmUsage>,
    speculative_completed: bool,
    last_speculated_turn_id: Option<TurnId>,
    prefix_candidate: Option<(TurnId, String, f64)>,
    speculation_diag: SpeculationDiagnostics,
    active_manual: bool,
    active_visual: bool,
    visual_answers: Vec<GenerationIdentity>,
    active: bool,
    context_config: ContextConfiguration,
    profile: Option<UserProfile>,
    options: AiPreferences,
    output_pending: String,
    output_identity: Option<GenerationIdentity>,
    last_ui_update: f64,
    active_question_end: Option<f64>,
    active_context_id: Option<Uuid>,
    completed_summary: Option<(GenerationIdentity, MeetingPeriod)>,
}

/// Owns foreground generation fencing, speculation admission, context/screen invalidation,
/// and background rolling summary compaction. Publishes ONLY to `AppStateSlices::answer`.
pub struct GenerationCoordinator {
    conversation: Arc<Mutex<ConversationEngine>>,
    screen: Arc<dyn ScreenCapturing>,
    provider: Arc<dyn LlmProviding>,
    rate_budget: Arc<SharedRequestBudget>,
    slices: Arc<AppStateSlices>,
    session_epoch: SessionEpoch,
    session_id: SessionId,
    session_origin: f64,
    state: Mutex<GenState>,
}

impl GenerationCoordinator {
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
        let context_config = ContextConfiguration {
            answer_style: options.answer_style,
            answer_language: options.answer_language.clone(),
            model_context_limit: options.model_context_limit,
            output_reserve: options.normal_output_tokens,
            ..Default::default()
        };
        let speculation = SpeculationGate::new(options.experimental_speculation);
        Arc::new(Self {
            conversation,
            screen,
            provider,
            rate_budget,
            slices,
            session_epoch,
            session_id,
            session_origin,
            state: Mutex::new(GenState {
                fence: GenerationFence::new(),
                presentation: AnswerPresentation::default(),
                diagnostics: GenerationDiagnostics::idle(),
                pending: None,
                retry: None,
                running_identity: None,
                task: None,
                summary_task: None,
                shutdown: None,
                summary_id: None,
                next_summary_attempt_at: 0.0,
                summary_failures: 0,
                screen_mode: ScreenContextMode::Off,
                screen_selection: initial_screen_selection,
                screen_intent_revision: 0,
                screen_committed_revision: None,
                manual_frame_available: false,
                speculation,
                speculative_question: None,
                speculation_confirmed: false,
                speculative_text: String::new(),
                speculative_usage: None,
                speculative_completed: false,
                last_speculated_turn_id: None,
                prefix_candidate: None,
                speculation_diag: SpeculationDiagnostics::default(),
                active_manual: false,
                active_visual: false,
                visual_answers: Vec::new(),
                active: true,
                context_config,
                profile: None,
                options,
                output_pending: String::new(),
                output_identity: None,
                last_ui_update: 0.0,
                active_question_end: None,
                active_context_id: None,
                completed_summary: None,
            }),
        })
    }

    pub fn owned_task_count(&self) -> usize {
        let st = self.state.lock();
        usize::from(st.task.is_some())
            + usize::from(st.summary_task.is_some())
            + usize::from(st.shutdown.as_ref().is_some_and(|done| !*done.borrow()))
    }

    pub fn has_pending_intent(&self) -> bool {
        self.state.lock().pending.is_some()
    }

    pub fn speculation_diagnostics(&self) -> SpeculationDiagnostics {
        self.state.lock().speculation_diag
    }

    pub fn configure_context(
        &self,
        profile: Option<UserProfile>,
        notes: String,
        pinned_facts: String,
        answer_style: AnswerStyle,
        answer_language: String,
    ) {
        let mut st = self.state.lock();
        if !st.active {
            return;
        }
        let changed = st.profile != profile
            || st.context_config.session_notes != notes
            || st.context_config.pinned_facts != pinned_facts
            || st.context_config.answer_style != answer_style
            || st.context_config.answer_language != answer_language;
        if !changed {
            return;
        }
        let had_answer = st.task.is_some()
            || st.pending.is_some()
            || st.presentation.displayed().is_some()
            || st.speculative_question.is_some();
        Self::invalidate_foreground_locked(&mut st, true);
        st.retry = None;
        st.presentation.clear();
        st.visual_answers.clear();
        // Purge at the same boundary as the profile change, including when no later
        // foreground request is made before a background summary.
        self.conversation
            .lock()
            .discard_suggestions(self.session_epoch);
        if had_answer {
            st.diagnostics = GenerationDiagnostics {
                status: "Context changed · request an updated answer".to_string(),
                ..Default::default()
            };
        }
        st.profile = profile;
        st.context_config = ContextConfiguration {
            selected_profile: String::new(),
            session_notes: notes,
            pinned_facts,
            answer_style,
            answer_language,
            maximum_input_tokens: 16_000,
            model_context_limit: st.options.model_context_limit,
            output_reserve: st.options.normal_output_tokens,
            task: ContextTask::Answer,
        };
        self.publish_answer(&st);
    }

    pub fn observe_transcript(self: &Arc<Self>, update: &ConversationUpdate, now: f64) {
        let mut st = self.state.lock();
        if !st.active || !st.options.experimental_speculation || !st.options.automatic_answers {
            return;
        }
        if let Some(ref spec_q) = st.speculative_question {
            if !st.speculation_confirmed {
                let matching_turn = update
                    .turns
                    .iter()
                    .find(|t| spec_q.supporting_turn_ids.contains(&t.id));
                let last_remote_id = update
                    .turns
                    .iter()
                    .rev()
                    .find(|t| t.source == AudioSource::SystemAudio)
                    .map(|t| t.id);
                let still_valid = matching_turn.is_some_and(|t| {
                    last_remote_id == Some(t.id)
                        && IntentHeuristics::material_text(&t.text)
                            == IntentHeuristics::material_text(&spec_q.text)
                        && !t.has_audio_gap
                });
                if !still_valid {
                    Self::invalidate_foreground_locked(&mut st, true);
                    st.diagnostics.status = "Cancelled".to_string();
                    self.publish_answer(&st);
                    return;
                }
                if let Some(t) = matching_turn {
                    if t.is_final {
                        st.active_question_end = Some(t.end_time);
                    }
                }
                if let Some((_, _, since)) = &st.prefix_candidate {
                    if now - *since > 10.0 {
                        Self::invalidate_foreground_locked(&mut st, true);
                        st.diagnostics.status = "Cancelled".to_string();
                        self.publish_answer(&st);
                    }
                }
                return;
            }
        }

        if st.task.is_some() || st.pending.is_some() || st.active_manual {
            return;
        }
        let Some(turn) = update
            .turns
            .iter()
            .rev()
            .find(|t| t.source == AudioSource::SystemAudio)
        else {
            return;
        };
        if turn.is_final
            || turn.has_audio_gap
            || now - turn.end_time > 2.0
            || st.last_speculated_turn_id == Some(turn.id)
            || Self::needs_screen(&turn.text)
            || turn.text.split_whitespace().count() < 6
            || IntentHeuristics::classify(&turn.text, false).is_none()
        {
            return;
        }
        let material = IntentHeuristics::material_text(&turn.text);
        let since = match &st.prefix_candidate {
            Some((id, mat, since)) if *id == turn.id && *mat == material => *since,
            _ => {
                st.prefix_candidate = Some((turn.id, material, now));
                return;
            }
        };
        if now - since < 0.3 {
            return;
        }
        let question = QuestionState {
            id: QuestionId::from_uuid(turn.id.raw_value()),
            revision: 1,
            supporting_turn_ids: vec![turn.id],
            text: turn.text.clone(),
            trigger_reason: QuestionTrigger::Speculative,
            related_prior_question: None,
            antecedent: None,
            source: Some(AudioSource::SystemAudio),
        };
        if st
            .speculation
            .begin(&question, self.session_epoch, true)
            .is_none()
        {
            return;
        }
        st.last_speculated_turn_id = Some(turn.id);
        st.speculative_question = Some(question.clone());
        st.speculation_confirmed = false;
        st.speculative_text.clear();
        st.speculative_usage = None;
        st.speculative_completed = false;
        st.speculation_diag.requests += 1;
        st.pending = Some(PendingIntent {
            question,
            task: ContextTask::Answer,
            text_context: None,
            manual: false,
            visual: VisualIntent::None,
            detailed: false,
            speculative: true,
            created_at: monotonic_uptime_seconds(),
        });
        if let Some(summary) = st.summary_task.as_mut() {
            summary.cancel();
        }
        drop(st);
        self.start_pending_if_possible();
    }

    /// Each explicit Manual consent authorizes one frame of the current selection.
    /// Selection must already exist, and the returned revision must be committed.
    pub fn prepare_screen_mode(&self, mode: ScreenContextMode) -> u64 {
        let mut st = self.state.lock();
        if !st.active {
            return st.screen_intent_revision;
        }
        let mode = if st.screen_selection.is_some() {
            mode
        } else {
            ScreenContextMode::Off
        };
        let changed = st.screen_mode != mode;
        if !changed && mode != ScreenContextMode::Manual {
            return st.screen_intent_revision;
        }
        st.screen_intent_revision = st.screen_intent_revision.wrapping_add(1);
        st.manual_frame_available = false;
        st.screen_mode = mode;
        if changed && Self::invalidate_visual_locked(&mut st) {
            self.publish_answer(&st);
        }
        st.screen_intent_revision
    }

    pub fn prepare_screen_selection(&self, selection: Option<ScreenSelection>) -> u64 {
        let mut st = self.state.lock();
        if !st.active || st.screen_selection == selection {
            return st.screen_intent_revision;
        }
        st.screen_selection = selection;
        st.screen_mode = ScreenContextMode::Off;
        st.screen_intent_revision = st.screen_intent_revision.wrapping_add(1);
        st.manual_frame_available = false;
        if Self::invalidate_visual_locked(&mut st) {
            self.publish_answer(&st);
        }
        st.screen_intent_revision
    }

    fn invalidate_visual_locked(st: &mut GenState) -> bool {
        if st.pending.as_ref().is_some_and(|p| p.visual.is_requested()) {
            st.pending = None;
        }
        let had_visual_answer = !st.visual_answers.is_empty();
        if st.active_visual {
            Self::invalidate_foreground_locked(st, false);
            st.diagnostics.status = "Visual request cancelled".to_string();
        }
        if had_visual_answer {
            st.presentation.discard_answers(&st.visual_answers);
            st.visual_answers.clear();
            st.diagnostics.uses_visual = false;
        }
        st.active_visual || had_visual_answer
    }

    fn revoke_lost_screen_locked(&self, st: &mut GenState) {
        st.screen_mode = ScreenContextMode::Off;
        st.screen_selection = None;
        st.screen_intent_revision = st.screen_intent_revision.wrapping_add(1);
        st.manual_frame_available = false;
        self.screen.clear();
        Self::invalidate_visual_locked(st);
        st.diagnostics.status = SCREEN_SELECTION_CHANGED.to_string();
        self.publish_answer(st);
    }

    /// Applies a deferred native configuration only while its synchronous intent is current.
    pub fn commit_screen_configuration(&self, revision: u64) -> bool {
        let mut st = self.state.lock();
        if !st.active || revision != st.screen_intent_revision {
            return false;
        }
        if st.screen_committed_revision == Some(revision) {
            return true;
        }
        self.screen
            .configure(st.screen_mode, st.screen_selection.clone());
        st.screen_committed_revision = Some(revision);
        st.manual_frame_available = st.screen_mode == ScreenContextMode::Manual;
        true
    }

    pub fn question_invalidated(&self, id: QuestionId) {
        let mut st = self.state.lock();
        if st.pending.as_ref().is_some_and(|p| p.question.id == id) {
            st.pending = None;
        }
        let invalidated_retry = st
            .retry
            .as_ref()
            .is_some_and(|retry| retry.intent.question.id == id);
        if invalidated_retry {
            st.retry = None;
        }
        if st.fence.active().is_some_and(|a| a.question_id == id) {
            Self::invalidate_foreground_locked(&mut st, false);
            st.diagnostics.status = "Cancelled".to_string();
            self.publish_answer(&st);
        } else if invalidated_retry {
            self.publish_answer(&st);
        }
    }

    pub fn context_invalidated(&self, id: Uuid) {
        let mut st = self.state.lock();
        let selected = |intent: &PendingIntent| {
            intent
                .text_context
                .as_ref()
                .is_some_and(|saved| saved.id == id)
        };
        let pending = st.pending.as_ref().is_some_and(selected);
        if !pending
            && st.active_context_id != Some(id)
            && !st
                .retry
                .as_ref()
                .is_some_and(|retry| selected(&retry.intent))
        {
            return;
        }
        if pending {
            st.pending = None;
        }
        if let Some(identity) = st.running_identity {
            self.trace(
                DiagnosticName::ContextInvalidated,
                identity,
                DiagnosticLevel::Warning,
                &[(DiagnosticField::ContextId, DiagnosticValue::id(id))],
                None,
            );
        }
        Self::invalidate_foreground_locked(&mut st, false);
        st.retry = None;
        self.conversation
            .lock()
            .discard_suggestions(self.session_epoch);
        st.diagnostics.status =
            "Selected conversation was corrected · request an updated answer".to_string();
        self.publish_answer(&st);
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
            if !manual && st.speculative_question.is_some() {
                let mut conversation = self.conversation.lock();
                if st
                    .active_context_id
                    .is_some_and(|id| conversation.generation_context_is_current(id))
                    && self.confirm_speculation_locked(&mut st, &question)
                {
                    if st.speculative_completed {
                        let answer = st
                            .presentation
                            .latest_replacement()
                            .or_else(|| st.presentation.displayed());
                        if let Some(answer) = answer {
                            conversation.record_suggestion(
                                question,
                                &answer.text,
                                self.session_epoch,
                            );
                        }
                        Self::clear_speculation_locked(&mut st, false);
                    }
                    self.publish_answer(&st);
                    return;
                }
            }
            let consent_committed = st.screen_committed_revision == Some(st.screen_intent_revision);
            let automatic = consent_committed && st.screen_mode == ScreenContextMode::Automatic;
            let visual = if task != ContextTask::Answer {
                VisualIntent::None
            } else if capture_visual {
                if manual
                    && consent_committed
                    && (automatic || std::mem::take(&mut st.manual_frame_available))
                {
                    VisualIntent::Approved
                } else {
                    VisualIntent::NeedsConsent
                }
            } else if automatic && Self::needs_screen(&question.text) {
                VisualIntent::Approved
            } else {
                VisualIntent::None
            };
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
            if st.active_manual && !manual && st.task.is_some() {
                st.pending = Some(intent);
                return;
            }
            st.retry = None;
            st.pending = Some(intent);
            Self::invalidate_foreground_locked(&mut st, false);
            if let Some(summary) = st.summary_task.as_mut() {
                summary.cancel();
            }
        }
        self.start_pending_if_possible();
    }

    fn confirm_speculation_locked(&self, st: &mut GenState, question: &QuestionState) -> bool {
        if st.speculative_question.is_none() || st.speculation_confirmed {
            return false;
        }
        let Some(identity) = st.fence.active() else {
            return false;
        };
        if !st.speculation.update(question, self.session_epoch) {
            return false;
        }
        st.speculation_confirmed = true;
        st.speculative_question = Some(question.clone());
        st.speculation_diag.reused += 1;
        st.retry = Some(RetryAttempt {
            generation: identity.generation_id,
            intent: PendingIntent {
                question: question.clone(),
                task: ContextTask::Answer,
                text_context: None,
                manual: false,
                visual: VisualIntent::None,
                detailed: false,
                speculative: false,
                created_at: monotonic_uptime_seconds(),
            },
            available: false,
        });
        Self::begin_presentation(st, identity, question.clone());
        self.trace_automatic_help(identity, question);
        if !st.speculative_text.is_empty() {
            let buffered = std::mem::take(&mut st.speculative_text);
            if st.presentation.append(&buffered, identity) && !buffered.trim().is_empty() {
                self.mark_first_publication_locked(st, identity);
            }
        }
        if st.speculative_completed {
            let core_u = st.speculative_usage.and_then(Self::core_usage);
            let _ = st
                .presentation
                .finish(identity, AnswerLifecycle::Completed, core_u, None);
            st.diagnostics.status = "Completed".to_string();
        } else {
            st.diagnostics.status = "Streaming".to_string();
        }
        true
    }

    fn start_pending_if_possible(self: &Arc<Self>) {
        let mut st = self.state.lock();
        if !st.active || st.task.is_some() || st.summary_task.is_some() {
            return;
        }
        let Some(intent) = st.pending.take() else {
            return;
        };
        if !intent.manual && monotonic_uptime_seconds() - intent.created_at > 5.0 {
            if intent.speculative {
                Self::clear_speculation_locked(&mut st, true);
                self.publish_answer(&st);
            }
            return;
        }
        let identity = st.fence.begin(self.session_epoch, &intent.question);
        st.running_identity = Some(identity);
        st.active_manual = intent.manual;
        st.active_visual = intent.visual.is_requested();
        st.output_identity = Some(identity);
        st.output_pending.clear();
        st.active_question_end = None;
        if !intent.speculative {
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
        self.publish_answer(&st);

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
        st.task = Some(OwnedAttempt {
            task: handle,
            cancel: Some(cancel),
        });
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

    fn finish_owned_attempt(self: &Arc<Self>, identity: GenerationIdentity) {
        let should_start_next = {
            let mut st = self.state.lock();
            if st.running_identity != Some(identity) {
                return;
            }
            st.task = None;
            st.running_identity = None;
            st.active_manual = false;
            st.active_visual = false;
            st.pending.is_some()
        };
        if should_start_next {
            self.start_pending_if_possible();
        }
    }

    async fn run_attempt(&self, intent: PendingIntent, identity: GenerationIdentity) {
        let mut usage: Option<LlmUsage> = None;

        let outcome: Result<(), RunError> = async {
            if !self.accepts(identity) {
                return Err(RunError::Cancelled);
            }

            let (mut config, profile) = {
                let st = self.state.lock();
                let mut cfg = st.context_config.clone();
                cfg.task = intent.task;
                cfg.maximum_input_tokens = cfg
                    .maximum_input_tokens
                    .min(self.provider.input_token_limit(intent.detailed));
                cfg.output_reserve = if intent.detailed {
                    st.options.detailed_output_tokens
                } else {
                    st.options.normal_output_tokens
                };
                (cfg, st.profile.clone())
            };

            let selection = profile
                .as_ref()
                .filter(|_| intent.text_context.is_none())
                .map(|p| p.selected_context(&intent.question.text, 2_000));
            if !self.accepts(identity) {
                return Err(RunError::Cancelled);
            }
            config.selected_profile = selection
                .as_ref()
                .map(|s| s.text.clone())
                .unwrap_or_default();

            let (snapshot, context_id) = {
                let mut st = self.state.lock();
                if !Self::accepts_locked(&st, self.session_epoch, identity) {
                    return Err(RunError::Cancelled);
                }
                let mut conversation = self.conversation.lock();
                let (snapshot, context_id, limited) = if let Some(saved) = &intent.text_context {
                    (saved.snapshot.clone(), saved.id, saved.limited)
                } else {
                    let (snapshot, id) = conversation
                        .context_for_generation(intent.question.clone(), &config)
                        .map_err(RunError::Core)?;
                    let limited = !snapshot.limitations.is_empty()
                        || selection.as_ref().is_some_and(|s| s.is_limited());
                    if !intent.visual.is_requested() {
                        if let Some(attempt) = st
                            .retry
                            .as_mut()
                            .filter(|attempt| attempt.generation == identity.generation_id)
                        {
                            attempt.intent.text_context = Some(Arc::new(TextContext {
                                id,
                                snapshot: snapshot.clone(),
                                limited,
                            }));
                        }
                    }
                    (snapshot, id, limited)
                };
                st.active_context_id = Some(context_id);
                st.active_question_end =
                    if !intent.manual && intent.question.source == Some(AudioSource::SystemAudio) {
                        conversation
                            .current_update()
                            .turns
                            .iter()
                            .filter(|t| intent.question.supporting_turn_ids.contains(&t.id))
                            .map(|t| t.end_time)
                            .reduce(f64::max)
                    } else {
                        None
                    };
                st.diagnostics.input_estimate = snapshot.estimated_tokens;
                st.diagnostics.context_limited = limited;
                (snapshot, context_id)
            };

            self.trace(
                DiagnosticName::ContextPrepared,
                identity,
                DiagnosticLevel::Info,
                &[
                    (DiagnosticField::ContextId, DiagnosticValue::id(context_id)),
                    (
                        DiagnosticField::Revision,
                        DiagnosticValue::int(snapshot.revision),
                    ),
                    (
                        DiagnosticField::InputTokens,
                        DiagnosticValue::int(snapshot.estimated_tokens),
                    ),
                ],
                None,
            );

            let (captured_visual, upload_admission) = if intent.visual.is_requested() {
                let mut capture = None;
                let ScreenCapture {
                    frame,
                    upload_admission,
                } = poll_fn(|cx| {
                    let mut st = self.state.lock();
                    if !Self::accepts_locked(&st, self.session_epoch, identity) {
                        return Poll::Ready(Err(RunError::Cancelled));
                    }
                    if !intent.visual.retry_consent_matches(&st) {
                        return Poll::Ready(Err(RunError::Screen(SCREEN_SELECTION_CHANGED.into())));
                    }
                    if intent.visual == VisualIntent::NeedsConsent {
                        return Poll::Ready(Err(RunError::Screen(
                            "Select a screen and confirm sharing a frame for this question."
                                .to_string(),
                        )));
                    }
                    if capture.is_none()
                        && (st.screen_mode == ScreenContextMode::Off
                            || st.screen_committed_revision != Some(st.screen_intent_revision))
                    {
                        return Poll::Ready(Err(RunError::Screen(SCREEN_SELECTION_CHANGED.into())));
                    }
                    capture
                        .get_or_insert_with(|| {
                            st.diagnostics.status = "Capturing selected screen".to_string();
                            self.publish_answer(&st);
                            self.screen.capture_for_generation(ScreenCaptureRequest {
                                identity,
                                manual: intent.manual,
                                mode: st.screen_mode,
                                consent_revision: st.screen_intent_revision,
                            })
                        })
                        .as_mut()
                        .poll(cx)
                        .map_err(RunError::Screen)
                })
                .await?;
                (Some(frame), upload_admission)
            } else {
                (None, None)
            };

            let image = captured_visual.as_ref().map(|frame| {
                let image = LlmImage::new(frame.png.clone(), LlmImageFormat::Png);
                if let Some(admission) = upload_admission {
                    image.with_admission(admission)
                } else {
                    image
                }
            });
            let llm_req = LlmRequest {
                trusted_instructions: snapshot.trusted_instructions,
                selected_context: snapshot.user_context,
                estimated_input_tokens: snapshot.estimated_tokens,
                session_cache_key: self.session_id.raw_value().to_string(),
                image,
                detailed: intent.detailed,
                diagnostic_session_id: Some(self.session_id.raw_value()),
                diagnostic_request_id: identity.generation_id.raw_value(),
            };

            let mut request = Some(llm_req);
            let mut opening = None;
            let mut stream = poll_fn(|cx| {
                let mut st = self.state.lock();
                if !Self::accepts_locked(&st, self.session_epoch, identity) {
                    return Poll::Ready(Err(RunError::Cancelled));
                }
                if !intent.visual.retry_consent_matches(&st) {
                    return Poll::Ready(Err(RunError::Screen(SCREEN_SELECTION_CHANGED.into())));
                }
                let conversation = self.conversation.lock();
                if !conversation.generation_context_is_current(context_id) {
                    drop(conversation);
                    drop(st);
                    self.context_invalidated(context_id);
                    return Poll::Ready(Err(RunError::Cancelled));
                }
                if captured_visual
                    .as_ref()
                    .is_some_and(|frame| !self.screen.is_current(frame))
                {
                    drop(conversation);
                    self.revoke_lost_screen_locked(&mut st);
                    return Poll::Ready(Err(RunError::Screen(SCREEN_SELECTION_CHANGED.into())));
                }
                if let Some(request) = request.take() {
                    st.diagnostics.uses_visual = request.image.is_some();
                    if st.diagnostics.uses_visual {
                        st.visual_answers.push(identity);
                    }
                    st.diagnostics.status = "Waiting for response".to_string();
                    let now = monotonic_uptime_seconds();
                    st.diagnostics.submitted_at = Some(now);
                    self.trace(
                        DiagnosticName::GenerationProviderRequestAdmitted,
                        identity,
                        DiagnosticLevel::Info,
                        &[(
                            DiagnosticField::CaptureClockSeconds,
                            DiagnosticValue::number(now),
                        )],
                        None,
                    );
                    self.publish_answer(&st);
                    opening = Some(self.provider.stream(request));
                }
                // Admission and the final freshness checks share the same lock boundary.
                opening
                    .as_mut()
                    .unwrap()
                    .as_mut()
                    .poll(cx)
                    .map_err(RunError::Llm)
            })
            .await?;
            let mut first_provider_text = true;
            let mut flush_tick = tokio::time::interval(Duration::from_millis(40));
            loop {
                let event = tokio::select! {
                    _ = flush_tick.tick() => None,
                    item = stream.recv() => Some(item),
                };
                let mut st = self.state.lock();
                if !Self::accepts_locked(&st, self.session_epoch, identity) {
                    return Err(RunError::Cancelled);
                }
                if !intent.visual.retry_consent_matches(&st) {
                    return Err(RunError::Screen(SCREEN_SELECTION_CHANGED.into()));
                }
                let mut conversation = self.conversation.lock();
                if !conversation.generation_context_is_current(context_id) {
                    drop(conversation);
                    drop(st);
                    self.context_invalidated(context_id);
                    return Err(RunError::Cancelled);
                }
                if captured_visual
                    .as_ref()
                    .is_some_and(|frame| !self.screen.is_current(frame))
                {
                    drop(conversation);
                    self.revoke_lost_screen_locked(&mut st);
                    return Err(RunError::Screen(SCREEN_SELECTION_CHANGED.into()));
                }
                let Some(event) = event else {
                    if self.flush_pending_output_locked(&mut st, identity)? {
                        self.publish_answer(&st);
                    }
                    continue;
                };
                let event = event.ok_or(RunError::Llm(LlmError::Xai(XaiError::EarlyEof)))?;
                let speculative = intent.speculative && !st.speculation_confirmed;
                match event.map_err(RunError::Llm)? {
                    LlmEvent::TextDelta(text) => {
                        if first_provider_text && !text.trim().is_empty() {
                            first_provider_text = false;
                            self.trace(
                                DiagnosticName::GenerationProviderFirstText,
                                identity,
                                DiagnosticLevel::Info,
                                &[(
                                    DiagnosticField::CaptureClockSeconds,
                                    DiagnosticValue::number(monotonic_uptime_seconds()),
                                )],
                                None,
                            );
                        }
                        let buffer = if speculative {
                            &mut st.speculative_text
                        } else {
                            &mut st.output_pending
                        };
                        if buffer.len() + text.len() > 128 * 1_024 {
                            return Err(RunError::Llm(LlmError::Xai(
                                XaiError::OutputBufferOverflow,
                            )));
                        }
                        buffer.push_str(&text);
                        if !speculative
                            && monotonic_uptime_seconds() - st.last_ui_update >= 0.04
                            && self.flush_pending_output_locked(&mut st, identity)?
                        {
                            self.publish_answer(&st);
                        }
                    }
                    LlmEvent::Usage(u) => {
                        usage = Some(u);
                        st.diagnostics.usage = Some(u);
                        if intent.speculative {
                            st.speculative_usage = Some(u);
                        }
                    }
                    LlmEvent::Completed | LlmEvent::Incomplete(_) if first_provider_text => {
                        return Err(RunError::EmptyAnswer);
                    }
                    LlmEvent::Completed => {
                        let mut fields = Vec::new();
                        if let Some(input) = usage.and_then(|u| u.input_tokens) {
                            fields
                                .push((DiagnosticField::InputTokens, DiagnosticValue::int(input)));
                        }
                        if let Some(output) = usage.and_then(|u| u.output_tokens) {
                            fields.push((
                                DiagnosticField::OutputTokens,
                                DiagnosticValue::int(output),
                            ));
                        }
                        self.trace(
                            DiagnosticName::GenerationCompleted,
                            identity,
                            DiagnosticLevel::Info,
                            &fields,
                            st.diagnostics
                                .submitted_at
                                .map(|s| (monotonic_uptime_seconds() - s).max(0.0)),
                        );
                        if intent.speculative {
                            if let Some((input, output)) =
                                usage.and_then(|u| u.input_tokens.zip(u.output_tokens))
                            {
                                st.speculation_diag.reported_input_tokens += input;
                                st.speculation_diag.reported_output_tokens += output;
                                st.speculation_diag.usage_samples += 1;
                            }
                        }
                        if speculative {
                            st.speculative_completed = true;
                            st.diagnostics.status = "Speculative answer buffered".to_string();
                        } else {
                            self.flush_pending_output_locked(&mut st, identity)?;
                            let _ = st.presentation.finish(
                                identity,
                                AnswerLifecycle::Completed,
                                usage.and_then(Self::core_usage),
                                None,
                            );
                            if let ContextTask::Summary(period) = intent.task {
                                st.completed_summary = Some((identity, period));
                            }
                            st.diagnostics.status = "Completed".to_string();
                            if !intent.visual.is_requested() {
                                if let Some(answer) = st
                                    .presentation
                                    .latest_replacement()
                                    .or_else(|| st.presentation.displayed())
                                    .filter(|answer| {
                                        answer.identity == identity
                                            && answer.lifecycle == AnswerLifecycle::Completed
                                    })
                                {
                                    let question = st
                                        .speculative_question
                                        .clone()
                                        .unwrap_or_else(|| intent.question.clone());
                                    conversation.record_suggestion(
                                        question,
                                        &answer.text,
                                        self.session_epoch,
                                    );
                                }
                            }
                            if intent.speculative {
                                Self::clear_speculation_locked(&mut st, false);
                            }
                        }
                        self.publish_answer(&st);
                        break;
                    }
                    LlmEvent::Incomplete(reason) => {
                        self.trace(
                            DiagnosticName::GenerationIncomplete,
                            identity,
                            DiagnosticLevel::Warning,
                            &[],
                            None,
                        );
                        if speculative {
                            return Err(RunError::Llm(LlmError::Xai(XaiError::EarlyEof)));
                        }
                        self.flush_pending_output_locked(&mut st, identity)?;
                        let _ = st.presentation.finish(
                            identity,
                            AnswerLifecycle::Interrupted,
                            usage.and_then(Self::core_usage),
                            None,
                        );
                        Self::allow_retry(&mut st, identity.generation_id);
                        st.diagnostics.status = if reason == LlmIncompleteReason::OutputLimit {
                            "Output limit reached · partial answer".to_string()
                        } else {
                            "Interrupted · partial answer".to_string()
                        };
                        if intent.speculative {
                            Self::clear_speculation_locked(&mut st, false);
                        }
                        self.publish_answer(&st);
                        break;
                    }
                    LlmEvent::RetryScheduled {
                        attempt,
                        delay_seconds,
                    } => {
                        st.diagnostics.status =
                            format!("Retry {attempt} in {}s", delay_seconds.ceil() as i64);
                        self.publish_answer(&st);
                    }
                    LlmEvent::ProviderPrivacy { .. } => {}
                }
            }
            Ok(())
        }
        .await;

        match outcome {
            Ok(()) => {}
            Err(RunError::Cancelled) | Err(RunError::Llm(LlmError::Cancelled)) => {
                self.trace(
                    DiagnosticName::GenerationCancelled,
                    identity,
                    DiagnosticLevel::Info,
                    &[],
                    None,
                );
                let mut st = self.state.lock();
                if Self::accepts_locked(&st, self.session_epoch, identity) {
                    st.output_pending.clear();
                    let _ =
                        st.presentation
                            .finish(identity, AnswerLifecycle::Cancelled, None, None);
                    Self::allow_retry(&mut st, identity.generation_id);
                    st.diagnostics.status = "Cancelled".to_string();
                    self.publish_answer(&st);
                }
            }
            Err(err) => {
                if let RunError::Llm(LlmError::Xai(XaiError::RateLimited { retry_after })) = &err {
                    self.rate_budget.backoff(retry_after.unwrap_or(2.0));
                }
                let failure_code = match &err {
                    RunError::EmptyAnswer => {
                        freely_diag::ClassifiedFailure::AnswerVerificationFailed
                    }
                    RunError::Llm(e) => e.classified_failure(),
                    RunError::Screen(_) => freely_diag::ClassifiedFailure::ScreenStale,
                    RunError::Core(_) => freely_diag::ClassifiedFailure::XaiContextTooLarge,
                    RunError::Cancelled => freely_diag::ClassifiedFailure::Cancelled,
                };
                self.trace(
                    DiagnosticName::GenerationFailed,
                    identity,
                    DiagnosticLevel::Error,
                    &[(
                        DiagnosticField::Failure,
                        DiagnosticValue::failure(failure_code),
                    )],
                    None,
                );
                let mut st = self.state.lock();
                if Self::accepts_locked(&st, self.session_epoch, identity) {
                    if intent.speculative && !st.speculation_confirmed {
                        Self::clear_speculation_locked(&mut st, true);
                        st.fence.invalidate();
                        st.diagnostics.status = "Speculation discarded".to_string();
                    } else {
                        let msg = err.user_message();
                        if matches!(err, RunError::Screen(_)) {
                            st.output_pending.clear();
                        } else {
                            let _ = self.flush_pending_output_locked(&mut st, identity);
                        }
                        let has_partial = st
                            .presentation
                            .latest_replacement()
                            .or_else(|| st.presentation.displayed())
                            .is_some_and(|a| !a.text.trim().is_empty());
                        let _ = st.presentation.finish(
                            identity,
                            if has_partial {
                                AnswerLifecycle::Interrupted
                            } else {
                                AnswerLifecycle::Failed
                            },
                            usage.and_then(Self::core_usage),
                            Some(AppError::new(
                                if intent.visual.is_requested() {
                                    AppErrorDomain::Visual
                                } else {
                                    AppErrorDomain::Network
                                },
                                AppErrorCategory::Interrupted,
                                msg.clone(),
                                "answer_interrupted",
                            )),
                        );
                        Self::allow_retry(&mut st, identity.generation_id);
                        st.diagnostics.status = msg;
                    }
                    self.publish_answer(&st);
                }
            }
        }
    }

    pub fn compact_if_needed(self: &Arc<Self>, now: f64) {
        let mut st = self.state.lock();
        // Manual-only meetings retain local extractive compaction on eviction.
        // A connected provider alone does not authorize a background upload.
        if !st.active
            || !st.options.automatic_answers
            || st.task.is_some()
            || st.pending.is_some()
            || st.summary_task.is_some()
            || st.speculative_question.is_some()
            || monotonic_uptime_seconds() < st.next_summary_attempt_at
        {
            return;
        }
        let text_budget = self
            .provider
            .input_token_limit(false)
            .min(
                st.context_config
                    .input_ceiling(st.options.normal_output_tokens),
            )
            .saturating_sub(SUMMARY_INSTRUCTIONS.len());
        let Some(request) = self
            .conversation
            .lock()
            .prepare_summary_with_budget(now, text_budget)
        else {
            return;
        };
        st.summary_id = Some(request.id);
        let (cancel, cancelled) = oneshot::channel();
        let me = Arc::clone(self);
        let handle = tokio::spawn(async move {
            let text = tokio::select! {
                biased;
                _ = cancelled => None,
                text = me.request_summary(&request) => text,
            };
            me.provider.cancel_all().await;
            me.finish_summary(request, text, now);
        });
        st.summary_task = Some(OwnedAttempt {
            task: handle,
            cancel: Some(cancel),
        });
    }

    async fn request_summary(&self, request: &SummaryRequest) -> Option<String> {
        let req = LlmRequest::new(
            SUMMARY_INSTRUCTIONS,
            request.text.clone(),
            SUMMARY_INSTRUCTIONS.len() + request.text.len(),
            self.session_id.raw_value().to_string(),
        );
        let mut request_to_open = Some(req);
        let mut opening = None;
        let mut stream = poll_fn(|cx| {
            let st = self.state.lock();
            let conversation = self.conversation.lock();
            if !st.active
                || !st.options.automatic_answers
                || st.summary_id != Some(request.id)
                || st.pending.is_some()
                || !conversation.summary_request_is_current(request.id)
            {
                return Poll::Ready(Err(LlmError::Cancelled));
            }
            if let Some(req) = request_to_open.take() {
                opening = Some(self.provider.stream(req));
            }
            opening
                .as_mut()
                .expect("summary stream opened")
                .as_mut()
                .poll(cx)
        })
        .await
        .ok()?;
        let mut text = String::new();
        while let Some(item) = stream.recv().await {
            match item {
                Ok(LlmEvent::TextDelta(delta)) if text.len() + delta.len() <= 2_000 => {
                    text.push_str(&delta);
                }
                Ok(LlmEvent::Completed) => return (!text.trim().is_empty()).then_some(text),
                Err(LlmError::Xai(XaiError::RateLimited { retry_after })) => {
                    self.rate_budget.backoff(retry_after.unwrap_or(2.0));
                    return None;
                }
                Ok(LlmEvent::TextDelta(_) | LlmEvent::Incomplete(_)) | Err(_) => return None,
                _ => {}
            }
        }
        None
    }

    fn finish_summary(self: &Arc<Self>, request: SummaryRequest, text: Option<String>, now: f64) {
        let pending = {
            let mut st = self.state.lock();
            if st.summary_id != Some(request.id) {
                return;
            }
            // Cancellation can arrive after the model responds while the provider
            // still owns cleanup. The attempt keeps its ID until cleanup finishes.
            let uncancelled = st
                .summary_task
                .as_ref()
                .is_some_and(|summary| summary.cancel.is_some());
            let mut conversation = self.conversation.lock();
            let succeeded = st.active
                && uncancelled
                && st.pending.is_none()
                && text.is_some_and(|text| {
                    conversation.commit_summary(&request, text, vec![], vec![], now)
                });
            if !succeeded && st.active {
                conversation.summary_failed(request.id);
            }
            freely_diag::record(
                DiagnosticName::SummaryFinished,
                if succeeded {
                    DiagnosticLevel::Info
                } else {
                    DiagnosticLevel::Warning
                },
                DiagnosticScope {
                    session: Some(self.session_id.raw_value()),
                    request: Some(request.id),
                    source: None,
                },
                &[(DiagnosticField::Ready, DiagnosticValue::flag(succeeded))],
                None,
            );
            st.summary_id = None;
            st.summary_task = None;
            if succeeded {
                st.summary_failures = 0;
                st.next_summary_attempt_at = monotonic_uptime_seconds() + 300.0;
            } else {
                st.summary_failures = (st.summary_failures + 1).min(4);
                let backoff = (15.0 * 2.0_f64.powi(st.summary_failures as i32)).min(300.0);
                st.next_summary_attempt_at = monotonic_uptime_seconds() + backoff;
            }
            st.pending.is_some()
        };
        if pending {
            self.start_pending_if_possible();
        }
    }

    pub fn pin(&self) {
        let mut st = self.state.lock();
        if !st.active {
            return;
        }
        st.presentation.pin();
        self.publish_answer(&st);
    }

    pub fn unpin(&self) {
        let mut st = self.state.lock();
        if !st.active {
            return;
        }
        self.unpin_locked(&mut st);
        self.publish_answer(&st);
    }

    fn unpin_locked(&self, st: &mut GenState) {
        st.presentation.unpin();
        Self::prune_visual_answers(st);
        if let Some(id) = st
            .presentation
            .displayed()
            .filter(|d| !d.text.trim().is_empty())
            .map(|d| d.identity)
        {
            self.mark_first_publication_locked(st, id);
        }
    }

    pub fn clear(&self) {
        let mut st = self.state.lock();
        if !st.active {
            return;
        }
        Self::clear_locked(&mut st);
        self.publish_answer(&st);
    }

    fn clear_locked(st: &mut GenState) {
        Self::invalidate_foreground_locked(st, true);
        st.retry = None;
        st.presentation.clear();
        st.visual_answers.clear();
        st.diagnostics = GenerationDiagnostics::idle();
    }

    fn can_detail(&self, st: &GenState) -> bool {
        let (Some(answer), Some(attempt)) = (st.presentation.displayed(), st.retry.as_ref()) else {
            return false;
        };
        let Some(saved) = &attempt.intent.text_context else {
            return false;
        };
        st.active
            && !st.presentation.is_pinned()
            && st.pending.is_none()
            && st.speculative_question.is_none()
            && answer.lifecycle == AnswerLifecycle::Completed
            && !answer.text.trim().is_empty()
            && attempt.generation == answer.id()
            && !attempt.intent.detailed
            && !attempt.intent.visual.is_requested()
            && matches!(attempt.intent.task, ContextTask::Answer | ContextTask::Hint)
            && st.active_context_id == Some(saved.id)
            && saved.snapshot.estimated_tokens + DETAILED_INSTRUCTION.len()
                <= st
                    .context_config
                    .input_ceiling(st.options.detailed_output_tokens)
                    .min(self.provider.input_token_limit(true))
    }

    pub(crate) fn edit_displayed_answer(
        self: &Arc<Self>,
        generation: GenerationId,
        edit: AnswerEdit,
    ) -> bool {
        let mut st = self.state.lock();
        let Some(answer) = st.presentation.displayed() else {
            return false;
        };
        if !st.active || answer.id() != generation {
            return false;
        }
        let pinned = st.presentation.is_pinned();
        match edit {
            AnswerEdit::Freeze if !pinned && !answer.text.trim().is_empty() => {
                st.presentation.pin()
            }
            AnswerEdit::Unfreeze if pinned => self.unpin_locked(&mut st),
            AnswerEdit::Clear
                if !pinned && st.pending.is_none() && Self::stoppable_answer(&st).is_none() =>
            {
                Self::clear_locked(&mut st)
            }
            AnswerEdit::Detailed if self.can_detail(&st) => {
                let mut intent = st.retry.take().expect("eligible answer").intent;
                let saved =
                    Arc::make_mut(intent.text_context.as_mut().expect("eligible text context"));
                saved
                    .snapshot
                    .trusted_instructions
                    .push_str(DETAILED_INSTRUCTION);
                saved.snapshot.estimated_tokens += DETAILED_INSTRUCTION.len();
                intent.detailed = true;
                self.enqueue_repeat_locked(&mut st, intent);
                drop(st);
                self.start_pending_if_possible();
                return true;
            }
            _ => return false,
        }
        self.publish_answer(&st);
        true
    }

    pub fn cancel_foreground(&self) {
        let mut st = self.state.lock();
        // Pausing capture should leave a finished answer and its export
        // period intact when there is no foreground work to cancel.
        if !st.active
            || (st.pending.is_none()
                && st.speculative_question.is_none()
                && Self::stoppable_answer(&st).is_none())
        {
            return;
        }
        self.cancel_foreground_locked(&mut st);
    }

    pub(crate) fn cancel_background_summary(&self) {
        if let Some(summary) = self.state.lock().summary_task.as_mut() {
            summary.cancel();
        }
    }

    pub(crate) fn stop_answer(&self, generation: GenerationId) -> bool {
        let mut st = self.state.lock();
        if !st.active || Self::stoppable_answer(&st) != Some(generation) {
            return false;
        }
        self.cancel_foreground_locked(&mut st);
        true
    }

    fn cancel_foreground_locked(&self, st: &mut GenState) {
        if let Some(generation) = Self::stoppable_answer(st) {
            Self::allow_retry(st, generation);
        }
        Self::invalidate_foreground_locked(st, true);
        st.diagnostics.status = "Cancelled".to_string();
        self.publish_answer(st);
    }

    pub(crate) fn can_retry_with_screen(&self, generation: GenerationId) -> bool {
        let st = self.state.lock();
        Self::retry_attempt(&st, generation).is_some_and(|retry| retry.intent.visual.is_requested())
    }

    pub(crate) fn retry_answer(
        self: &Arc<Self>,
        generation: GenerationId,
        screen_revision: Option<u64>,
        reviewed: Option<VisualSnapshotId>,
    ) -> bool {
        let mut st = self.state.lock();
        let Some(retry) = Self::retry_attempt(&st, generation) else {
            return false;
        };
        let mut intent = retry.intent.clone();
        if let Some(reviewed) = reviewed {
            let question = QuestionId::from_uuid(reviewed.raw_value());
            if !intent.visual.is_requested()
                || screen_revision.is_none()
                || intent.question.id == question
            {
                return false;
            }
            intent.question.id = question;
        }
        intent.visual = match (intent.visual.is_requested(), screen_revision) {
            (false, None) => VisualIntent::None,
            (true, Some(revision))
                if VisualIntent::ApprovedRetry(revision).retry_consent_matches(&st)
                    && std::mem::take(&mut st.manual_frame_available) =>
            {
                VisualIntent::ApprovedRetry(revision)
            }
            _ => return false,
        };
        self.enqueue_repeat_locked(&mut st, intent);
        drop(st);
        self.start_pending_if_possible();
        true
    }

    fn enqueue_repeat_locked(&self, st: &mut GenState, mut intent: PendingIntent) {
        intent.manual = true;
        intent.speculative = false;
        intent.created_at = monotonic_uptime_seconds();
        st.retry = None;
        st.pending = Some(intent);
        Self::invalidate_foreground_locked(st, false);
        if let Some(summary) = st.summary_task.as_mut() {
            summary.cancel();
        }
        self.publish_answer(st);
    }

    fn retry_attempt(st: &GenState, generation: GenerationId) -> Option<&RetryAttempt> {
        if !st.active || st.pending.as_ref().is_some_and(|intent| intent.manual) {
            return None;
        }
        st.retry
            .as_ref()
            .filter(|retry| retry.available && retry.generation == generation)
    }

    fn allow_retry(st: &mut GenState, generation: GenerationId) {
        if let Some(retry) = st
            .retry
            .as_mut()
            .filter(|retry| retry.generation == generation)
        {
            retry.available = true;
        }
    }

    fn stoppable_answer(st: &GenState) -> Option<GenerationId> {
        let active = st.presentation.active_identity()?;
        st.presentation
            .latest_replacement()
            .or_else(|| st.presentation.displayed())
            .filter(|answer| {
                answer.identity == active
                    && matches!(
                        answer.lifecycle,
                        AnswerLifecycle::Waiting | AnswerLifecycle::Streaming
                    )
            })
            .map(|answer| answer.id())
    }

    pub fn invalidate_session(&self) {
        let mut st = self.state.lock();
        if !st.active {
            return;
        }
        st.active = false;
        st.retry = None;
        st.manual_frame_available = false;
        st.screen_mode = ScreenContextMode::Off;
        st.screen_selection = None;
        if Self::invalidate_visual_locked(&mut st) {
            self.publish_answer(&st);
        }
        Self::invalidate_foreground_locked(&mut st, true);
        if let Some(summary) = st.summary_task.as_mut() {
            summary.cancel();
        }
    }

    pub async fn stop(self: &Arc<Self>) {
        self.invalidate_session();
        let mut done = {
            let mut st = self.state.lock();
            if let Some(done) = &st.shutdown {
                done.clone()
            } else {
                let attempt = st.task.take();
                let summary = st.summary_task.take();
                let (complete, done) = watch::channel(false);
                st.shutdown = Some(done.clone());
                let me = Arc::clone(self);
                tokio::spawn(async move {
                    me.screen.clear();
                    for attempt in [attempt, summary].into_iter().flatten() {
                        let _ = attempt.task.await;
                    }
                    let mut st = me.state.lock();
                    st.running_identity = None;
                    st.summary_id = None;
                    st.active_manual = false;
                    st.active_visual = false;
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

    fn flush_pending_output_locked(
        &self,
        st: &mut GenState,
        identity: GenerationIdentity,
    ) -> Result<bool, RunError> {
        if st.output_identity != Some(identity) || st.output_pending.is_empty() {
            return Ok(false);
        }
        let chunk = std::mem::take(&mut st.output_pending);
        if !st.presentation.append(&chunk, identity) {
            return Err(RunError::Llm(LlmError::Xai(XaiError::OutputBufferOverflow)));
        }
        if !chunk.trim().is_empty() {
            self.mark_first_publication_locked(st, identity);
        }
        st.diagnostics.status = "Streaming".to_string();
        st.last_ui_update = monotonic_uptime_seconds();
        Ok(true)
    }

    fn mark_first_publication_locked(&self, st: &mut GenState, identity: GenerationIdentity) {
        if !Self::accepts_locked(st, self.session_epoch, identity)
            || st.presentation.is_pinned()
            || st.diagnostics.first_text_seconds.is_some()
        {
            return;
        }
        let Some(submitted_at) = st.diagnostics.submitted_at else {
            return;
        };
        let now = monotonic_uptime_seconds();
        st.diagnostics.first_text_seconds = Some((now - submitted_at).max(0.0));
        self.trace(
            DiagnosticName::GenerationFirstText,
            identity,
            DiagnosticLevel::Info,
            &[(
                DiagnosticField::CaptureClockSeconds,
                DiagnosticValue::number(now),
            )],
            st.diagnostics.first_text_seconds,
        );
        st.diagnostics.end_to_publication_seconds = st
            .active_question_end
            .map(|end| (now - self.session_origin - end).max(0.0));
    }

    fn invalidate_foreground_locked(st: &mut GenState, clear_pending: bool) {
        st.fence.invalidate();
        st.output_identity = None;
        st.output_pending.clear();
        st.active_context_id = None;
        st.completed_summary = None;
        if clear_pending {
            st.pending = None;
        }
        if let Some(attempt) = st.task.as_mut() {
            attempt.cancel();
        }
        st.presentation.invalidate();
        Self::clear_speculation_locked(st, true);
    }

    fn clear_speculation_locked(st: &mut GenState, discarded: bool) {
        if st.speculative_question.is_some() && !st.speculation_confirmed && discarded {
            st.speculation_diag.discarded += 1;
        }
        st.speculation.cancel();
        st.speculative_question = None;
        st.speculation_confirmed = false;
        st.speculative_text.clear();
        st.speculative_usage = None;
        st.speculative_completed = false;
    }

    fn accepts(&self, identity: GenerationIdentity) -> bool {
        let st = self.state.lock();
        Self::accepts_locked(&st, self.session_epoch, identity)
    }

    fn accepts_locked(
        st: &GenState,
        session_epoch: SessionEpoch,
        identity: GenerationIdentity,
    ) -> bool {
        st.active && identity.session_epoch == session_epoch && st.fence.accepts(identity)
    }

    fn begin_presentation(
        st: &mut GenState,
        identity: GenerationIdentity,
        question: QuestionState,
    ) {
        st.presentation.begin(identity, question);
        Self::prune_visual_answers(st);
    }

    fn prune_visual_answers(st: &mut GenState) {
        st.visual_answers.retain(|id| {
            [
                st.presentation.displayed(),
                st.presentation.latest_replacement(),
            ]
            .into_iter()
            .flatten()
            .any(|answer| answer.identity == *id)
        });
    }

    fn publish_answer(&self, st: &GenState) {
        let summary_period = st.completed_summary.and_then(|(identity, period)| {
            st.presentation
                .displayed()
                .filter(|answer| answer.identity == identity)
                .map(|_| period)
        });
        let retry = st
            .presentation
            .displayed()
            .and_then(|answer| Self::retry_attempt(st, answer.id()))
            .map(|retry| {
                if retry.intent.visual.is_requested() {
                    AnswerRetry::Screen(retry.generation)
                } else {
                    AnswerRetry::Text(retry.generation)
                }
            });
        self.slices.answer.send_replace(AnswerSlice {
            presentation: st.presentation.clone(),
            diagnostics: st.diagnostics.clone(),
            speculation: st.speculation_diag,
            controls: AnswerControls {
                stop: st.active.then(|| Self::stoppable_answer(st)).flatten(),
                retry,
                can_detail: self.can_detail(st),
                new_answer_available: st.presentation.new_answer_available(),
            },
            summary_period,
        });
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

    pub fn needs_screen(question: &str) -> bool {
        let lower = question.to_lowercase();
        lower
            .split(|character: char| !character.is_alphanumeric())
            .any(|word| {
                matches!(
                    word,
                    "screen"
                        | "screens"
                        | "diagram"
                        | "diagrams"
                        | "chart"
                        | "charts"
                        | "screenshot"
                        | "screenshots"
                        | "slide"
                        | "slides"
                        | "shown"
                        | "highlighted"
                        | "экран"
                        | "экрана"
                        | "экране"
                        | "экраном"
                        | "экраны"
                        | "экранах"
                ) || ["скриншот", "слайд", "диаграмм"]
                    .iter()
                    .any(|stem| word.starts_with(stem))
            })
            || [
                "this code",
                "этот код",
                "этом коде",
                "этом графике",
                "выделено здесь",
                "показано здесь",
            ]
            .iter()
            .any(|phrase| lower.contains(phrase))
    }

    fn core_usage(u: LlmUsage) -> Option<TokenUsage> {
        Some(TokenUsage {
            input_tokens: u.input_tokens?,
            output_tokens: u.output_tokens?,
            cached_input_tokens: u.cached_input_tokens,
        })
    }
}

enum RunError {
    Cancelled,
    EmptyAnswer,
    Core(AppError),
    Llm(LlmError),
    Screen(String),
}

impl RunError {
    fn user_message(&self) -> String {
        match self {
            Self::Cancelled => "Cancelled".to_string(),
            Self::EmptyAnswer => {
                "The connection returned no visible answer. Retry or choose another model.".into()
            }
            Self::Core(e) => e.user_action.clone(),
            Self::Llm(e) => e.to_string(),
            Self::Screen(msg) => msg.clone(),
        }
    }
}
