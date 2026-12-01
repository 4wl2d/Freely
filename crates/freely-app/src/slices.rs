use freely_audio::SourceProcessingMetrics;
use freely_core::{
    AnswerPresentation, AudioDiscontinuity, AudioSource, ConversationTurn, QuestionState,
    SessionPhase, SourceStatus, TranscriptSegment,
};
use freely_llm::LlmUsage;
use freely_storage::AppPreferences;
use freely_stt::ModelInstallProgress;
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
    pub end_to_visible_seconds: Option<f64>,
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
    pub preparation_stage: Option<String>,
    pub sources: HashMap<AudioSource, SourceStatus>,
    pub error: Option<String>,
    pub elapsed_seconds: f64,
    pub teardown_seconds: Option<f64>,
}

impl Default for SessionStatusSlice {
    fn default() -> Self {
        Self {
            session_id: None,
            phase: SessionPhase::Idle,
            preparation_stage: None,
            sources: HashMap::new(),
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
}

impl Default for AnswerSlice {
    fn default() -> Self {
        Self {
            presentation: AnswerPresentation::default(),
            diagnostics: GenerationDiagnostics::idle(),
            speculation: SpeculationDiagnostics::default(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SettingsSlice {
    pub preferences: AppPreferences,
    pub grok_connected: bool,
    pub grok_status: String,
    pub available_models: Vec<String>,
    pub model_progress: ModelInstallProgress,
}

impl Default for SettingsSlice {
    fn default() -> Self {
        Self {
            preferences: AppPreferences::default(),
            grok_connected: false,
            grok_status:
                "Connect your Grok subscription. An existing Grok Build sign-in can be used."
                    .to_string(),
            available_models: Vec::new(),
            model_progress: ModelInstallProgress {
                phase: "Not installed".to_string(),
                completed_bytes: 0,
                total_bytes: 483_105_645,
            },
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DiagnosticsSlice {
    pub version: u64,
    pub recent_errors: Vec<String>,
}

/// Narrow event-driven state slices replacing monolithic `@Observable ApplicationModel`.
/// Updating `SourceMetricsSlice` NEVER wakes subscribers of `AnswerSlice` or `TranscriptSlice`.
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
