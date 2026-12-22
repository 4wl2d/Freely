//! Generation identity and the answer visible to the user.

use crate::domain::{
    AppError, AppErrorCategory, AppErrorDomain, GenerationId, QuestionId, QuestionState,
    SessionEpoch,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GenerationIdentity {
    pub session_epoch: SessionEpoch,
    pub generation_id: GenerationId,
    pub question_id: QuestionId,
    pub question_revision: u64,
}

impl GenerationIdentity {
    pub fn new(
        session_epoch: SessionEpoch,
        question_id: QuestionId,
        question_revision: u64,
    ) -> Self {
        Self {
            session_epoch,
            generation_id: GenerationId::new(),
            question_id,
            question_revision,
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct GenerationFence {
    active: Option<GenerationIdentity>,
}

impl GenerationFence {
    pub fn new() -> Self {
        Self { active: None }
    }

    pub fn active(&self) -> Option<GenerationIdentity> {
        self.active
    }

    pub fn begin(
        &mut self,
        session_epoch: SessionEpoch,
        question: &QuestionState,
    ) -> GenerationIdentity {
        let identity = GenerationIdentity::new(session_epoch, question.id, question.revision);
        self.active = Some(identity);
        identity
    }

    /// Accept an invalidated generation again. Its owner must have finished
    /// the earlier attempt first, so no late output can pass for the new one.
    pub fn resume(&mut self, identity: GenerationIdentity) {
        self.active = Some(identity);
    }

    pub fn invalidate(&mut self) {
        self.active = None;
    }

    pub fn invalidate_question(&mut self, question_id: QuestionId) {
        if self.active.is_some_and(|a| a.question_id == question_id) {
            self.active = None;
        }
    }

    pub fn accepts(&self, identity: GenerationIdentity) -> bool {
        self.active == Some(identity)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    pub input_tokens: usize,
    pub output_tokens: usize,
    pub cached_input_tokens: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AnswerLifecycle {
    Waiting,
    Streaming,
    Completed,
    Interrupted,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnswerState {
    pub identity: GenerationIdentity,
    pub question: QuestionState,
    pub text: String,
    pub lifecycle: AnswerLifecycle,
    pub usage: Option<TokenUsage>,
    pub error: Option<AppError>,
}

impl AnswerState {
    pub fn new(identity: GenerationIdentity, question: QuestionState) -> Self {
        Self {
            identity,
            question,
            text: String::new(),
            lifecycle: AnswerLifecycle::Waiting,
            usage: None,
            error: None,
        }
    }

    pub fn id(&self) -> GenerationId {
        self.identity.generation_id
    }

    fn is_open(&self) -> bool {
        matches!(
            self.lifecycle,
            AnswerLifecycle::Waiting | AnswerLifecycle::Streaming
        )
    }
}

/// A pinned answer remains a snapshot while the newest stream continues in
/// `latest_replacement`. Only that stream can receive deltas or finish.
#[derive(Debug, Clone)]
pub struct AnswerPresentation {
    displayed: Option<AnswerState>,
    latest_replacement: Option<AnswerState>,
    is_pinned: bool,
    active_identity: Option<GenerationIdentity>,
    pub maximum_answer_bytes: usize,
}

impl Default for AnswerPresentation {
    fn default() -> Self {
        Self::new(128 * 1_024)
    }
}

impl AnswerPresentation {
    pub fn new(maximum_answer_bytes: usize) -> Self {
        Self {
            displayed: None,
            latest_replacement: None,
            is_pinned: false,
            active_identity: None,
            maximum_answer_bytes: maximum_answer_bytes.max(128),
        }
    }

    pub fn displayed(&self) -> Option<&AnswerState> {
        self.displayed.as_ref()
    }

    pub fn latest_replacement(&self) -> Option<&AnswerState> {
        self.latest_replacement.as_ref()
    }

    pub fn is_pinned(&self) -> bool {
        self.is_pinned
    }

    pub fn active_identity(&self) -> Option<GenerationIdentity> {
        self.active_identity
    }

    pub fn new_answer_available(&self) -> bool {
        self.latest_replacement.is_some() && self.latest_replacement != self.displayed
    }

    pub fn begin(&mut self, identity: GenerationIdentity, question: QuestionState) {
        self.active_identity = Some(identity);
        let value = AnswerState::new(identity, question);
        if self.is_pinned && self.displayed.is_some() {
            self.latest_replacement = Some(value);
        } else {
            self.displayed = Some(value);
            self.latest_replacement = None;
        }
    }

    pub fn append(&mut self, delta: &str, identity: GenerationIdentity) -> bool {
        let limit = self.maximum_answer_bytes;
        let Some(state) = self.open_answer(identity) else {
            return false;
        };
        if delta.len() > limit.saturating_sub(state.text.len()) {
            state.lifecycle = AnswerLifecycle::Interrupted;
            state.error = Some(AppError::new(
                AppErrorDomain::Generation,
                AppErrorCategory::Capacity,
                "The answer reached the local display limit. Ask a narrower question.",
                "answer_byte_limit",
            ));
            return false;
        }
        if !delta.is_empty() {
            state.text.push_str(delta);
            state.lifecycle = AnswerLifecycle::Streaming;
        }
        true
    }

    pub fn finish(
        &mut self,
        identity: GenerationIdentity,
        lifecycle: AnswerLifecycle,
        usage: Option<TokenUsage>,
        error: Option<AppError>,
    ) -> bool {
        let Some(state) = self.open_answer(identity) else {
            return false;
        };
        state.lifecycle = lifecycle;
        state.usage = usage;
        state.error = error;
        true
    }

    fn open_answer(&mut self, identity: GenerationIdentity) -> Option<&mut AnswerState> {
        if self.active_identity != Some(identity) {
            return None;
        }
        self.latest_replacement
            .as_mut()
            .or(self.displayed.as_mut())
            .filter(|answer| answer.identity == identity && answer.is_open())
    }

    pub fn pin(&mut self) {
        if self.is_pinned {
            return;
        }
        let Some(displayed) = &self.displayed else {
            return;
        };
        self.is_pinned = true;
        if Some(displayed.identity) == self.active_identity && displayed.is_open() {
            self.latest_replacement = Some(displayed.clone());
        }
    }

    pub fn unpin(&mut self) {
        self.is_pinned = false;
        if let Some(rep) = self.latest_replacement.take() {
            self.displayed = Some(rep);
        }
    }

    /// Remove answers derived from a revoked input while keeping unrelated answers.
    pub fn discard_answers(&mut self, identities: &[GenerationIdentity]) {
        if self
            .active_identity
            .is_some_and(|identity| identities.contains(&identity))
        {
            self.active_identity = None;
        }
        if self
            .latest_replacement
            .as_ref()
            .is_some_and(|answer| identities.contains(&answer.identity))
        {
            self.latest_replacement = None;
        }
        if self
            .displayed
            .as_ref()
            .is_some_and(|answer| identities.contains(&answer.identity))
        {
            self.displayed = None;
            self.unpin();
        }
    }

    pub fn clear(&mut self) {
        self.displayed = None;
        self.latest_replacement = None;
        self.is_pinned = false;
        self.active_identity = None;
    }

    pub fn invalidate(&mut self) {
        self.active_identity = None;
        for answer in self
            .displayed
            .iter_mut()
            .chain(&mut self.latest_replacement)
        {
            if answer.is_open() {
                answer.lifecycle = AnswerLifecycle::Cancelled;
            }
        }
    }
}
