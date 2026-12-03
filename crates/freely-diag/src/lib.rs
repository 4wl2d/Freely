use chrono::{DateTime, Utc};
use freely_core::{AudioSource, BoundedMetric, DiscontinuityCause};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;
use std::time::Instant;
use uuid::Uuid;

mod automatic_help;
pub use automatic_help::AutomaticHelpTrace;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiagnosticLevel {
    Debug,
    Info,
    Warning,
    Error,
}

impl DiagnosticLevel {
    pub const fn raw_value(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }

    pub const fn rank(self) -> u8 {
        match self {
            Self::Debug => 0,
            Self::Info => 1,
            Self::Warning => 2,
            Self::Error => 3,
        }
    }
}

/// Closed event names prevent payloads from leaking into log/metric keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum DiagnosticName {
    #[serde(rename = "app.launched")]
    AppLaunched,
    #[serde(rename = "app.ready")]
    AppReady,
    #[serde(rename = "app.stopping")]
    AppStopping,
    #[serde(rename = "app.stopped")]
    AppStopped,
    #[serde(rename = "app.operation_failed")]
    OperationFailed,
    #[serde(rename = "app.error_presented")]
    ErrorPresented,
    #[serde(rename = "debug.opened")]
    DebugOpened,
    #[serde(rename = "debug.marker")]
    DebugMarker,
    #[serde(rename = "session.started")]
    SessionStarted,
    #[serde(rename = "session.ready")]
    SessionReady,
    #[serde(rename = "session.stopping")]
    SessionStopping,
    #[serde(rename = "session.stopped")]
    SessionStopped,
    #[serde(rename = "audio.source_summary")]
    SourceSummary,
    #[serde(rename = "audio.source_state")]
    SourceState,
    #[serde(rename = "audio.source_failed")]
    SourceFailed,
    #[serde(rename = "audio.started")]
    AudioStarted,
    #[serde(rename = "audio.stopped")]
    AudioStopped,
    #[serde(rename = "audio.gap")]
    AudioGap,
    #[serde(rename = "stt.decode_completed")]
    DecodeCompleted,
    #[serde(rename = "stt.decode_failed")]
    DecodeFailed,
    #[serde(rename = "transcript.partial")]
    TranscriptPartial,
    #[serde(rename = "transcript.final")]
    TranscriptFinal,
    #[serde(rename = "context.prepared")]
    ContextPrepared,
    #[serde(rename = "context.invalidated")]
    ContextInvalidated,
    #[serde(rename = "context.summary_finished")]
    SummaryFinished,
    #[serde(rename = "llm.generation_started")]
    GenerationStarted,
    #[serde(rename = "llm.automatic_help_admitted")]
    AutomaticHelpAdmitted,
    #[serde(rename = "llm.provider_request_admitted")]
    GenerationProviderRequestAdmitted,
    #[serde(rename = "llm.provider_first_text")]
    GenerationProviderFirstText,
    #[serde(rename = "llm.first_text_published", alias = "llm.first_visible_text")]
    GenerationFirstText,
    #[serde(rename = "llm.generation_completed")]
    GenerationCompleted,
    #[serde(rename = "llm.generation_incomplete")]
    GenerationIncomplete,
    #[serde(rename = "llm.generation_cancelled")]
    GenerationCancelled,
    #[serde(rename = "llm.generation_failed")]
    GenerationFailed,
    #[serde(rename = "llm.grok_workspace_cleanup_incomplete")]
    GrokWorkspaceCleanupIncomplete,
    #[serde(rename = "network.request_cancelled")]
    RequestCancelled,
    #[serde(rename = "network.request_started")]
    RequestStarted,
    #[serde(rename = "network.response_received")]
    ResponseReceived,
    #[serde(rename = "network.request_finished")]
    RequestFinished,
    #[serde(rename = "network.request_failed")]
    RequestFailed,
    #[serde(rename = "network.retry")]
    RequestRetry,
    #[serde(rename = "permissions.checked")]
    PermissionChecked,
    #[serde(rename = "screen.changed")]
    ScreenChanged,
    #[serde(rename = "screen.captured")]
    ScreenCaptured,
    #[serde(rename = "model.install_started")]
    ModelStarted,
    #[serde(rename = "model.installed")]
    ModelInstalled,
    #[serde(rename = "model.install_cancelled")]
    ModelCancelled,
    #[serde(rename = "model.cleanup_failed")]
    ModelCleanupFailed,
    #[serde(rename = "auth.started")]
    AuthStarted,
    #[serde(rename = "auth.connected")]
    AuthConnected,
    #[serde(rename = "auth.cancelled")]
    AuthCancelled,
    #[serde(rename = "auth.failed")]
    AuthFailed,
    #[serde(rename = "auth.disconnected")]
    AuthDisconnected,
    #[serde(rename = "overlay.visibility")]
    OverlayVisibility,
    #[serde(rename = "overlay.interaction")]
    OverlayInteraction,
}

