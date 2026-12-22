//! A speculative prefix stays private until the final turn matches. Confirmation
//! consumes the buffer and leaves an ordinary answer, including its retry snapshot.

use super::{
    GenerationCoordinator, GenerationState, PendingIntent, RetryAttempt, TextContext, VisualIntent,
};
use crate::{GenerationDiagnostics, SpeculationDiagnostics};
use freely_audio::monotonic_uptime_seconds;
use freely_core::{
    AnswerLifecycle, AudioSource, ContextTask, ConversationTurn, ConversationUpdate,
    IntentHeuristics, QuestionId, QuestionState, QuestionTrigger, SpeculationGate, TurnId,
};
use std::sync::Arc;
use uuid::Uuid;

struct Candidate {
    turn: TurnId,
    material: String,
    since: f64,
}

struct BufferedAnswer {
    context: Option<Arc<TextContext>>,
    previous_diagnostics: Option<GenerationDiagnostics>,
    text: String,
    completed: bool,
}

pub(super) struct Speculation {
    gate: SpeculationGate,
    candidate: Option<Candidate>,
    last_turn: Option<TurnId>,
    pending: Option<BufferedAnswer>,
    pub(super) diagnostics: SpeculationDiagnostics,
}

impl Speculation {
    pub(super) fn new(enabled: bool) -> Self {
        Self {
            gate: SpeculationGate::new(enabled),
            candidate: None,
            last_turn: None,
            pending: None,
            diagnostics: SpeculationDiagnostics::default(),
        }
    }

    pub(super) fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn context_id(&self) -> Option<Uuid> {
        self.pending
            .as_ref()?
            .context
            .as_ref()
            .map(|context| context.id)
    }

    pub(super) fn buffer(&mut self) -> Option<&mut String> {
        self.pending.as_mut().map(|answer| &mut answer.text)
    }

    pub(super) fn save_context(&mut self, context: Arc<TextContext>) {
        if let Some(answer) = &mut self.pending {
            answer.context = Some(context);
        }
    }

    pub(super) fn complete(&mut self) -> bool {
        let Some(answer) = &mut self.pending else {
            return false;
        };
        answer.completed = true;
        true
    }

    pub(super) fn discard(&mut self) {
        if self.pending.take().is_some() {
            self.diagnostics.discarded += 1;
        }
        self.gate.cancel();
    }

    fn is_stable(&mut self, turn: &ConversationTurn, now: f64) -> bool {
        let material = IntentHeuristics::material_text(&turn.text);
        if let Some(candidate) = &self.candidate {
            if candidate.turn == turn.id && candidate.material == material {
                return now - candidate.since >= 0.3;
            }
        }
        self.candidate = Some(Candidate {
            turn: turn.id,
            material,
            since: now,
        });
        false
    }

    fn still_valid(&self, turn: &ConversationTurn, now: f64) -> bool {
        !turn.has_audio_gap
            && self.candidate.as_ref().is_some_and(|candidate| {
                candidate.turn == turn.id
                    && now - candidate.since <= 10.0
                    && candidate.material == IntentHeuristics::material_text(&turn.text)
            })
    }
}

impl GenerationState {
    pub(super) fn previous_answer_diagnostics(&self) -> Option<&GenerationDiagnostics> {
        let previous = self
            .speculation
            .pending
            .as_ref()?
            .previous_diagnostics
            .as_ref()?;
        // Screen revocation can discard a displayed answer or its frozen replacement
        // while a text-only prefix is still running. Never restore their metadata.
        let answer = self
            .presentation
            .latest_replacement()
            .or_else(|| self.presentation.displayed())?;
        (previous.request_id == Some(answer.id().raw_value())).then_some(previous)
    }
}

impl GenerationCoordinator {
    pub(super) fn retire_speculation(&self, st: &mut GenerationState) {
        if let Some(id) = st.speculation.context_id() {
            self.conversation.lock().discard_speculative_context(id);
        }
        if st.pending.as_ref().is_some_and(|intent| intent.speculative) {
            st.pending = None;
        }
        st.speculation.discard();
    }

    /// Cancelling a hidden prefix leaves the visible answer and its controls intact.
    pub(super) fn invalidate_speculation(&self, st: &mut GenerationState) {
        let previous = st.previous_answer_diagnostics().cloned();
        self.retire_speculation(st);
        st.cancel_attempt(false);
        if let Some(previous) = previous {
            st.diagnostics = previous;
        } else {
            st.diagnostics.status = "Speculation discarded".into();
        }
    }

