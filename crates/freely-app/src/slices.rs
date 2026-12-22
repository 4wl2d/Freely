//! Latest-value snapshots for host and UI subscribers. Intermediate updates can
//! coalesce. Read the fields needed for one render, then release the watch
//! borrow before awaiting or sending a command back to a coordinator.

use crate::AudioInputLevel;
use freely_audio::SourceProcessingMetrics;
use freely_core::{
    AnswerLifecycle, AnswerPresentation, AudioDiscontinuity, AudioSource, ConversationTurn,
    GenerationId, MeetingPeriod, QuestionState, SessionPhase, SourceStatus, TranscriptSegment,
};
use freely_llm::LlmUsage;
use freely_storage::AppPreferences;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::watch;
use uuid::Uuid;

#[derive(Debug, Clone, Default)]
pub struct GenerationDiagnostics {
    pub request_id: Option<Uuid>,
    pub status: String,
    pub input_estimate: usize,
    pub submitted_at: Option<f64>,
    pub first_text_seconds: Option<f64>,
    pub end_to_publication_seconds: Option<f64>,
    pub usage: Option<LlmUsage>,
    pub uses_visual: bool,
    pub context_limited: bool,
}

impl GenerationDiagnostics {
    pub fn idle() -> Self {
        Self {
            status: "Idle".to_string(),
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SpeculationDiagnostics {
    pub requests: usize,
    pub reused: usize,
    pub discarded: usize,
    pub reported_input_tokens: usize,
    pub reported_output_tokens: usize,
    pub usage_samples: usize,
}

#[derive(Debug, Clone)]
pub struct SessionStatusSlice {
    pub session_id: Option<Uuid>,
    pub phase: SessionPhase,
    /// At least one native capture started in the current or just-ended session.
    /// Resets when a new session is accepted.
    pub capture_started: bool,
    pub system_paused: bool,
    /// Changes for every lock or sleep notification, including while paused.
    pub interruption_revision: u64,
    /// Cloud speech was irrevocably disabled and both source operations settled.
    pub cloud_speech_revoked: bool,
    /// Counts answer requests refused without starting an answer. A refusal
    /// that repeats the words already in `error` still changes it.
    pub refusal_revision: u64,
    pub preparation_stage: Option<String>,
    pub sources: HashMap<AudioSource, SourceStatus>,
    pub input_levels: HashMap<AudioSource, AudioInputLevel>,
    pub error: Option<String>,
    pub elapsed_seconds: f64,
    pub teardown_seconds: Option<f64>,
}

impl Default for SessionStatusSlice {
    fn default() -> Self {
        Self {
            session_id: None,
            phase: SessionPhase::Idle,
            capture_started: false,
            system_paused: false,
            interruption_revision: 0,
            cloud_speech_revoked: false,
            refusal_revision: 0,
            preparation_stage: None,
            sources: HashMap::new(),
            input_levels: HashMap::new(),
            error: None,
            elapsed_seconds: 0.0,
            teardown_seconds: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SourceMetricsSlice {
    pub metrics: HashMap<AudioSource, SourceProcessingMetrics>,
}

#[derive(Debug, Clone)]
pub struct TranscriptSlice {
    pub segments: Arc<Vec<TranscriptSegment>>,
    pub turns: Arc<Vec<ConversationTurn>>,
    pub context_limited: bool,
    pub gaps: Vec<AudioDiscontinuity>,
    pub summary_coverage: String,
    pub last_question: Option<QuestionState>,
}

impl Default for TranscriptSlice {
    fn default() -> Self {
        Self {
            segments: Arc::default(),
            turns: Arc::default(),
            context_limited: false,
            gaps: Vec::new(),
            summary_coverage: "None".to_string(),
            last_question: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AnswerSlice {
    pub presentation: AnswerPresentation,
    pub diagnostics: GenerationDiagnostics,
    pub speculation: SpeculationDiagnostics,
    pub controls: AnswerControls,
    /// The last summary that the meeting wrote, for its saved file. A newer
    /// answer takes its place on the page but not here, and it may have been
    /// written behind a pinned answer. Clearing the summary removes it.
    pub written_summary: Option<Arc<WrittenSummary>>,
}

/// A finished summary with the part of the meeting it covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrittenSummary {
    pub generation: GenerationId,
    pub period: MeetingPeriod,
    pub text: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AnswerControls {
    pub stop: Option<GenerationId>,
    pub retry: Option<AnswerRetry>,
    pub can_detail: bool,
    pub new_answer_available: bool,
    /// Nobody asked for the newest answer: it started by itself.
    pub automatic: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerRetry {
    Text(GenerationId),
    Screen(GenerationId),
}

impl AnswerSlice {
    pub fn can_detail(&self) -> bool {
        self.controls.can_detail
            && !self.presentation.is_pinned()
            && self.presentation.displayed().is_some_and(|answer| {
                answer.lifecycle == AnswerLifecycle::Completed && !answer.text.trim().is_empty()
            })
    }
}

impl Default for AnswerSlice {
    fn default() -> Self {
        Self {
            presentation: AnswerPresentation::default(),
            diagnostics: GenerationDiagnostics::idle(),
            speculation: SpeculationDiagnostics::default(),
            controls: AnswerControls::default(),
            written_summary: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SettingsSlice {
    pub preferences: AppPreferences,
}

#[derive(Debug, Clone, Default)]
pub struct DiagnosticsSlice {
    pub version: u64,
    pub recent_errors: Vec<String>,
}

/// Independent watch channels keep frequent source metrics from waking
/// subscribers interested only in answers or transcript changes.
pub struct AppStateSlices {
    pub session_status: watch::Sender<SessionStatusSlice>,
    pub source_metrics: watch::Sender<SourceMetricsSlice>,
    pub transcript: watch::Sender<TranscriptSlice>,
    pub answer: watch::Sender<AnswerSlice>,
    pub settings: watch::Sender<SettingsSlice>,
    pub diagnostics: watch::Sender<DiagnosticsSlice>,
}

impl Default for AppStateSlices {
    fn default() -> Self {
        Self::new()
    }
}

impl AppStateSlices {
    pub fn new() -> Self {
        Self {
            session_status: watch::channel(SessionStatusSlice::default()).0,
            source_metrics: watch::channel(SourceMetricsSlice::default()).0,
            transcript: watch::channel(TranscriptSlice::default()).0,
            answer: watch::channel(AnswerSlice::default()).0,
            settings: watch::channel(SettingsSlice::default()).0,
            diagnostics: watch::channel(DiagnosticsSlice::default()).0,
        }
    }

    pub fn subscribe_session_status(&self) -> watch::Receiver<SessionStatusSlice> {
        self.session_status.subscribe()
    }
    pub fn subscribe_source_metrics(&self) -> watch::Receiver<SourceMetricsSlice> {
        self.source_metrics.subscribe()
    }
    pub fn subscribe_transcript(&self) -> watch::Receiver<TranscriptSlice> {
        self.transcript.subscribe()
    }
    pub fn subscribe_answer(&self) -> watch::Receiver<AnswerSlice> {
        self.answer.subscribe()
    }
    pub fn subscribe_settings(&self) -> watch::Receiver<SettingsSlice> {
        self.settings.subscribe()
    }
    pub fn subscribe_diagnostics(&self) -> watch::Receiver<DiagnosticsSlice> {
        self.diagnostics.subscribe()
    }

    pub fn push_error(&self, message: String) {
        self.diagnostics.send_modify(|d| {
            d.version = d.version.wrapping_add(1);
            d.recent_errors.push(message);
            if d.recent_errors.len() > 30 {
                let drop_n = d.recent_errors.len() - 30;
                d.recent_errors.drain(0..drop_n);
            }
        });
    }
}