impl DiagnosticName {
    pub const fn raw_value(self) -> &'static str {
        match self {
            Self::AppLaunched => "app.launched",
            Self::AppReady => "app.ready",
            Self::AppStopping => "app.stopping",
            Self::AppStopped => "app.stopped",
            Self::OperationFailed => "app.operation_failed",
            Self::ErrorPresented => "app.error_presented",
            Self::DebugOpened => "debug.opened",
            Self::DebugMarker => "debug.marker",
            Self::SessionStarted => "session.started",
            Self::SessionReady => "session.ready",
            Self::SessionStopping => "session.stopping",
            Self::SessionStopped => "session.stopped",
            Self::SourceSummary => "audio.source_summary",
            Self::SourceState => "audio.source_state",
            Self::SourceFailed => "audio.source_failed",
            Self::AudioStarted => "audio.started",
            Self::AudioStopped => "audio.stopped",
            Self::AudioGap => "audio.gap",
            Self::DecodeCompleted => "stt.decode_completed",
            Self::DecodeFailed => "stt.decode_failed",
            Self::TranscriptPartial => "transcript.partial",
            Self::TranscriptFinal => "transcript.final",
            Self::ContextPrepared => "context.prepared",
            Self::ContextInvalidated => "context.invalidated",
            Self::SummaryFinished => "context.summary_finished",
            Self::GenerationStarted => "llm.generation_started",
            Self::AutomaticHelpAdmitted => "llm.automatic_help_admitted",
            Self::GenerationProviderRequestAdmitted => "llm.provider_request_admitted",
            Self::GenerationProviderFirstText => "llm.provider_first_text",
            Self::GenerationFirstText => "llm.first_text_published",
            Self::GenerationCompleted => "llm.generation_completed",
            Self::GenerationIncomplete => "llm.generation_incomplete",
            Self::GenerationCancelled => "llm.generation_cancelled",
            Self::GenerationFailed => "llm.generation_failed",
            Self::GrokWorkspaceCleanupIncomplete => "llm.grok_workspace_cleanup_incomplete",
            Self::RequestCancelled => "network.request_cancelled",
            Self::RequestStarted => "network.request_started",
            Self::ResponseReceived => "network.response_received",
            Self::RequestFinished => "network.request_finished",
            Self::RequestFailed => "network.request_failed",
            Self::RequestRetry => "network.retry",
            Self::PermissionChecked => "permissions.checked",
            Self::ScreenChanged => "screen.changed",
            Self::ScreenCaptured => "screen.captured",
            Self::ModelStarted => "model.install_started",
            Self::ModelInstalled => "model.installed",
            Self::ModelCancelled => "model.install_cancelled",
            Self::ModelCleanupFailed => "model.cleanup_failed",
            Self::AuthStarted => "auth.started",
            Self::AuthConnected => "auth.connected",
            Self::AuthCancelled => "auth.cancelled",
            Self::AuthFailed => "auth.failed",
            Self::AuthDisconnected => "auth.disconnected",
            Self::OverlayVisibility => "overlay.visibility",
            Self::OverlayInteraction => "overlay.interaction",
        }
    }

    pub fn category(self) -> &'static str {
        self.raw_value().split('.').next().unwrap_or("")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiagnosticField {
    State,
    Source,
    Epoch,
    Revision,
    Count,
    Bytes,
    Width,
    Height,
    Enabled,
    Ready,
    Connected,
    InputTokens,
    OutputTokens,
    CachedTokens,
    Visual,
    Manual,
    Speculative,
    Final,
    Empty,
    Attempt,
    HttpStatus,
    DelaySeconds,
    DurationSeconds,
    CaptureClockSeconds,
    AudioEndSessionSeconds,
    Failure,
    TranscriptionOnly,
    SegmentId,
    QuestionId,
    ContextId,
    Reason,
    DroppedSeconds,
    Frames,
    QueuedSeconds,
    RealTimeFactor,
}

