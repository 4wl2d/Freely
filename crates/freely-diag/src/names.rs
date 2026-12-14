//! Closed keys for reports and telemetry. Keep the JSON spelling and
//! the in-memory filter key in one place.

use serde::{Deserialize, Serialize};

macro_rules! event_names {
    ($($name:ident => $key:literal $(, alias = $alias:literal)?;)+) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        pub enum DiagnosticName {
            $(
                #[serde(rename = $key $(, alias = $alias)?)]
                $name,
            )+
        }

        impl DiagnosticName {
            pub const fn raw_value(self) -> &'static str {
                match self {
                    $(Self::$name => $key,)+
                }
            }
        }
    }
}

event_names! {
    AppLaunched => "app.launched";
    AppReady => "app.ready";
    AppStopping => "app.stopping";
    AppStopped => "app.stopped";
    OperationFailed => "app.operation_failed";
    ErrorPresented => "app.error_presented";
    DebugOpened => "debug.opened";
    DebugMarker => "debug.marker";
    SessionStarted => "session.started";
    SessionReady => "session.ready";
    SessionStopping => "session.stopping";
    SessionStopped => "session.stopped";
    SourceSummary => "audio.source_summary";
    SourceState => "audio.source_state";
    SourceFailed => "audio.source_failed";
    AudioStarted => "audio.started";
    AudioStopped => "audio.stopped";
    AudioGap => "audio.gap";
    DecodeCompleted => "stt.decode_completed";
    DecodeFailed => "stt.decode_failed";
    TranscriptPartial => "transcript.partial";
    TranscriptFinal => "transcript.final";
    ContextPrepared => "context.prepared";
    ContextInvalidated => "context.invalidated";
    SummaryFinished => "context.summary_finished";
    GenerationStarted => "llm.generation_started";
    AutomaticHelpAdmitted => "llm.automatic_help_admitted";
    GenerationProviderRequestAdmitted => "llm.provider_request_admitted";
    GenerationProviderFirstText => "llm.provider_first_text";
    GenerationFirstText => "llm.first_text_published", alias = "llm.first_visible_text";
    GenerationCompleted => "llm.generation_completed";
    GenerationIncomplete => "llm.generation_incomplete";
    GenerationCancelled => "llm.generation_cancelled";
    GenerationFailed => "llm.generation_failed";
    GrokWorkspaceCleanupIncomplete => "llm.grok_workspace_cleanup_incomplete";
    RequestCancelled => "network.request_cancelled";
    RequestStarted => "network.request_started";
    ResponseReceived => "network.response_received";
    RequestFinished => "network.request_finished";
    RequestFailed => "network.request_failed";
    RequestRetry => "network.retry";
    PermissionChecked => "permissions.checked";
    ScreenChanged => "screen.changed";
    ScreenCaptured => "screen.captured";
    ModelStarted => "model.install_started";
    ModelInstalled => "model.installed";
    ModelCancelled => "model.install_cancelled";
    ModelCleanupFailed => "model.cleanup_failed";
    AuthStarted => "auth.started";
    AuthConnected => "auth.connected";
    AuthCancelled => "auth.cancelled";
    AuthFailed => "auth.failed";
    AuthDisconnected => "auth.disconnected";
    OverlayVisibility => "overlay.visibility";
    OverlayInteraction => "overlay.interaction";
}

impl DiagnosticName {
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
