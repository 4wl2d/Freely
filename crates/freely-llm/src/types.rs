use crate::anthropic::AnthropicError;
use crate::chatgpt_subscription::ChatGptPlanError;
use crate::compatible_chat::CompatibleChatError;
use crate::gemini::GeminiError;
use crate::local_answer::LocalAnswerError;
use crate::oauth::OAuthError;
use crate::openai::OpenAiError;
use crate::xai::XaiCatalogError;
use freely_storage::{ApiAnswerProvider, XaiReasoningEffort};
use parking_lot::Mutex;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::sync::mpsc;
use uuid::Uuid;

pub type LlmEventStream = mpsc::Receiver<Result<LlmEvent, LlmError>>;
pub(crate) const RESPONSES_ENDPOINT: &str = "https://api.x.ai/v1/responses";

pub trait LlmProviding: Send + Sync {
    /// Maximum estimated input after reserving space for framing and the answer.
    fn input_token_limit(&self, _detailed: bool) -> usize {
        16_000
    }

    /// Text allowance when the caller will attach a screen image. This never
    /// grants image capability or replaces authorization to capture or upload.
    fn visual_input_token_limit(&self, detailed: bool) -> usize {
        self.input_token_limit(detailed)
    }

    fn stream(
        &self,
        request: LlmRequest,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>>;

    fn cancel_all(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

#[derive(Clone)]
pub struct LlmRequest {
    pub trusted_instructions: String,
    pub selected_context: String,
    pub estimated_input_tokens: usize,
    pub session_cache_key: String,
    pub image: Option<LlmImage>,
    pub detailed: bool,
    pub diagnostic_session_id: Option<Uuid>,
    pub diagnostic_request_id: Uuid,
}

// Prompts and cache keys identify a meeting. Debug output must be safe even
// when a transport error causes a caller to print its entire request.
impl fmt::Debug for LlmRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LlmRequest")
            .field("estimated_input_tokens", &self.estimated_input_tokens)
            .field("detailed", &self.detailed)
            .field("image", &self.image)
            .field("diagnostic_request_id", &self.diagnostic_request_id)
            .finish_non_exhaustive()
    }
}

impl LlmRequest {
    pub fn new(
        trusted_instructions: impl Into<String>,
        selected_context: impl Into<String>,
        estimated_input_tokens: usize,
        session_cache_key: impl Into<String>,
    ) -> Self {
        Self {
            trusted_instructions: trusted_instructions.into(),
            selected_context: selected_context.into(),
            estimated_input_tokens,
            session_cache_key: session_cache_key.into(),
            image: None,
            detailed: false,
            diagnostic_session_id: None,
            diagnostic_request_id: Uuid::new_v4(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmImageFormat {
    Png,
    Jpeg,
}

impl LlmImageFormat {
    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
        }
    }
}

/// Synchronous permission to send more bytes of one request body.
pub type UploadAdmission = Arc<dyn Fn() -> bool + Send + Sync>;

/// Synchronous permission check for an exact image. A revoked image stays denied.
pub type ImageAdmission = UploadAdmission;

#[derive(Clone)]
pub struct LlmImage {
    pub bytes: Vec<u8>,
    pub format: LlmImageFormat,
    pub estimated_tokens: usize,
    admission: Option<ImageAdmission>,
}

impl fmt::Debug for LlmImage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LlmImage")
            .field("byte_len", &self.bytes.len())
            .field("format", &self.format)
            .field("estimated_tokens", &self.estimated_tokens)
            .finish_non_exhaustive()
    }
}

impl LlmImage {
    pub fn new(bytes: Vec<u8>, format: LlmImageFormat) -> Self {
        Self {
            bytes,
            format,
            estimated_tokens: crate::limits::IMAGE_TOKENS,
            admission: None,
        }
    }

    /// Require permission during upload by a Responses HTTP transport.
    pub fn with_admission(mut self, admission: ImageAdmission) -> Self {
        self.admission = Some(admission);
        self
    }