impl DiagnosticField {
    pub const fn raw_value(self) -> &'static str {
        match self {
            Self::State => "state",
            Self::Source => "source",
            Self::Epoch => "epoch",
            Self::Revision => "revision",
            Self::Count => "count",
            Self::Bytes => "bytes",
            Self::Width => "width",
            Self::Height => "height",
            Self::Enabled => "enabled",
            Self::Ready => "ready",
            Self::Connected => "connected",
            Self::InputTokens => "inputTokens",
            Self::OutputTokens => "outputTokens",
            Self::CachedTokens => "cachedTokens",
            Self::Visual => "visual",
            Self::Manual => "manual",
            Self::Speculative => "speculative",
            Self::Final => "final",
            Self::Empty => "empty",
            Self::Attempt => "attempt",
            Self::HttpStatus => "httpStatus",
            Self::DelaySeconds => "delaySeconds",
            Self::DurationSeconds => "durationSeconds",
            Self::CaptureClockSeconds => "captureClockSeconds",
            Self::AudioEndSessionSeconds => "audioEndSessionSeconds",
            Self::Failure => "failure",
            Self::TranscriptionOnly => "transcriptionOnly",
            Self::SegmentId => "segmentID",
            Self::QuestionId => "questionID",
            Self::ContextId => "contextID",
            Self::Reason => "reason",
            Self::DroppedSeconds => "droppedSeconds",
            Self::Frames => "frames",
            Self::QueuedSeconds => "queuedSeconds",
            Self::RealTimeFactor => "realTimeFactor",
        }
    }
}

