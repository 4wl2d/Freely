//! Controls and presentation snapshots are derived from the same generation.
//! Callers supply the identity they saw so an old button cannot edit a new answer.

use super::{GenerationCoordinator, GenerationState, PendingIntent, RetryAttempt, VisualIntent};
use crate::slices::{AnswerControls, AnswerRetry, AnswerSlice, GenerationDiagnostics};
use freely_audio::monotonic_uptime_seconds;
use freely_core::{
    AnswerLifecycle, ContextTask, GenerationId, GenerationIdentity, QuestionId, QuestionState,
    VisualSnapshotId,
};
use freely_diag::{DiagnosticField, DiagnosticLevel, DiagnosticName, DiagnosticValue};
use std::sync::Arc;

pub(super) const DETAILED_INSTRUCTION: &str =
    " For this request, expand the answer with relevant reasoning and concrete examples where supported.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AnswerEdit {
    Freeze,
    Unfreeze,
    Clear,
    Detailed,
}

impl GenerationCoordinator {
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

    fn unpin_locked(&self, st: &mut GenerationState) {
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
        self.clear_locked(&mut st);
        self.publish_answer(&st);
    }

    fn clear_locked(&self, st: &mut GenerationState) {
        self.invalidate_foreground(st, true);
        st.retry = None;
        // What the person removes from the page is not saved either. A summary
        // that another answer replaced was not removed.
        let removed = [
            st.presentation.displayed(),
            st.presentation.latest_replacement(),
        ];
        if st.written_summary.as_ref().is_some_and(|summary| {
            removed
                .into_iter()
                .flatten()
                .any(|answer| answer.id() == summary.generation)
        }) {
            st.written_summary = None;
        }
        st.presentation.clear();
        st.visual_answers.clear();
        st.diagnostics = GenerationDiagnostics::idle();
    }

    fn can_detail(&self, st: &GenerationState) -> bool {
        let (Some(answer), Some(attempt)) = (st.presentation.displayed(), st.retry.as_ref()) else {
            return false;
        };
        let Some(saved) = &attempt.intent.text_context else {
            return false;
        };
        st.active
            && !st.presentation.is_pinned()
            && st.pending.as_ref().is_none_or(|intent| intent.speculative)
            && answer.lifecycle == AnswerLifecycle::Completed
            && !answer.text.trim().is_empty()
            && attempt.generation == answer.id()
            && !attempt.intent.detailed
            && !attempt.intent.visual.is_requested()
            && matches!(attempt.intent.task, ContextTask::Answer | ContextTask::Hint)
            && st.answer_context_id == Some(saved.id)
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
                self.clear_locked(&mut st)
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
                intent.expanded = true;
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
                && !st.speculation.is_pending()
                && Self::stoppable_answer(&st).is_none())
        {
            return;
        }
        self.cancel_foreground_locked(&mut st);
    }

    pub(crate) fn stop_answer(&self, generation: GenerationId) -> bool {
        let mut st = self.state.lock();
        if !st.active || Self::stoppable_answer(&st) != Some(generation) {
            return false;
        }
        self.cancel_foreground_locked(&mut st);
        true
    }

    fn cancel_foreground_locked(&self, st: &mut GenerationState) {
        if st.speculation.is_pending() {
            self.invalidate_speculation(st);
            self.publish_answer(st);
            return;
        }
        if let Some(generation) = Self::stoppable_answer(st) {
            Self::allow_retry(st, generation);
        }
        self.invalidate_foreground(st, true);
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
            (true, Some(revision)) => {
                let Some(approval) = st.screen.admit_retry(revision) else {
                    return false;
                };
                approval
            }
            _ => return false,
        };
        self.enqueue_repeat_locked(&mut st, intent);
        drop(st);
        self.start_pending_if_possible();
        true
    }

    fn enqueue_repeat_locked(&self, st: &mut GenerationState, mut intent: PendingIntent) {
        intent.manual = true;
        intent.speculative = false;
        intent.renews = None;
        intent.created_at = monotonic_uptime_seconds();
        self.replace_pending(st, intent);
    }

    fn retry_attempt(st: &GenerationState, generation: GenerationId) -> Option<&RetryAttempt> {
        if !st.active || st.pending.as_ref().is_some_and(|intent| intent.manual) {
            return None;
        }
        st.retry
            .as_ref()
            .filter(|retry| retry.available && retry.generation == generation)
    }

    pub(super) fn allow_retry(st: &mut GenerationState, generation: GenerationId) {
        if let Some(retry) = st
            .retry
            .as_mut()
            .filter(|retry| retry.generation == generation)
        {
            retry.available = true;
        }
    }

    pub(super) fn stoppable_answer(st: &GenerationState) -> Option<GenerationId> {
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

    pub(super) fn mark_first_publication_locked(
        &self,
        st: &mut GenerationState,
        identity: GenerationIdentity,
    ) {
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

    pub(super) fn begin_presentation(
        st: &mut GenerationState,
        identity: GenerationIdentity,
        question: QuestionState,
    ) {
        st.presentation.begin(identity, question);
        Self::prune_visual_answers(st);
    }

    fn prune_visual_answers(st: &mut GenerationState) {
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

    pub(super) fn publish_answer(&self, st: &GenerationState) {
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
            diagnostics: st
                .previous_answer_diagnostics()
                .unwrap_or(&st.diagnostics)
                .clone(),
            speculation: st.speculation.diagnostics,
            controls: AnswerControls {
                stop: st.active.then(|| Self::stoppable_answer(st)).flatten(),
                retry,
                can_detail: self.can_detail(st),
                new_answer_available: st.presentation.new_answer_available(),
                automatic: st.retry.as_ref().is_some_and(|retry| !retry.intent.manual),
            },
            written_summary: st.written_summary.clone(),
        });
    }
}