    pub(crate) fn admission(&self) -> Option<&ImageAdmission> {
        self.admission.as_ref()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LlmUsage {
    pub input_tokens: Option<usize>,
    pub output_tokens: Option<usize>,
    pub total_tokens: Option<usize>,
    pub cached_input_tokens: Option<usize>,
    pub reasoning_tokens: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmIncompleteReason {
    OutputLimit,
    ContentFilter,
    Unknown,
}

#[derive(Clone, PartialEq)]
pub enum LlmEvent {
    TextDelta(String),
    Usage(LlmUsage),
    Completed,
    Incomplete(LlmIncompleteReason),
    RetryScheduled { attempt: usize, delay_seconds: f64 },
    ProviderPrivacy { zero_data_retention: Option<bool> },
}

impl fmt::Debug for LlmEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TextDelta(text) => f
                .debug_struct("TextDelta")
                .field("bytes", &text.len())
                .finish_non_exhaustive(),
            Self::Usage(usage) => f.debug_tuple("Usage").field(usage).finish(),
            Self::Completed => f.write_str("Completed"),
            Self::Incomplete(reason) => f.debug_tuple("Incomplete").field(reason).finish(),
            Self::RetryScheduled {
                attempt,
                delay_seconds,
            } => f
                .debug_struct("RetryScheduled")
                .field("attempt", attempt)
                .field("delay_seconds", delay_seconds)
                .finish(),
            Self::ProviderPrivacy {
                zero_data_retention,
            } => f
                .debug_struct("ProviderPrivacy")
                .field("zero_data_retention", zero_data_retention)
                .finish(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct XaiConfiguration {
    pub model: String,
    pub reasoning_effort: XaiReasoningEffort,
    pub normal_output_tokens: usize,
    pub detailed_output_tokens: usize,
    pub first_output_timeout: Duration,
    pub inactivity_timeout: Duration,
    pub normal_deadline: Duration,
    pub detailed_deadline: Duration,
    pub max_retries: usize,
    pub request_starts_per_minute: usize,
    pub model_context_limit: usize,
    pub endpoint_url: String,
}

impl XaiConfiguration {
    pub(crate) fn token_budget(&self) -> crate::limits::TokenBudget {
        crate::limits::TokenBudget::new(
            self.model_context_limit,
            self.normal_output_tokens,
            self.detailed_output_tokens,
        )
    }
}

impl Default for XaiConfiguration {
    fn default() -> Self {
        Self {
            model: "grok-4.6".to_string(),
            reasoning_effort: XaiReasoningEffort::Low,
            normal_output_tokens: 4_096,
            detailed_output_tokens: 8_192,
            first_output_timeout: Duration::from_secs(10),
            inactivity_timeout: Duration::from_secs(15),
            normal_deadline: Duration::from_secs(60),
            detailed_deadline: Duration::from_secs(120),
            max_retries: 2,
            request_starts_per_minute: 12,
            model_context_limit: 500_000,
            endpoint_url: RESPONSES_ENDPOINT.to_string(),
        }
    }
}

impl From<&freely_storage::AiPreferences> for XaiConfiguration {
    fn from(ai: &freely_storage::AiPreferences) -> Self {
        let limits = crate::OutputTokenLimits::for_api(ApiAnswerProvider::Xai).capped_by(ai);
        Self {
            model: ai.model.clone(),
            reasoning_effort: ai.reasoning_effort,
            normal_output_tokens: limits.normal,
            detailed_output_tokens: limits.detailed,
            model_context_limit: ai.model_context_limit,
            request_starts_per_minute: ai.requests_per_minute,
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Error)]
pub enum XaiError {
    #[error("Add an xAI API key in Settings. API access and billing are separate from consumer subscriptions.")]
    MissingCredential,
    #[error("Check the configured Grok model, reasoning effort and request limits.")]
    InvalidConfiguration,
    #[error(
        "The selected context exceeds the request budget. Reduce selected context or the image."
    )]
    ContextTooLarge,
    #[error("The selected screenshot is empty, unsupported or too large. Capture a smaller PNG or JPEG.")]
    InvalidImage,
    #[error(
        "xAI denied access. Check the API key, model access and API billing in the xAI Console."
    )]
    Unauthorized { status: u16 },
    #[error("xAI rate limited the request. Wait for the indicated backoff before trying again.")]
    RateLimited { retry_after: Option<f64> },
    #[error("The configured requests-per-minute limit has been reached. Try again shortly.")]
    LocalRateLimited,
    #[error("xAI is temporarily unavailable. Partial answers are preserved; retry when ready.")]
    Server { status: u16 },
    #[error("xAI rejected the request. Check the model and supported request settings.")]
    Rejected { status: u16 },
    #[error("The network is offline. Local transcription can continue.")]
    Offline,
    #[error("The connection was interrupted. Any partial answer has been preserved.")]
    Network,
    #[error("xAI did not start an answer before the first-output timeout.")]
    FirstOutputTimeout,
    #[error("The answer stream stopped responding. Any partial answer has been preserved.")]
    InactivityTimeout,
    #[error("The answer reached its total time limit. Any partial answer has been preserved.")]
    DeadlineExceeded,
    #[error("xAI returned a malformed answer stream. Any partial answer has been preserved.")]
    MalformedStream,
    #[error("The answer connection closed before a terminal response. The answer is interrupted.")]
    EarlyEof,
    #[error("xAI reported a failed generation. Any partial answer has been preserved.")]
    ProviderFailure,
    #[error(
        "Answer consumption fell behind the bounded stream. The interrupted answer can be retried."
    )]
    OutputBufferOverflow,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum GrokBuildError {
    #[error(
        "Install the official Grok Build app helper, then return here and click Connect Grok."
    )]
    NotInstalled,
    #[error("Sign in to Grok Build with your grok.com account to use your subscription. An API-key login cannot be used for this connection.")]
    SignInRequired,
    #[error("Grok sign-in did not finish. Try again and complete the browser sign-in.")]
    SignInFailed,
    #[error("This model is not available through your Grok subscription. Choose a model listed in Grok Build, then test again.")]
    ModelUnavailable,
    #[error("Grok Build returned an incomplete or unsupported response. Update Grok Build and reconnect.")]
    InvalidResponse,
    #[error(
        "This Grok Build version could not disable its tools. Update Grok Build and reconnect."
    )]
    IncompatibleRuntime,
    #[error("Grok could not complete the request. Check your connection and subscription usage, then try again.")]
    RequestFailed,
    #[error("Grok did not finish before the time limit. Check the browser sign-in or retry the request.")]
    TimedOut,
    #[error("The Grok response exceeded Freely's local output limit. Ask for a shorter answer.")]
    OutputTooLarge,
}