/// Allowlisted native/application error classification. Raw strings, paths, titles, and
/// user-facing messages are excluded by construction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClassifiedFailure {
    Cancelled,
    AnswerConnectionRequired,
    AnswerVerificationFailed,
    OpenAiRequestFailed,
    AnthropicRequestFailed,
    GeminiRequestFailed,
    CompatibleChatRequestFailed,
    LocalAnswerRequestFailed,
    XaiCatalogFailed,
    XaiUnauthorized(u16),
    XaiServer(u16),
    XaiRejected(u16),
    XaiRateLimited,
    XaiMissingCredential,
    XaiInvalidConfiguration,
    XaiContextTooLarge,
    XaiInvalidImage,
    XaiLocalRateLimited,
    XaiOffline,
    XaiNetwork,
    XaiFirstOutputTimeout,
    XaiInactivityTimeout,
    XaiDeadlineExceeded,
    XaiMalformedStream,
    XaiEarlyEof,
    XaiProviderFailure,
    XaiOutputBufferOverflow,
    AudioPermissionDenied,
    AudioNoDevice,
    AudioNoApplication,
    AudioInvalidFormat,
    AudioConfiguration,
    SpeechWorkerDisconnected,
    SpeechWorkerTimedOut,
    ModelInvalidManifest,
    ModelInsufficientSpace,
    ModelDownloadFailed,
    ModelSizeMismatch,
    ModelChecksumMismatch,
    ModelNotInstalled,
    ModelBusy,
    ModelPublicationFailed,
    ModelUnsafeFile,
    ModelStorageUnavailable,
    GrokBuildNotInstalled,
    GrokBuildSignInRequired,
    GrokBuildSignInFailed,
    GrokBuildModelUnavailable,
    GrokBuildInvalidResponse,
    GrokBuildIncompatibleRuntime,
    GrokBuildRequestFailed,
    GrokBuildTimedOut,
    GrokBuildOutputTooLarge,
    OAuthRegistrationRequired,
    OAuthInvalidConfiguration,
    OAuthRandomFailure,
    OAuthInvalidDiscovery,
    OAuthInvalidCallback,
    OAuthDenied,
    OAuthMalformedResponse,
    OAuthExpired,
    OAuthUnavailable,
    OAuthClientRejected,
    OAuthScopeUnavailable,
    OAuthDisconnected,
    OAuthTimedOut,
    OAuthLocalDeletionFailed,
    OAuthRevocationUnconfirmed,
    ScreenDisabled,
    ScreenNoSelection,
    ScreenUnavailable,
    ScreenStale,
    ScreenInvalidRegion,
    ScreenTooLarge,
    ScreenEncoding,
    NativeError { domain: &'static str, code: i64 },
}

const ALLOWED_NATIVE_DOMAINS: &[&str] = &[
    "com.apple.ScreenCaptureKit.SCStreamErrorDomain",
    "NSCocoaErrorDomain",
    "NSOSStatusErrorDomain",
    "NSPOSIXErrorDomain",
    "NSURLErrorDomain",
    "Win32Error",
];

fn safe_native_domain(domain: &str) -> &'static str {
    ALLOWED_NATIVE_DOMAINS
        .iter()
        .copied()
        .find(|&allowed| allowed == domain)
        .unwrap_or("other")
}

impl ClassifiedFailure {
    pub fn native(domain: &str, code: i64) -> Self {
        Self::NativeError {
            domain: safe_native_domain(domain),
            code,
        }
    }

