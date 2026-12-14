//! Synchronous session transitions and generation control.
//!
//! The coordinator owns clocks, tasks, and native capture. It advances the
//! session epoch before teardown so late callbacks cannot update a new session.

mod answers;
mod requests;

pub use answers::*;
pub use requests::*;

use crate::domain::{AppError, AudioSource, SessionEpoch, SessionId};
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
        for source in AudioSource::ALL {
            self.sources.insert(source, SourceStatus::Preparing);
        }
        Some(self.epoch)
    }

    pub fn ready(&mut self, epoch: SessionEpoch) -> bool {
        if self.epoch != epoch
            || !matches!(
                self.phase,
                SessionPhase::Preparing | SessionPhase::Recovering
            )
        {
            return false;
        }
        self.phase = SessionPhase::Running;
        true
    }

    pub fn pause(&mut self) -> bool {
        if !matches!(self.phase, SessionPhase::Running | SessionPhase::Recovering) {
            return false;
        }
        self.phase = SessionPhase::Paused;
        for status in self.sources.values_mut() {
            if *status == SourceStatus::Running {
                *status = SourceStatus::Paused;
            }
        }
        true
    }

    /// Allow capture to restart. Each source remains paused until its own
    /// native callback acknowledges that it is running.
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
