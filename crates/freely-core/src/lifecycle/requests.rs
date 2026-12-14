//! Rate limits, manual priority, retries, and opt-in speculative generation.

use super::GenerationIdentity;
use crate::domain::{QuestionState, SessionEpoch};
use crate::questions::IntentHeuristics;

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
        if !now.is_finite() || now < self.blocked_until {
            return false;
        }
        self.starts.retain(|&t| t > now - 60.0);
        if self.starts.len() >= self.starts_per_minute {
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

#[derive(Debug, Clone)]
struct SpeculativePrefix {
    identity: GenerationIdentity,
    material: String,
}

#[derive(Debug, Default, Clone)]
pub struct SpeculationGate {
    pub enabled: bool,
    active: Option<SpeculativePrefix>,
}

impl SpeculationGate {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            active: None,
        }
    }

    pub fn active_prefix(&self) -> Option<&str> {
        self.active.as_ref().map(|prefix| prefix.material.as_str())
    }

    pub fn identity(&self) -> Option<GenerationIdentity> {
        self.active.as_ref().map(|prefix| prefix.identity)
    }

    pub fn begin(
        &mut self,
        question: &QuestionState,
        session_epoch: SessionEpoch,
        high_confidence: bool,
    ) -> Option<GenerationIdentity> {
        if !self.enabled
            || !high_confidence
            || self.active.is_some()
            || IntentHeuristics::classify(&question.text, question.antecedent.is_some()).is_none()
        {
            return None;
        }
        let identity = GenerationIdentity::new(session_epoch, question.id, question.revision);
        self.active = Some(SpeculativePrefix {
            identity,
            material: IntentHeuristics::material_text(&question.text),
        });
        Some(identity)
    }

    pub fn update(&mut self, question: &QuestionState, session_epoch: SessionEpoch) -> bool {
        let matches = self.enabled
            && self.active.as_ref().is_some_and(|prefix| {
                prefix.identity.session_epoch == session_epoch
                    && prefix.identity.question_id == question.id
                    && prefix.identity.question_revision == question.revision
                    && prefix.material == IntentHeuristics::material_text(&question.text)
            });
        if !matches {
            self.cancel();
        }
        matches
    }

    pub fn cancel(&mut self) {
        self.active = None;
    }
}