    pub fn code_string(&self) -> String {
        match self {
            Self::Cancelled => "cancelled".to_string(),
            Self::AnswerConnectionRequired => "answer.connection_required".to_string(),
            Self::AnswerVerificationFailed => "answer.verification_failed".to_string(),
            Self::OpenAiRequestFailed => "openai.request_failed".to_string(),
            Self::AnthropicRequestFailed => "anthropic.request_failed".to_string(),
            Self::GeminiRequestFailed => "gemini.request_failed".to_string(),
            Self::CompatibleChatRequestFailed => "compatible_chat.request_failed".to_string(),
            Self::LocalAnswerRequestFailed => "local_answer.request_failed".to_string(),
            Self::XaiCatalogFailed => "xai.catalog_failed".to_string(),
            Self::XaiUnauthorized(c) => format!("xai.unauthorized.{c}"),
            Self::XaiServer(c) => format!("xai.server.{c}"),
            Self::XaiRejected(c) => format!("xai.rejected.{c}"),
            Self::XaiRateLimited => "xai.rate_limited".to_string(),
            Self::XaiMissingCredential => "xai.missing_credential".to_string(),
            Self::XaiInvalidConfiguration => "xai.invalid_configuration".to_string(),
            Self::XaiContextTooLarge => "xai.context_too_large".to_string(),
            Self::XaiInvalidImage => "xai.invalid_image".to_string(),
            Self::XaiLocalRateLimited => "xai.local_rate_limited".to_string(),
            Self::XaiOffline => "xai.offline".to_string(),
            Self::XaiNetwork => "xai.network".to_string(),
            Self::XaiFirstOutputTimeout => "xai.first_output_timeout".to_string(),
            Self::XaiInactivityTimeout => "xai.inactivity_timeout".to_string(),
            Self::XaiDeadlineExceeded => "xai.deadline_exceeded".to_string(),
            Self::XaiMalformedStream => "xai.malformed_stream".to_string(),
            Self::XaiEarlyEof => "xai.early_eof".to_string(),
            Self::XaiProviderFailure => "xai.provider_failure".to_string(),
            Self::XaiOutputBufferOverflow => "xai.output_buffer_overflow".to_string(),
            Self::AudioPermissionDenied => "audio.permission_denied".to_string(),
            Self::AudioNoDevice => "audio.no_device".to_string(),
            Self::AudioNoApplication => "audio.no_application".to_string(),
            Self::AudioInvalidFormat => "audio.invalid_format".to_string(),
            Self::AudioConfiguration => "audio.configuration".to_string(),
            Self::SpeechWorkerDisconnected => "stt.worker_disconnected".to_string(),
            Self::SpeechWorkerTimedOut => "stt.worker_timed_out".to_string(),
            Self::ModelInvalidManifest => "model.invalid_manifest".to_string(),
            Self::ModelInsufficientSpace => "model.insufficient_space".to_string(),
            Self::ModelDownloadFailed => "model.download_failed".to_string(),
            Self::ModelSizeMismatch => "model.size_mismatch".to_string(),
            Self::ModelChecksumMismatch => "model.checksum_mismatch".to_string(),
            Self::ModelNotInstalled => "model.not_installed".to_string(),
            Self::ModelBusy => "model.busy".to_string(),
            Self::ModelPublicationFailed => "model.publication_failed".to_string(),
            Self::ModelUnsafeFile => "model.unsafe_file".to_string(),
            Self::ModelStorageUnavailable => "model.storage_unavailable".to_string(),
            Self::GrokBuildNotInstalled => "grok_build.not_installed".to_string(),
            Self::GrokBuildSignInRequired => "grok_build.sign_in_required".to_string(),
            Self::GrokBuildSignInFailed => "grok_build.sign_in_failed".to_string(),
            Self::GrokBuildModelUnavailable => "grok_build.model_unavailable".to_string(),
            Self::GrokBuildInvalidResponse => "grok_build.invalid_response".to_string(),
            Self::GrokBuildIncompatibleRuntime => "grok_build.incompatible_runtime".to_string(),
            Self::GrokBuildRequestFailed => "grok_build.request_failed".to_string(),
            Self::GrokBuildTimedOut => "grok_build.timed_out".to_string(),
            Self::GrokBuildOutputTooLarge => "grok_build.output_too_large".to_string(),
            Self::OAuthRegistrationRequired => "oauth.registration_required".to_string(),
            Self::OAuthInvalidConfiguration => "oauth.invalid_configuration".to_string(),
            Self::OAuthRandomFailure => "oauth.random_failure".to_string(),
            Self::OAuthInvalidDiscovery => "oauth.invalid_discovery".to_string(),
            Self::OAuthInvalidCallback => "oauth.invalid_callback".to_string(),
            Self::OAuthDenied => "oauth.denied".to_string(),
            Self::OAuthMalformedResponse => "oauth.malformed_response".to_string(),
            Self::OAuthExpired => "oauth.expired".to_string(),
            Self::OAuthUnavailable => "oauth.unavailable".to_string(),
            Self::OAuthClientRejected => "oauth.client_rejected".to_string(),
            Self::OAuthScopeUnavailable => "oauth.scope_unavailable".to_string(),
            Self::OAuthDisconnected => "oauth.disconnected".to_string(),
            Self::OAuthTimedOut => "oauth.timed_out".to_string(),
            Self::OAuthLocalDeletionFailed => "oauth.local_deletion_failed".to_string(),
            Self::OAuthRevocationUnconfirmed => "oauth.revocation_unconfirmed".to_string(),
            Self::ScreenDisabled => "screen.disabled".to_string(),
            Self::ScreenNoSelection => "screen.no_selection".to_string(),
            Self::ScreenUnavailable => "screen.unavailable".to_string(),
            Self::ScreenStale => "screen.stale".to_string(),
            Self::ScreenInvalidRegion => "screen.invalid_region".to_string(),
            Self::ScreenTooLarge => "screen.too_large".to_string(),
            Self::ScreenEncoding => "screen.encoding".to_string(),
            Self::NativeError { domain, code } => format!("{}.{code}", safe_native_domain(domain)),
        }
    }
}