#[derive(Debug, Clone, PartialEq, Error)]
pub enum LlmError {
    #[error("Select an answer connection in meeting preparation.")]
    NoAnswerConnection,
    #[error("The connection did not finish the sample with visible text.")]
    AnswerVerificationFailed,
    #[error(transparent)]
    Xai(#[from] XaiError),
    #[error(transparent)]
    XaiCatalog(#[from] XaiCatalogError),
    #[error(transparent)]
    OpenAi(#[from] OpenAiError),
    #[error(transparent)]
    ChatGptPlan(#[from] ChatGptPlanError),
    #[error(transparent)]
    Anthropic(#[from] AnthropicError),
    #[error(transparent)]
    Gemini(#[from] GeminiError),
    #[error("{label}: {error}", label = .provider.label())]
    CompatibleChat {
        provider: ApiAnswerProvider,
        #[source]
        error: CompatibleChatError,
    },
    #[error("Custom answer: {0}")]
    CustomAnswer(#[source] CompatibleChatError),
    #[error(transparent)]
    LocalAnswer(#[from] LocalAnswerError),
    #[error(transparent)]
    GrokBuild(#[from] GrokBuildError),
    #[error(transparent)]
    OAuth(#[from] OAuthError),
    #[error("Request cancelled")]
    Cancelled,
}

impl LlmError {
    pub fn classified_failure(&self) -> freely_diag::ClassifiedFailure {
        use freely_diag::ClassifiedFailure as Cf;
        match self {
            Self::Cancelled => Cf::Cancelled,
            Self::NoAnswerConnection => Cf::AnswerConnectionRequired,
            Self::AnswerVerificationFailed => Cf::AnswerVerificationFailed,
            Self::OpenAi(_) | Self::ChatGptPlan(_) => Cf::OpenAiRequestFailed,
            Self::Anthropic(_) => Cf::AnthropicRequestFailed,
            Self::Gemini(_) => Cf::GeminiRequestFailed,
            Self::CompatibleChat { .. } | Self::CustomAnswer(_) => Cf::CompatibleChatRequestFailed,
            Self::LocalAnswer(_) => Cf::LocalAnswerRequestFailed,
            Self::XaiCatalog(_) => Cf::XaiCatalogFailed,
            Self::Xai(e) => match e {
                XaiError::Unauthorized { status } => Cf::XaiUnauthorized(*status),
                XaiError::Server { status } => Cf::XaiServer(*status),
                XaiError::Rejected { status } => Cf::XaiRejected(*status),
                XaiError::RateLimited { .. } => Cf::XaiRateLimited,
                XaiError::MissingCredential => Cf::XaiMissingCredential,
                XaiError::InvalidConfiguration => Cf::XaiInvalidConfiguration,
                XaiError::ContextTooLarge => Cf::XaiContextTooLarge,
                XaiError::InvalidImage => Cf::XaiInvalidImage,
                XaiError::LocalRateLimited => Cf::XaiLocalRateLimited,
                XaiError::Offline => Cf::XaiOffline,
                XaiError::Network => Cf::XaiNetwork,
                XaiError::FirstOutputTimeout => Cf::XaiFirstOutputTimeout,
                XaiError::InactivityTimeout => Cf::XaiInactivityTimeout,
                XaiError::DeadlineExceeded => Cf::XaiDeadlineExceeded,
                XaiError::MalformedStream => Cf::XaiMalformedStream,
                XaiError::EarlyEof => Cf::XaiEarlyEof,
                XaiError::ProviderFailure => Cf::XaiProviderFailure,
                XaiError::OutputBufferOverflow => Cf::XaiOutputBufferOverflow,
            },
            Self::GrokBuild(e) => match e {
                GrokBuildError::NotInstalled => Cf::GrokBuildNotInstalled,
                GrokBuildError::SignInRequired => Cf::GrokBuildSignInRequired,
                GrokBuildError::SignInFailed => Cf::GrokBuildSignInFailed,
                GrokBuildError::ModelUnavailable => Cf::GrokBuildModelUnavailable,
                GrokBuildError::InvalidResponse => Cf::GrokBuildInvalidResponse,
                GrokBuildError::IncompatibleRuntime => Cf::GrokBuildIncompatibleRuntime,
                GrokBuildError::RequestFailed => Cf::GrokBuildRequestFailed,
                GrokBuildError::TimedOut => Cf::GrokBuildTimedOut,
                GrokBuildError::OutputTooLarge => Cf::GrokBuildOutputTooLarge,
            },
            Self::OAuth(e) => match e {
                OAuthError::RegistrationRequired => Cf::OAuthRegistrationRequired,
                OAuthError::InvalidConfiguration => Cf::OAuthInvalidConfiguration,
                OAuthError::InvalidDiscovery => Cf::OAuthInvalidDiscovery,
                OAuthError::InvalidCallback => Cf::OAuthInvalidCallback,
                OAuthError::Denied => Cf::OAuthDenied,
                OAuthError::MalformedResponse => Cf::OAuthMalformedResponse,
                OAuthError::Expired => Cf::OAuthExpired,
                OAuthError::Unavailable | OAuthError::CredentialStore => Cf::OAuthUnavailable,
                OAuthError::ClientRejected => Cf::OAuthClientRejected,
                OAuthError::ScopeUnavailable => Cf::OAuthScopeUnavailable,
                OAuthError::Disconnected => Cf::OAuthDisconnected,
                OAuthError::TimedOut => Cf::OAuthTimedOut,
                OAuthError::LocalDeletionFailed => Cf::OAuthLocalDeletionFailed,
                OAuthError::RevocationUnconfirmed => Cf::OAuthRevocationUnconfirmed,
                OAuthError::Cancelled => Cf::Cancelled,
            },
        }
    }
}

/// App-wide shared request rate limiter (12 req/min default) surviving session restarts.
struct BudgetState {
    limit: usize,
    starts: Vec<Instant>,
    backoff_until: Option<Instant>,
}

pub struct SharedRequestBudget {
    state: Mutex<BudgetState>,
}

impl Default for SharedRequestBudget {
    fn default() -> Self {
        Self::new(12)
    }
}

impl SharedRequestBudget {
    pub fn new(limit: usize) -> Self {
        Self {
            state: Mutex::new(BudgetState {
                limit: limit.clamp(1, 120),
                starts: Vec::new(),
                backoff_until: None,
            }),
        }
    }

    pub fn configure(&self, limit: usize) {
        self.state.lock().limit = limit.clamp(1, 120);
    }

    pub fn acquire(&self) -> Result<(), XaiError> {
        let now = Instant::now();
        let mut guard = self.state.lock();
        guard
            .starts
            .retain(|&t| now.saturating_duration_since(t) < Duration::from_secs(60));
        if let Some(until) = guard.backoff_until {
            if now < until {
                return Err(XaiError::RateLimited {
                    retry_after: Some((until - now).as_secs_f64()),
                });
            }
        }
        if guard.starts.len() >= guard.limit {
            return Err(XaiError::LocalRateLimited);
        }
        guard.starts.push(now);
        Ok(())
    }

    pub fn backoff(&self, seconds: f64) {
        if !seconds.is_finite() || seconds <= 0.0 {
            return;
        }
        let target = Instant::now() + Duration::from_secs_f64(seconds.min(86_400.0));
        let mut guard = self.state.lock();
        guard.backoff_until = Some(match guard.backoff_until {
            Some(prev) if prev > target => prev,
            _ => target,
        });
    }
}
