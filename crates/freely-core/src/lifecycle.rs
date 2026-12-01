use crate::domain::{
    AppError, AppErrorCategory, AppErrorDomain, AudioSource, GenerationId, QuestionId,
    QuestionState, SessionEpoch, SessionId,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SessionPhase {
    Idle,
    Preparing,
    Running,
    Paused,
    Recovering,
    Stopping,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceStatus {
    Stopped,
    Preparing,
    Running,
    Paused,
    Failed(AppError),
}

/// Synchronous transitions let the native coordinator invalidate identity before its first teardown await.
#[derive(Debug, Clone)]
pub struct SessionLifecycle {
    phase: SessionPhase,
    session_id: Option<SessionId>,
    epoch: SessionEpoch,
    sources: HashMap<AudioSource, SourceStatus>,
}

impl Default for SessionLifecycle {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionLifecycle {
    pub fn new() -> Self {
        Self {
            phase: SessionPhase::Idle,
            session_id: None,
            epoch: SessionEpoch::default(),
            sources: HashMap::new(),
        }
    }

    pub fn phase(&self) -> SessionPhase {
        self.phase
    }

    pub fn session_id(&self) -> Option<SessionId> {
        self.session_id
    }

    pub fn epoch(&self) -> SessionEpoch {
        self.epoch
    }

    pub fn sources(&self) -> &HashMap<AudioSource, SourceStatus> {
        &self.sources
    }

    pub fn start(&mut self) -> Option<SessionEpoch> {
        if self.phase != SessionPhase::Idle {
            return None;
        }
        self.epoch = self.epoch.advanced();
        self.session_id = Some(SessionId::new());
        self.phase = SessionPhase::Preparing;
        self.sources.clear();
        self.sources
            .insert(AudioSource::LocalUser, SourceStatus::Preparing);
        self.sources
            .insert(AudioSource::SystemAudio, SourceStatus::Preparing);
        Some(self.epoch)
    }

    pub fn ready(&mut self, epoch: SessionEpoch) -> bool {
        if self.epoch != epoch
            || !(self.phase == SessionPhase::Preparing || self.phase == SessionPhase::Recovering)
        {
            return false;
        }
        self.phase = SessionPhase::Running;
        true
    }

    pub fn pause(&mut self) -> bool {
        if !(self.phase == SessionPhase::Running || self.phase == SessionPhase::Recovering) {
            return false;
        }
        self.phase = SessionPhase::Paused;
        for source in AudioSource::ALL {
            if self.sources.get(&source) == Some(&SourceStatus::Running) {
                self.sources.insert(source, SourceStatus::Paused);
            }
        }
        true
    }

    pub fn resume(&mut self) -> bool {
        if self.phase != SessionPhase::Paused {
            return false;
        }
        self.phase = SessionPhase::Running;
        true
    }

    pub fn recovering(&mut self, epoch: SessionEpoch) -> bool {
        if self.epoch != epoch || self.phase != SessionPhase::Running {
            return false;
        }
        self.phase = SessionPhase::Recovering;
        true
    }

    pub fn set_source(&mut self, source: AudioSource, status: SourceStatus, epoch: SessionEpoch) {
        if self.epoch != epoch
            || self.phase == SessionPhase::Idle
            || self.phase == SessionPhase::Stopping
        {
            return;
        }
        self.sources.insert(source, status);
    }

    pub fn stop(&mut self) -> Option<SessionEpoch> {
        if self.phase == SessionPhase::Idle || self.phase == SessionPhase::Stopping {
            return None;
        }
        self.epoch = self.epoch.advanced();
        self.phase = SessionPhase::Stopping;
        self.session_id = None;
        Some(self.epoch)
    }

    pub fn did_stop(&mut self, epoch: SessionEpoch) {
        if self.epoch != epoch || self.phase != SessionPhase::Stopping {
            return;
        }
        self.sources.clear();
        self.phase = SessionPhase::Idle;
    }

    pub fn accepts(&self, epoch: SessionEpoch) -> bool {
        self.epoch == epoch
            && matches!(
                self.phase,
                SessionPhase::Running | SessionPhase::Preparing | SessionPhase::Recovering
            )
    }
}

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
}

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
        if self.active_identity != Some(identity) {
            return false;
        }
        let limit = self.maximum_answer_bytes;
        self.mutate(identity, |state| {
            if !matches!(
                state.lifecycle,
                AnswerLifecycle::Waiting | AnswerLifecycle::Streaming
            ) {
                return false;
            }
            if state.text.len() + delta.len() > limit {
                state.lifecycle = AnswerLifecycle::Interrupted;
                state.error = Some(AppError::new(
                    AppErrorDomain::Generation,
                    AppErrorCategory::Capacity,
                    "The answer reached the local display limit. Ask a narrower question.",
                    "answer_byte_limit",
                ));
                return false;
            }
            state.text.push_str(delta);
            if !delta.is_empty() {
                state.lifecycle = AnswerLifecycle::Streaming;
            }
            true
        })
    }

    pub fn finish(
        &mut self,
        identity: GenerationIdentity,
        lifecycle: AnswerLifecycle,
        usage: Option<TokenUsage>,
        error: Option<AppError>,
    ) -> bool {
        if self.active_identity != Some(identity) {
            return false;
        }
        self.mutate(identity, |state| {
            if !matches!(
                state.lifecycle,
                AnswerLifecycle::Waiting | AnswerLifecycle::Streaming
            ) {
                return false;
            }
            state.lifecycle = lifecycle;
            state.usage = usage;
            state.error = error;
            true
        })
    }

    pub fn pin(&mut self) {
        let Some(displayed) = self.displayed.clone() else {
            return;
        };
        self.is_pinned = true;
        if Some(displayed.identity) == self.active_identity
            && matches!(
                displayed.lifecycle,
                AnswerLifecycle::Waiting | AnswerLifecycle::Streaming
            )
        {
            self.latest_replacement = Some(displayed);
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
        if let Some(d) = self.displayed.as_mut() {
            if matches!(
                d.lifecycle,
                AnswerLifecycle::Waiting | AnswerLifecycle::Streaming
            ) {
                d.lifecycle = AnswerLifecycle::Cancelled;
            }
        }
        if let Some(r) = self.latest_replacement.as_mut() {
            if matches!(
                r.lifecycle,
                AnswerLifecycle::Waiting | AnswerLifecycle::Streaming
            ) {
                r.lifecycle = AnswerLifecycle::Cancelled;
            }
        }
    }

    fn mutate<F: FnOnce(&mut AnswerState) -> bool>(
        &mut self,
        identity: GenerationIdentity,
        body: F,
    ) -> bool {
        if let Some(r) = self.latest_replacement.as_mut() {
            if r.identity == identity {
                return body(r);
            }
        }
        if let Some(d) = self.displayed.as_mut() {
            if d.identity == identity {
                return body(d);
            }
        }
        false
    }
}

#[derive(Debug, Clone)]
pub struct RequestLimiter {
    pub starts_per_minute: usize,
    starts: Vec<f64>,
    blocked_until: f64,
}

impl Default for RequestLimiter {
    fn default() -> Self {
        Self::new(12)
    }
}

impl RequestLimiter {
    pub fn new(starts_per_minute: usize) -> Self {
        Self {
            starts_per_minute: starts_per_minute.max(1),
            starts: Vec::new(),
            blocked_until: 0.0,
        }
    }

    pub fn blocked_until(&self) -> f64 {
        self.blocked_until
    }

    pub fn impose_backoff(&mut self, until: f64) {
        if until > self.blocked_until {
            self.blocked_until = until;
        }
    }

    pub fn acquire(&mut self, now: f64) -> bool {
        self.starts.retain(|&t| t > now - 60.0);
        if !now.is_finite()
            || now < self.blocked_until
            || self.starts.len() >= self.starts_per_minute
        {
            return false;
        }
        self.starts.push(now);
        true
    }

    pub fn next_allowed_time(&self, now: f64) -> f64 {
        let rate_time = if self.starts.len() >= self.starts_per_minute {
            self.starts.first().copied().unwrap_or(now) + 60.0
        } else {
            now
        };
        now.max(self.blocked_until).max(rate_time)
    }
}

#[derive(Debug, Clone)]
pub struct PendingIntent {
    pub question: QuestionState,
    pub manual: bool,
    pub created_at: f64,
}

#[derive(Debug, Default, Clone)]
pub struct IntentArbitrator {
    pending: Option<PendingIntent>,
}

impl IntentArbitrator {
    pub fn new() -> Self {
        Self { pending: None }
    }

    pub fn pending(&self) -> Option<&PendingIntent> {
        self.pending.as_ref()
    }

    pub fn submit(&mut self, intent: PendingIntent) {
        if self.pending.as_ref().is_some_and(|p| p.manual) && !intent.manual {
            return;
        }
        self.pending = Some(intent);
    }

    pub fn take(&mut self, now: f64, maximum_age: f64) -> Option<PendingIntent> {
        let pending = self.pending.take()?;
        if now - pending.created_at <= maximum_age {
            Some(pending)
        } else {
            None
        }
    }

    pub fn clear(&mut self) {
        self.pending = None;
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RetryDecision {
    Stop,
    Retry { after: f64 },
}

pub struct RetryPolicy;

impl RetryPolicy {
    #[allow(clippy::too_many_arguments)]
    pub fn decision(
        status: Option<u16>,
        attempt: usize,
        has_visible_output: bool,
        cancelled: bool,
        retry_after: Option<f64>,
        now: f64,
        deadline: f64,
        jitter_unit: f64,
    ) -> RetryDecision {
        if cancelled || has_visible_output || attempt >= 2 {
            return RetryDecision::Stop;
        }
        if let Some(code) = status {
            if code != 429 && !(500..=599).contains(&code) {
                return RetryDecision::Stop;
            }
        }
        let clamped_jitter = jitter_unit.clamp(0.0, 1.0);
        let exponential = 2.0_f64.powi(attempt as i32) * (0.75 + clamped_jitter * 0.5);
        let delay = exponential.max(retry_after.unwrap_or(0.0));
        if now + delay >= deadline {
            return RetryDecision::Stop;
        }
        RetryDecision::Retry { after: delay }
    }
}