/// No arbitrary `String` constructor! Only static literals, numbers, booleans, UUIDs,
/// enum codes, and classified failures can enter diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticValue(String);

impl DiagnosticValue {
    pub fn state(value: &'static str) -> Self {
        Self(value.to_string())
    }
    pub fn int(value: impl TryInto<i128>) -> Self {
        match value.try_into() {
            Ok(value) => Self(value.to_string()),
            Err(_) => Self("unavailable".to_string()),
        }
    }
    pub fn number(value: f64) -> Self {
        if value.is_finite() {
            Self(value.to_string())
        } else {
            Self("unavailable".to_string())
        }
    }
    pub fn flag(value: bool) -> Self {
        Self(if value { "true" } else { "false" }.to_string())
    }
    pub fn id(value: Uuid) -> Self {
        Self(value.hyphenated().to_string().to_uppercase())
    }
    pub fn gap_cause(value: DiscontinuityCause) -> Self {
        Self(value.raw_value().to_string())
    }
    pub fn source(value: AudioSource) -> Self {
        Self(value.raw_value().to_string())
    }
    pub fn failure(value: ClassifiedFailure) -> Self {
        Self(value.code_string())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticScope {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<AudioSource>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticEvent {
    pub id: u64,
    pub date: DateTime<Utc>,
    pub uptime: f64,
    pub level: DiagnosticLevel,
    pub name: DiagnosticName,
    pub scope: DiagnosticScope,
    pub fields: BTreeMap<String, String>,
}

impl DiagnosticEvent {
    pub fn details(&self) -> String {
        self.fields
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("  ")
    }

    pub fn searchable_text(&self) -> String {
        format!(
            "{} {} {} {} {}",
            self.name.raw_value(),
            self.details(),
            self.scope
                .session
                .map(|u| u.to_string())
                .unwrap_or_default(),
            self.scope
                .request
                .map(|u| u.to_string())
                .unwrap_or_default(),
            self.scope.source.map(|s| s.raw_value()).unwrap_or_default(),
        )
    }

    pub fn matches(&self, search: &str, minimum_level: DiagnosticLevel, category: &str) -> bool {
        self.level.rank() >= minimum_level.rank()
            && (category.is_empty() || self.name.category() == category)
            && (search.is_empty()
                || self
                    .searchable_text()
                    .to_lowercase()
                    .contains(&search.to_lowercase()))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticTiming {
    pub name: DiagnosticName,
    pub count: u64,
    pub retained_samples: usize,
    pub p50: Option<f64>,
    pub p95: Option<f64>,
    pub maximum: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticSnapshot {
    #[serde(rename = "runID")]
    pub run_id: Uuid,
    pub started_at: DateTime<Utc>,
    pub capacity: usize,
    pub total_recorded: u64,
    pub evicted: u64,
    pub suppressed_debug: u64,
    pub verbose: bool,
    pub counts: BTreeMap<String, u64>,
    pub events: Vec<DiagnosticEvent>,
    pub timings: Vec<DiagnosticTiming>,
}

struct RecorderState {
    ring: Vec<DiagnosticEvent>,
    cursor: usize,
    next_id: u64,
    total: u64,
    suppressed: u64,
    verbose: bool,
    counts: BTreeMap<String, u64>,
    timings: HashMap<DiagnosticName, BoundedMetric>,
}

impl RecorderState {
    fn new(next_id: u64, verbose: bool) -> Self {
        Self {
            ring: Vec::new(),
            cursor: 0,
            next_id,
            total: 0,
            suppressed: 0,
            verbose,
            counts: BTreeMap::new(),
            timings: HashMap::new(),
        }
    }
}

/// Fixed-memory, O(1)-insertion, thread-safe 2,000-event ring buffer.
pub struct DiagnosticRecorder {
    pub run_id: Uuid,
    pub started_at: DateTime<Utc>,
    started_instant: Instant,
    pub capacity: usize,
    state: Mutex<RecorderState>,
}

impl Default for DiagnosticRecorder {
    fn default() -> Self {
        Self::new(2_000, false)
    }
}

impl DiagnosticRecorder {
    pub fn new(capacity: usize, verbose: bool) -> Self {
        Self {
            run_id: Uuid::new_v4(),
            started_at: Utc::now(),
            started_instant: Instant::now(),
            capacity: capacity.clamp(1, 10_000),
            state: Mutex::new(RecorderState::new(0, verbose)),
        }
    }

    pub fn set_verbose(&self, enabled: bool) {
        self.state.lock().verbose = enabled;
    }

    pub fn is_verbose(&self) -> bool {
        self.state.lock().verbose
    }

    pub fn record(
        &self,
        name: DiagnosticName,
        level: DiagnosticLevel,
        scope: DiagnosticScope,
        fields: &[(DiagnosticField, DiagnosticValue)],
        duration: Option<f64>,
    ) -> Option<DiagnosticEvent> {
        let mut state = self.state.lock();
        if let Some(d) = duration {
            if d.is_finite() && d >= 0.0 {
                state
                    .timings
                    .entry(name)
                    .or_insert_with(|| BoundedMetric::new(256))
                    .record(d);
            }
        }
        if level == DiagnosticLevel::Debug && !state.verbose {
            state.suppressed = state.suppressed.wrapping_add(1);
            return None;
        }
        state.next_id = state.next_id.wrapping_add(1);
        state.total = state.total.wrapping_add(1);
        *state
            .counts
            .entry(level.raw_value().to_string())
            .or_insert(0) += 1;

        let mut safe_fields = BTreeMap::new();
        for (k, v) in fields {
            safe_fields.insert(k.raw_value().to_string(), v.as_str().to_string());
        }
        if let Some(d) = duration {
            safe_fields.insert(
                DiagnosticField::DurationSeconds.raw_value().to_string(),
                DiagnosticValue::number(d).as_str().to_string(),
            );
        }
        let event = DiagnosticEvent {
            id: state.next_id,
            date: Utc::now(),
            uptime: self.started_instant.elapsed().as_secs_f64(),
            level,
            name,
            scope,
            fields: safe_fields,
        };
        if state.ring.len() < self.capacity {
            state.ring.push(event.clone());
        } else {
            let cursor = state.cursor;
            state.ring[cursor] = event.clone();
            state.cursor = (cursor + 1) % self.capacity;
        }
        Some(event)
    }

    pub fn snapshot(&self) -> DiagnosticSnapshot {
        let state = self.state.lock();
        let ordered = if state.ring.len() < self.capacity {
            state.ring.clone()
        } else {
            let mut out = Vec::with_capacity(state.ring.len());
            out.extend_from_slice(&state.ring[state.cursor..]);
            out.extend_from_slice(&state.ring[..state.cursor]);
            out
        };
        let mut timing_keys: Vec<DiagnosticName> = state.timings.keys().copied().collect();
        timing_keys.sort_by_key(|k| k.raw_value());
        let timings = timing_keys
            .into_iter()
            .map(|name| {
                let snap = state.timings[&name].snapshot();
                DiagnosticTiming {
                    name,
                    count: snap.count,
                    retained_samples: snap.retained_samples,
                    p50: snap.p50,
                    p95: snap.p95,
                    maximum: snap.maximum,
                }
            })
            .collect();
        DiagnosticSnapshot {
            run_id: self.run_id,
            started_at: self.started_at,
            capacity: self.capacity,
            total_recorded: state.total,
            evicted: state.total.saturating_sub(ordered.len() as u64),
            suppressed_debug: state.suppressed,
            verbose: state.verbose,
            counts: state.counts.clone(),
            events: ordered,
            timings,
        }
    }

    pub fn clear(&self) {
        let mut state = self.state.lock();
        let next_id = state.next_id;
        let verbose = state.verbose;
        *state = RecorderState::new(next_id, verbose);
    }
}

pub static FREELY_LOG: LazyLock<DiagnosticRecorder> = LazyLock::new(DiagnosticRecorder::default);

pub fn record(
    name: DiagnosticName,
    level: DiagnosticLevel,
    scope: DiagnosticScope,
    fields: &[(DiagnosticField, DiagnosticValue)],
    duration: Option<f64>,
) {
    let _ = FREELY_LOG.record(name, level, scope, fields, duration);
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticReport {
    schema_version: u32,
    generated_at: DateTime<Utc>,
    privacy: &'static str,
    environment: BTreeMap<String, String>,
    state: BTreeMap<String, String>,
    recording: DiagnosticSnapshot,
}

impl DiagnosticReport {
    pub fn new(
        recorder: &DiagnosticRecorder,
        state: BTreeMap<&'static str, DiagnosticValue>,
    ) -> Self {
        let mut env = BTreeMap::new();
        env.insert("version".to_string(), env!("CARGO_PKG_VERSION").to_string());
        env.insert(
            "configuration".to_string(),
            if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            }
            .to_string(),
        );
        env.insert("os".to_string(), std::env::consts::OS.to_string());
        env.insert("arch".to_string(), std::env::consts::ARCH.to_string());
        env.insert("processID".to_string(), std::process::id().to_string());
        env.insert(
            "processorCount".to_string(),
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
                .to_string(),
        );
        env.insert(
            "residentMemoryBytes".to_string(),
            resident_memory_bytes()
                .map(|b| b.to_string())
                .unwrap_or_else(|| "unavailable".to_string()),
        );

        let safe_state = state
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.as_str().to_string()))
            .collect();

        Self {
            schema_version: 1,
            generated_at: Utc::now(),
            privacy: "Contains app states, counts, timings, opaque correlation IDs and classified errors. Excludes audio, text, images, credentials, device names, application/window titles and file paths.",
            environment: env,
            state: safe_state,
            recording: recorder.snapshot(),
        }
    }

    pub fn to_json_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec_pretty(self)
    }
}

#[cfg(target_os = "macos")]
fn resident_memory_bytes() -> Option<u64> {
    #[repr(C)]
    struct MachTaskBasicInfo {
        virtual_size: u64,
        resident_size: u64,
        resident_size_max: u64,
        user_time: [u32; 2],
        system_time: [u32; 2],
        policy: i32,
        suspend_count: i32,
    }
    extern "C" {
        fn mach_task_self() -> u32;
        fn task_info(
            target_task: u32,
            flavor: u32,
            task_info_out: *mut libc::c_int,
            task_info_out_cnt: *mut u32,
        ) -> i32;
    }
    let mut info = MachTaskBasicInfo {
        virtual_size: 0,
        resident_size: 0,
        resident_size_max: 0,
        user_time: [0, 0],
        system_time: [0, 0],
        policy: 0,
        suspend_count: 0,
    };
    let mut count = (std::mem::size_of::<MachTaskBasicInfo>() / std::mem::size_of::<u32>()) as u32;
    let kr = unsafe {
        task_info(
            mach_task_self(),
            20,
            (&mut info as *mut MachTaskBasicInfo).cast::<libc::c_int>(),
            &mut count,
        )
    };
    (kr == 0).then_some(info.resident_size)
}

#[cfg(not(target_os = "macos"))]
fn resident_memory_bytes() -> Option<u64> {
    None
}