    pub fn speculation_diagnostics(&self) -> SpeculationDiagnostics {
        self.state.lock().speculation.diagnostics
    }

    pub fn observe_transcript(self: &Arc<Self>, update: &ConversationUpdate, now: f64) {
        self.start_renewed_if_possible();
        let mut st = self.state.lock();
        if !st.active || !st.options.experimental_speculation || !st.options.automatic_answers {
            return;
        }
        let latest = update
            .turns
            .iter()
            .rev()
            .find(|turn| turn.source == AudioSource::SystemAudio);
        if st.speculation.is_pending() {
            match latest {
                Some(turn) if st.speculation.still_valid(turn, now) => {
                    if turn.is_final {
                        st.active_question_end = Some(turn.end_time);
                    }
                }
                _ => {
                    self.invalidate_speculation(&mut st);
                    self.publish_answer(&st);
                }
            }
            return;
        }

        let Some(turn) = latest else {
            return;
        };
        if st.foreground().is_some()
            || st.pending.is_some()
            || turn.is_final
            || turn.has_audio_gap
            || now - turn.end_time > 2.0
            || st.speculation.last_turn == Some(turn.id)
            || Self::needs_screen(&turn.text)
            || turn.text.split_whitespace().take(6).count() < 6
            || IntentHeuristics::classify(&turn.text, false).is_none()
            || !st.speculation.is_stable(turn, now)
        {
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
            .gate
            .begin(&question, self.session_epoch, true)
            .is_none()
        {
            return;
        }
        st.speculation.last_turn = Some(turn.id);
        st.speculation.pending = Some(BufferedAnswer {
            context: None,
            previous_diagnostics: st
                .presentation
                .displayed()
                .is_some()
                .then(|| st.diagnostics.clone()),
            text: String::new(),
            completed: false,
        });
        st.speculation.diagnostics.requests += 1;
        st.pending = Some(PendingIntent {
            question,
            task: ContextTask::Answer,
            text_context: None,
            manual: false,
            visual: VisualIntent::None,
            detailed: false,
            expanded: false,
            speculative: true,
            renews: None,
            created_at: monotonic_uptime_seconds(),
        });
        st.cancel_summary();
        drop(st);
        self.start_pending_if_possible();
    }

    pub(super) fn try_confirm_speculation(
        &self,
        st: &mut GenerationState,
        question: &QuestionState,
    ) -> bool {
        // A queued prefix waiting for a summary's cleanup has no context yet.
        // Never promote the preceding answer's generation or context in its place.
        let Some(pending) = &st.speculation.pending else {
            return false;
        };
        let (Some(identity), Some(saved)) = (st.fence.active(), &pending.context) else {
            return false;
        };
        let mut conversation = self.conversation.lock();
        if !st.speculation.gate.update(question, self.session_epoch)
            || !conversation.confirm_speculative_context(saved.id)
        {
            return false;
        }
        st.answer_context_id = Some(saved.id);
        let buffered = st.speculation.pending.take().expect("confirmed prefix");
        st.speculation.gate.cancel();
        st.speculation.diagnostics.reused += 1;
        st.retry = Some(RetryAttempt {
            generation: identity.generation_id,
            intent: PendingIntent {
                question: question.clone(),
                task: ContextTask::Answer,
                text_context: buffered.context,
                manual: false,
                visual: VisualIntent::None,
                detailed: false,
                expanded: false,
                speculative: false,
                renews: None,
                created_at: monotonic_uptime_seconds(),
            },
            available: false,
        });
        Self::begin_presentation(st, identity, question.clone());
        self.trace_automatic_help(identity, question);
        if !buffered.text.is_empty()
            && st.presentation.append(&buffered.text, identity)
            && !buffered.text.trim().is_empty()
        {
            self.mark_first_publication_locked(st, identity);
        }
        if buffered.completed {
            let usage = st.diagnostics.usage.and_then(Self::core_usage);
            st.presentation
                .finish(identity, AnswerLifecycle::Completed, usage, None);
            st.diagnostics.status = "Completed".into();
            self.record_suggestion(st, identity, &mut conversation);
        } else {
            st.diagnostics.status = "Streaming".into();
        }
        self.publish_answer(st);
        true
    }
}
