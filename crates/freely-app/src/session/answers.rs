//! Translate desktop commands into session-scoped questions and screen approvals.
//! The generation coordinator owns request scheduling and result publication.

use super::cloud_speech::SessionSpeech;
use super::{GenerationCoordinator, ScreenSelection, SessionCoordinator, SessionState};
use crate::generation::conversation_question;
use crate::{AnswerEdit, TranscriptSlice};
use freely_audio::monotonic_uptime_seconds;
use freely_core::{
    AnswerStyle, ContextTask, GenerationId, MeetingPeriod, QuestionId, QuestionState,
    QuestionTrigger, ScreenContextMode, SessionEpoch, SessionId, SessionPhase, TranscriptFinality,
    VisualSnapshotId,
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
    /// A meeting whose cloud speech was stopped for good stays paused, since
    /// nothing may listen any more. Its words are still there to ask about.
    fn answers_available(&self) -> bool {
        match self.lifecycle.phase() {
            SessionPhase::Running | SessionPhase::Recovering => true,
            SessionPhase::Paused => {
                matches!(self.speech, SessionSpeech::Revoked) && !self.system_paused
            }
            _ => false,
        }
    }
}

/// Whether there is something to help with. The words on the screen count
/// before their sentence ends, because that is when people ask. A summary
/// needs final words, because people keep it.
fn heard_enough(transcript: &TranscriptSlice, action: QuickAction) -> bool {
    const WORDS: usize = 4;
    let final_words = transcript.segments.iter().any(|segment| {
        segment.finality == TranscriptFinality::Final && !segment.text.trim().is_empty()
    });
    final_words
        || (action != QuickAction::Summary
            && transcript
                .turns
                .iter()
                .any(|turn| turn.text.split_whitespace().nth(WORDS - 1).is_some()))
}

impl SessionCoordinator {
    fn generator_for_request<'a>(
        &self,
        st: &'a SessionState,
    ) -> Option<&'a Arc<GenerationCoordinator>> {
        if st.answers_available() {
            return st.generation.as_ref();
        }
        self.refuse_request(Some(
            "Wait for session preparation, or start/resume a session before asking for an answer.",
        ));
        None
    }

    /// Count an answer request its caller declined before it reached the
    /// coordinator, for example while the meeting is paused for sleep.
    pub fn refuse_answer_request(&self) {
        self.refuse_request(None);
    }

    /// Record a request that ends without an answer. The count changes even
    /// when the words repeat the error already shown, so a client can tell
    /// this refusal from the previous one.
    fn refuse_request(&self, error: Option<&str>) {
        self.slices.session_status.send_modify(|status| {
            if let Some(error) = error {
                status.error = Some(error.to_string());
            }
            status.refusal_revision = status.refusal_revision.wrapping_add(1);
        });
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
                self.refuse_request(Some("Type a question or wait for conversation context."));
                return;
            }
            QuestionState {
                id: QuestionId::new(),
                revision: 1,
                supporting_turn_ids: latest.iter().map(|t| t.id).collect(),
                text: conversation_question(ContextTask::Answer, capture_visual).text,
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
        if !heard_enough(&self.slices.transcript.borrow(), action) {
            self.refuse_request(Some(
                &freely_core::insufficient_conversation_context().user_action,
            ));
            return;
        }
        let task = match action {
            QuickAction::Hint => ContextTask::Hint,
            QuickAction::Say => ContextTask::Say,
            QuickAction::Clarify => ContextTask::Clarify,
            QuickAction::Summary => {
                let elapsed = (monotonic_uptime_seconds() - st.session_origin).max(0.0);
                ContextTask::Summary(MeetingPeriod::trailing(
                    Duration::from_secs_f64(elapsed),
                    Duration::from_secs(300),
                ))
            }
        };
        let question = match task {
            ContextTask::Clarify | ContextTask::Summary(_) => None,
            _ => st.last_question.clone(),
        }
        .unwrap_or_else(|| conversation_question(task, false));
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
        if screen.is_some_and(|screen| screen.session_epoch != st.lifecycle.epoch())
            || !generator.retry_answer(generation, screen.map(|screen| screen.revision), reviewed)
        {
            // The retry offer was already gone. Nothing new to explain.
            self.refuse_request(None);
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

    /// Like `prepare_screen_selection`, for choosing a picture for another
    /// question: finished answers from approved pictures stay.
    pub fn prepare_screen_review(&self, selection: Option<ScreenSelection>) -> ScreenIntentToken {
        let mut st = self.inner.lock();
        if st.generation.is_some() || st.lifecycle.phase() == SessionPhase::Idle {
            st.selected_screen = selection.clone();
        }
        ScreenIntentToken {
            session_epoch: st.lifecycle.epoch(),
            revision: st
                .generation
                .as_ref()
                .map_or(0, |generator| generator.prepare_screen_review(selection)),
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
        let accepted = st.answers_available()
            && st
                .generation
                .as_ref()
                .is_some_and(|generator| generator.edit_displayed_answer(generation, edit));
        if !accepted && edit == AnswerEdit::Detailed {
            // A detailed answer is a new request, refused like the others.
            self.refuse_request(None);
        }
        accepted
    }
}
