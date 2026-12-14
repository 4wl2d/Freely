//! Translate desktop commands into session-scoped questions and screen approvals.
//! The generation coordinator owns request scheduling and result publication.

use super::{GenerationCoordinator, ScreenSelection, SessionCoordinator, SessionState};
use crate::AnswerEdit;
use freely_audio::monotonic_uptime_seconds;
use freely_core::{
    AnswerStyle, ContextTask, GenerationId, MeetingPeriod, QuestionId, QuestionState,
    QuestionTrigger, ScreenContextMode, SessionEpoch, SessionId, SessionPhase, VisualSnapshotId,
};
use freely_storage::UserProfile;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickAction {
    Hint,
    Say,
    Clarify,
    Summary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenIntentToken {
    session_epoch: SessionEpoch,
    revision: u64,
}

impl SessionState {
    fn answers_available(&self) -> bool {
        matches!(
            self.lifecycle.phase(),
            SessionPhase::Running | SessionPhase::Recovering
        )
    }
}

impl SessionCoordinator {
    fn generator_for_request<'a>(
        &self,
        st: &'a SessionState,
    ) -> Option<&'a Arc<GenerationCoordinator>> {
        if st.answers_available() {
            return st.generation.as_ref();
        }
        self.slices.session_status.send_modify(|status| {
            status.error = Some(
                "Wait for session preparation, or start/resume a session before asking for an answer."
                    .to_string(),
            );
        });
        None
    }

    fn clear_request_error(&self, st: &SessionState) {
        // An accepted action resolves input errors but must not hide a failed audio source.
        self.slices.session_status.send_if_modified(|status| {
            let current = st.source_error();
            if status.error == current {
                return false;
            }
            status.error = current;
            true
        });
    }

    pub fn answer_now(&self, text: &str, capture_visual: bool, detailed: bool) {
        let st = self.inner.lock();
        let Some(generator) = self.generator_for_request(&st) else {
            return;
        };
        let trimmed = text.trim();
        let question = if !trimmed.is_empty() {
            QuestionState::manual(trimmed)
        } else if let Some(last) = &st.last_question {
            last.clone()
        } else {
            let turns = self.slices.transcript.borrow().turns.clone();
            let tail_start = turns.len().saturating_sub(3);
            let latest = &turns[tail_start..];
            if latest.is_empty() && !capture_visual {
                self.slices.session_status.send_modify(|s| {
                    s.error = Some("Type a question or wait for conversation context.".to_string());
                });
                return;
            }
            QuestionState {
                id: QuestionId::new(),
                revision: 1,
                supporting_turn_ids: latest.iter().map(|t| t.id).collect(),
                text: if capture_visual {
                    "Explain the selected screen and answer the current conversation question."
                        .to_string()
                } else {
                    "What is the most useful response to the current conversation?".to_string()
                },
                trigger_reason: QuestionTrigger::Manual,
                related_prior_question: None,
                antecedent: None,
                source: None,
            }
        };
        self.clear_request_error(&st);
        generator.request(question, true, capture_visual, detailed);
    }

    /// Bind an approved frame to the mirrored question for generation-specific Stop.
    pub fn answer_reviewed_screen_question(&self, text: &str, reviewed: VisualSnapshotId) -> bool {
        let trimmed = text.trim();
        let st = self.inner.lock();
        if trimmed.is_empty() {
            return false;
        }
        let Some(generation) = self.generator_for_request(&st) else {
            return false;
        };
        self.clear_request_error(&st);
        let mut question = QuestionState::manual(trimmed);
        question.id = QuestionId::from_uuid(reviewed.raw_value());
        generation.request(question, true, true, false);
        true
    }

    pub fn quick_action(&self, action: QuickAction) {
        let st = self.inner.lock();
        let Some(generator) = self.generator_for_request(&st) else {
            return;
        };
        let has_finalized_turn = self
            .slices
            .transcript
            .borrow()
            .turns
            .iter()
            .any(|turn| turn.is_final && !turn.text.trim().is_empty());
        if !has_finalized_turn {
            self.slices.session_status.send_modify(|status| {
                status.error = Some(freely_core::insufficient_conversation_context().user_action);
            });
            return;
        }
        let (task, fallback) = match action {
            QuickAction::Hint => (
                ContextTask::Hint,
                "Answer the current conversation question.",
            ),
            QuickAction::Say => (ContextTask::Say, "Suggest what I can say next."),
            QuickAction::Clarify => (
                ContextTask::Clarify,
                "Suggest questions I can ask to clarify.",
            ),
            QuickAction::Summary => {
                let elapsed = (monotonic_uptime_seconds() - st.session_origin).max(0.0);
                let period = MeetingPeriod::trailing(
                    Duration::from_secs_f64(elapsed),
                    Duration::from_secs(300),
                );
                (
                    ContextTask::Summary(period),
                    "Summarize the selected meeting period.",
                )
            }
        };
        let question = match task {
            ContextTask::Clarify | ContextTask::Summary(_) => QuestionState::manual(fallback),
            _ => st
                .last_question
                .clone()
                .unwrap_or_else(|| QuestionState::manual(fallback)),
        };
        self.clear_request_error(&st);
        generator.request_quick_action(question, task);
    }

    pub fn cancel_answer(&self) {
        if let Some(generator) = &self.inner.lock().generation {
            generator.cancel_foreground();
        }
    }

    pub fn stop_answer(&self, generation: GenerationId) -> bool {
        self.inner
            .lock()
            .generation
            .as_ref()
            .is_some_and(|generator| generator.stop_answer(generation))
    }

    pub fn can_retry_answer_with_screen(&self, generation: GenerationId) -> bool {
        let st = self.inner.lock();
        st.answers_available()
            && st
                .generation
                .as_ref()
                .is_some_and(|generator| generator.can_retry_with_screen(generation))
    }

    pub fn retry_answer(
        &self,
        generation: GenerationId,
        screen: Option<ScreenIntentToken>,
    ) -> bool {
        self.retry_answer_with_review(generation, screen, None)
    }

    /// Retry the exact failed visual attempt, binding Stop to the newly reviewed frame.
    pub fn retry_reviewed_screen_answer(
        &self,
        generation: GenerationId,
        screen: ScreenIntentToken,
        reviewed: VisualSnapshotId,
    ) -> bool {
        self.retry_answer_with_review(generation, Some(screen), Some(reviewed))
    }

    fn retry_answer_with_review(
        &self,
        generation: GenerationId,
        screen: Option<ScreenIntentToken>,
        reviewed: Option<VisualSnapshotId>,
    ) -> bool {
        let st = self.inner.lock();
        let Some(generator) = self.generator_for_request(&st) else {
            return false;
        };
        if screen.is_some_and(|screen| screen.session_epoch != st.lifecycle.epoch()) {
            return false;
        }
        if !generator.retry_answer(generation, screen.map(|screen| screen.revision), reviewed) {
            return false;
        }
        self.clear_request_error(&st);
        true
    }

    pub fn update_context(
        &self,
        profile: Option<UserProfile>,
        notes: String,
        pinned_facts: String,
        style: AnswerStyle,
        language: String,
    ) {
        if let Some(g) = self.inner.lock().generation.clone() {
            g.configure_context(profile, notes, pinned_facts, style, language);
        }
    }

    pub fn screen_session_epoch(&self, session: SessionId) -> Option<SessionEpoch> {
        let st = self.inner.lock();
        Self::matches_screen_session(&st, session).then(|| st.lifecycle.epoch())
    }

    fn matches_screen_session(st: &SessionState, session: SessionId) -> bool {
        st.generation.is_some()
            && st.lifecycle.session_id() == Some(session)
            && st.answers_available()
    }

    /// Commit a reviewed automatic source only within the session that approved it.
    pub fn commit_owned_automatic_screen(
        &self,
        session: SessionId,
        epoch: SessionEpoch,
        selection: ScreenSelection,
    ) -> bool {
        let mut st = self.inner.lock();
        if !Self::matches_screen_session(&st, session) || st.lifecycle.epoch() != epoch {
            return false;
        }
        let Some(generator) = &st.generation else {
            return false;
        };
        let revision = generator.prepare_screen_selection(Some(selection.clone()));
        if !generator.commit_screen_configuration(revision) {
            return false;
        }
        let revision = generator.prepare_screen_mode(ScreenContextMode::Automatic);
        if !generator.commit_screen_configuration(revision) {
            return false;
        }
        st.selected_screen = Some(selection);
        true
    }

    pub fn prepare_screen_consent(&self, mode: ScreenContextMode) -> ScreenIntentToken {
        let st = self.inner.lock();
        ScreenIntentToken {
            session_epoch: st.lifecycle.epoch(),
            revision: st
                .generation
                .as_ref()
                .map_or(0, |generator| generator.prepare_screen_mode(mode)),
        }
    }

    pub fn prepare_screen_selection(
        &self,
        selection: Option<ScreenSelection>,
    ) -> ScreenIntentToken {
        let mut st = self.inner.lock();
        if st.generation.is_some() || st.lifecycle.phase() == SessionPhase::Idle {
            st.selected_screen = selection.clone();
        }
        ScreenIntentToken {
            session_epoch: st.lifecycle.epoch(),
            revision: st
                .generation
                .as_ref()
                .map_or(0, |generator| generator.prepare_screen_selection(selection)),
        }
    }

    pub fn commit_screen_intent(&self, token: ScreenIntentToken) -> bool {
        let st = self.inner.lock();
        st.lifecycle.epoch() == token.session_epoch
            && st
                .generation
                .as_ref()
                .is_some_and(|generator| generator.commit_screen_configuration(token.revision))
    }

    pub fn set_screen_mode(&self, mode: ScreenContextMode) -> u64 {
        let token = self.prepare_screen_consent(mode);
        self.commit_screen_intent(token);
        token.revision
    }

    pub fn select_screen(&self, selection: Option<ScreenSelection>) -> u64 {
        let token = self.prepare_screen_selection(selection);
        self.commit_screen_intent(token);
        token.revision
    }

    pub fn pin_answer(&self, pinned: bool) {
        if let Some(g) = self.inner.lock().generation.clone() {
            if pinned {
                g.pin();
            } else {
                g.unpin();
            }
        }
    }

    pub fn clear_answer(&self) {
        if let Some(g) = self.inner.lock().generation.clone() {
            g.clear();
        }
    }

    pub fn edit_displayed_answer(&self, generation: GenerationId, edit: AnswerEdit) -> bool {
        let st = self.inner.lock();
        if !st.answers_available() {
            return false;
        }
        st.generation
            .as_ref()
            .is_some_and(|generator| generator.edit_displayed_answer(generation, edit))
    }
}
