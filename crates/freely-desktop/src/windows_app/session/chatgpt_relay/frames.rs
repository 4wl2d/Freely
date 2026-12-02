use freely_llm::{
    ChatGptAuthError, ChatGptPlanError, LlmError, LlmEvent, LlmIncompleteReason, LlmRequest,
    LlmUsage,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

// Match PlanRequest's input budget and ResponsesHttp's decoded answer limit.
const MAX_INPUT_TOKENS: usize = 16_000;
const MAX_INPUT_BYTES: usize = MAX_INPUT_TOKENS * 4;
const MAX_DELTA_BYTES: usize = 128 * 1024;
// A JSON escape takes up to six bytes for one byte of input text.
pub(super) const REQUEST_BYTES: usize = MAX_INPUT_BYTES * 6 + 1024;
pub(super) const RESPONSE_BYTES: usize = MAX_DELTA_BYTES * 6 + 1024;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Request {
    Start { epoch: u64, request: TextRequest },
    Drain { epoch: u64 },
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Reply {
    Event {
        epoch: u64,
        id: Uuid,
        event: Event,
    },
    Failed {
        epoch: u64,
        id: Uuid,
        failure: Failure,
    },
    Drained {
        epoch: u64,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TextRequest {
    pub(super) id: Uuid,
    cache_key: Uuid,
    diagnostic_session_id: Option<Uuid>,
    trusted_instructions: String,
    selected_context: String,
    estimated_input_tokens: usize,
    detailed: bool,
}

impl TextRequest {
    pub(super) fn from_request(request: LlmRequest) -> Result<Self, LlmError> {
        if request.image.is_some() {
            return Err(ChatGptPlanError::UnsupportedImage.into());
        }
        let frame = Self {
            id: request.diagnostic_request_id,
            cache_key: Uuid::parse_str(&request.session_cache_key)
                .map_err(|_| ChatGptPlanError::InvalidRequest)?,
            diagnostic_session_id: request.diagnostic_session_id,
            trusted_instructions: request.trusted_instructions,
            selected_context: request.selected_context,
            estimated_input_tokens: request.estimated_input_tokens,
            detailed: request.detailed,
        };
        frame.validate()?;
        Ok(frame)
    }

    pub(super) fn into_request(self) -> Result<LlmRequest, LlmError> {
        self.validate()?;
        Ok(LlmRequest {
            trusted_instructions: self.trusted_instructions,
            selected_context: self.selected_context,
            estimated_input_tokens: self.estimated_input_tokens,
            session_cache_key: self.cache_key.to_string(),
            image: None,
            detailed: self.detailed,
            diagnostic_session_id: self.diagnostic_session_id,
            diagnostic_request_id: self.id,
        })
    }

    fn validate(&self) -> Result<(), LlmError> {
        if self
            .diagnostic_session_id
            .is_some_and(|id| id != self.cache_key)
        {
            return Err(ChatGptPlanError::InvalidRequest.into());
        }
        let text_bytes = self
            .trusted_instructions
            .len()
            .saturating_add(self.selected_context.len());
        if text_bytes > MAX_INPUT_BYTES
            || !(1..=MAX_INPUT_TOKENS).contains(&self.estimated_input_tokens)
            || self.selected_context.trim().is_empty()
        {
            return Err(ChatGptPlanError::ContextTooLarge.into());
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Event {
    TextDelta(String),
    Usage {
        input_tokens: Option<usize>,
        output_tokens: Option<usize>,
        total_tokens: Option<usize>,
        cached_input_tokens: Option<usize>,
        reasoning_tokens: Option<usize>,
    },
    Completed,
    Incomplete(IncompleteReason),
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum IncompleteReason {
    OutputLimit,
    ContentFilter,
    Unknown,
}

impl Event {
    pub(super) fn from_event(event: LlmEvent) -> Result<Self, LlmError> {
        let event = match event {
            LlmEvent::TextDelta(text) => Self::TextDelta(text),
            LlmEvent::Usage(usage) => Self::Usage {
                input_tokens: usage.input_tokens,
                output_tokens: usage.output_tokens,
                total_tokens: usage.total_tokens,
                cached_input_tokens: usage.cached_input_tokens,
                reasoning_tokens: usage.reasoning_tokens,
            },
            LlmEvent::Completed => Self::Completed,
            LlmEvent::Incomplete(reason) => Self::Incomplete(match reason {
                LlmIncompleteReason::OutputLimit => IncompleteReason::OutputLimit,
                LlmIncompleteReason::ContentFilter => IncompleteReason::ContentFilter,
                LlmIncompleteReason::Unknown => IncompleteReason::Unknown,
            }),
            LlmEvent::RetryScheduled { .. } | LlmEvent::ProviderPrivacy { .. } => {
                return Err(ChatGptPlanError::MalformedStream.into());
            }
        };
        event.validate()?;
        Ok(event)
    }

    pub(super) fn into_event(self) -> Result<LlmEvent, LlmError> {
        self.validate()?;
        Ok(match self {
            Self::TextDelta(text) => LlmEvent::TextDelta(text),
            Self::Usage {
                input_tokens,
                output_tokens,
                total_tokens,
                cached_input_tokens,
                reasoning_tokens,
            } => LlmEvent::Usage(LlmUsage {
                input_tokens,
                output_tokens,
                total_tokens,
                cached_input_tokens,
                reasoning_tokens,
            }),
            Self::Completed => LlmEvent::Completed,
            Self::Incomplete(reason) => LlmEvent::Incomplete(match reason {
                IncompleteReason::OutputLimit => LlmIncompleteReason::OutputLimit,
                IncompleteReason::ContentFilter => LlmIncompleteReason::ContentFilter,
                IncompleteReason::Unknown => LlmIncompleteReason::Unknown,
            }),
        })
    }

    pub(super) fn is_terminal(&self) -> bool {
        matches!(self, Self::Completed | Self::Incomplete(_))
    }

    fn validate(&self) -> Result<(), LlmError> {
        if matches!(self, Self::TextDelta(text) if text.len() > MAX_DELTA_BYTES) {
            return Err(ChatGptPlanError::OutputTooLarge.into());
        }
        Ok(())
    }
}

// All fields are fixed codes or bounded scalars. Provider error strings never
// cross the pipe.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Failure {
    Cancelled,
    Account(AccountFailure),
    ModelUnavailable,
    ContextTooLarge,
    UnsupportedImage,
    InvalidRequest,
    Unauthorized { status: u16 },
    RateLimited { retry_after: Option<f64> },
    Unavailable { status: u16 },
    Rejected { status: u16 },
    Network,
    SessionUnavailable,
    TimedOut,
    MalformedStream,
    Interrupted,
    ProviderFailure,
    OutputTooLarge,
}

impl Failure {
    pub(super) fn from_error(error: LlmError) -> Self {
        let error = match error {
            LlmError::Cancelled => return Self::Cancelled,
            LlmError::ChatGptPlan(error) => error,
            _ => return Self::SessionUnavailable,
        };
        match error {
            ChatGptPlanError::Account(error) => Self::Account(error.into()),
            ChatGptPlanError::ModelUnavailable => Self::ModelUnavailable,
            ChatGptPlanError::ContextTooLarge => Self::ContextTooLarge,
            ChatGptPlanError::UnsupportedImage => Self::UnsupportedImage,
            ChatGptPlanError::InvalidRequest => Self::InvalidRequest,
            ChatGptPlanError::Unauthorized { status } => Self::Unauthorized { status },
            ChatGptPlanError::RateLimited { retry_after } => Self::RateLimited {
                retry_after: valid_retry_after(retry_after),
            },
            ChatGptPlanError::Unavailable { status } => Self::Unavailable { status },
            ChatGptPlanError::Rejected { status } => Self::Rejected { status },
            ChatGptPlanError::Network => Self::Network,
            ChatGptPlanError::SessionUnavailable => Self::SessionUnavailable,
            ChatGptPlanError::TimedOut => Self::TimedOut,
            ChatGptPlanError::MalformedStream => Self::MalformedStream,
            ChatGptPlanError::Interrupted => Self::Interrupted,
            ChatGptPlanError::ProviderFailure => Self::ProviderFailure,
            ChatGptPlanError::OutputTooLarge => Self::OutputTooLarge,
        }
    }

    pub(super) fn into_error(self) -> LlmError {
        let error = match self {
            Self::Cancelled => return LlmError::Cancelled,
            Self::Account(error) => ChatGptPlanError::Account(error.into()),
            Self::ModelUnavailable => ChatGptPlanError::ModelUnavailable,
            Self::ContextTooLarge => ChatGptPlanError::ContextTooLarge,
            Self::UnsupportedImage => ChatGptPlanError::UnsupportedImage,
            Self::InvalidRequest => ChatGptPlanError::InvalidRequest,
            Self::Unauthorized { status } => ChatGptPlanError::Unauthorized { status },
            Self::RateLimited { retry_after } => ChatGptPlanError::RateLimited {
                retry_after: valid_retry_after(retry_after),
            },
            Self::Unavailable { status } => ChatGptPlanError::Unavailable { status },
            Self::Rejected { status } => ChatGptPlanError::Rejected { status },
            Self::Network => ChatGptPlanError::Network,
            Self::SessionUnavailable => ChatGptPlanError::SessionUnavailable,
            Self::TimedOut => ChatGptPlanError::TimedOut,
            Self::MalformedStream => ChatGptPlanError::MalformedStream,
            Self::Interrupted => ChatGptPlanError::Interrupted,
            Self::ProviderFailure => ChatGptPlanError::ProviderFailure,
            Self::OutputTooLarge => ChatGptPlanError::OutputTooLarge,
        };
        error.into()
    }
}

fn valid_retry_after(delay: Option<f64>) -> Option<f64> {
    delay.filter(|delay| (0.0..=86_400.0).contains(delay))
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum AccountFailure {
    InvalidConfiguration,
    InvalidDiscovery,
    CallbackUnavailable,
    InvalidCallback,
    Denied,
    TimedOut,
    Connection,
    InvalidGrant,
    ClientRejected,
    MalformedToken,
    InvalidIdentity,
    PlanPermissionMissing,
    PlanApprovalRequired,
    SessionExpired,
    MalformedCatalog,
    CatalogRejected { status: u16 },
    RevocationUnconfirmed,
}

impl From<ChatGptAuthError> for AccountFailure {
    fn from(error: ChatGptAuthError) -> Self {
        match error {
            ChatGptAuthError::InvalidConfiguration => Self::InvalidConfiguration,
            ChatGptAuthError::InvalidDiscovery => Self::InvalidDiscovery,
            ChatGptAuthError::CallbackUnavailable => Self::CallbackUnavailable,
            ChatGptAuthError::InvalidCallback => Self::InvalidCallback,
            ChatGptAuthError::Denied => Self::Denied,
            ChatGptAuthError::TimedOut => Self::TimedOut,
            ChatGptAuthError::Connection => Self::Connection,
            ChatGptAuthError::InvalidGrant => Self::InvalidGrant,
            ChatGptAuthError::ClientRejected => Self::ClientRejected,
            ChatGptAuthError::MalformedToken => Self::MalformedToken,
            ChatGptAuthError::InvalidIdentity => Self::InvalidIdentity,
            ChatGptAuthError::PlanPermissionMissing => Self::PlanPermissionMissing,
            ChatGptAuthError::PlanApprovalRequired => Self::PlanApprovalRequired,
            ChatGptAuthError::SessionExpired => Self::SessionExpired,
            ChatGptAuthError::MalformedCatalog => Self::MalformedCatalog,
            ChatGptAuthError::CatalogRejected { status } => Self::CatalogRejected { status },
            ChatGptAuthError::RevocationUnconfirmed => Self::RevocationUnconfirmed,
        }
    }
}

impl From<AccountFailure> for ChatGptAuthError {
    fn from(error: AccountFailure) -> Self {
        match error {
            AccountFailure::InvalidConfiguration => Self::InvalidConfiguration,
            AccountFailure::InvalidDiscovery => Self::InvalidDiscovery,
            AccountFailure::CallbackUnavailable => Self::CallbackUnavailable,
            AccountFailure::InvalidCallback => Self::InvalidCallback,
            AccountFailure::Denied => Self::Denied,
            AccountFailure::TimedOut => Self::TimedOut,
            AccountFailure::Connection => Self::Connection,
            AccountFailure::InvalidGrant => Self::InvalidGrant,
            AccountFailure::ClientRejected => Self::ClientRejected,
            AccountFailure::MalformedToken => Self::MalformedToken,
            AccountFailure::InvalidIdentity => Self::InvalidIdentity,
            AccountFailure::PlanPermissionMissing => Self::PlanPermissionMissing,
            AccountFailure::PlanApprovalRequired => Self::PlanApprovalRequired,
            AccountFailure::SessionExpired => Self::SessionExpired,
            AccountFailure::MalformedCatalog => Self::MalformedCatalog,
            AccountFailure::CatalogRejected { status } => Self::CatalogRejected { status },
            AccountFailure::RevocationUnconfirmed => Self::RevocationUnconfirmed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_llm::{LlmImage, LlmImageFormat};

    fn request() -> LlmRequest {
        LlmRequest::new("instructions", "context", 16, Uuid::new_v4().to_string())
    }

    #[test]
    fn request_limit_preserves_the_worst_case_json_and_diagnostic_ids() {
        let session_id = Uuid::new_v4();
        let mut input = LlmRequest::new(
            "",
            "\0".repeat(MAX_INPUT_BYTES),
            MAX_INPUT_TOKENS,
            session_id.to_string(),
        );
        input.diagnostic_session_id = Some(session_id);
        input.detailed = true;
        let id = input.diagnostic_request_id;
        let frame = Request::Start {
            epoch: u64::MAX,
            request: TextRequest::from_request(input).unwrap(),
        };
        let encoded = serde_json::to_vec(&frame).unwrap();
        assert!(encoded.len() <= REQUEST_BYTES);
        let decoded: Request = serde_json::from_slice(&encoded).unwrap();
        let Request::Start { epoch, request } = decoded else {
            panic!("expected a plan request");
        };
        assert_eq!(epoch, u64::MAX);
        let decoded = request.into_request().unwrap();
        assert_eq!(decoded.selected_context, "\0".repeat(MAX_INPUT_BYTES));
        assert_eq!(decoded.diagnostic_request_id, id);
        assert_eq!(decoded.diagnostic_session_id, Some(session_id));
        assert_eq!(decoded.session_cache_key, session_id.to_string());
        assert!(decoded.detailed);
    }

    #[test]
    fn request_rejects_images_mismatched_ids_and_invalid_text_budget() {
        let mut input = request();
        input.image = Some(LlmImage::new(vec![0], LlmImageFormat::Png));
        assert_eq!(
            TextRequest::from_request(input).err(),
            Some(ChatGptPlanError::UnsupportedImage.into())
        );

        let mut input = request();
        input.diagnostic_session_id = Some(Uuid::new_v4());
        assert_eq!(
            TextRequest::from_request(input).err(),
            Some(ChatGptPlanError::InvalidRequest.into())
        );

        let mut frame = TextRequest::from_request(request()).unwrap();
        frame.selected_context = "ж".repeat(MAX_INPUT_BYTES / 2 + 1);
        assert_eq!(
            frame.into_request().err(),
            Some(ChatGptPlanError::ContextTooLarge.into())
        );

        let mut input = request();
        input.estimated_input_tokens = 0;
        assert_eq!(
            TextRequest::from_request(input).err(),
            Some(ChatGptPlanError::ContextTooLarge.into())
        );
    }

    #[test]
    fn reply_limit_carries_escaped_delta_and_rejects_an_oversized_one() {
        let text = "\0".repeat(MAX_DELTA_BYTES);
        let event = Event::from_event(LlmEvent::TextDelta(text.clone())).unwrap();
        let frame = Reply::Event {
            epoch: u64::MAX,
            id: Uuid::new_v4(),
            event,
        };
        let encoded = serde_json::to_vec(&frame).unwrap();
        assert!(encoded.len() <= RESPONSE_BYTES);
        let decoded: Reply = serde_json::from_slice(&encoded).unwrap();
        let Reply::Event { event, .. } = decoded else {
            panic!("expected a reply event");
        };
        assert_eq!(event.into_event(), Ok(LlmEvent::TextDelta(text)));
        assert_eq!(
            Event::TextDelta("a".repeat(MAX_DELTA_BYTES + 1))
                .into_event()
                .err(),
            Some(ChatGptPlanError::OutputTooLarge.into())
        );
        let terminal =
            Event::from_event(LlmEvent::Incomplete(LlmIncompleteReason::ContentFilter)).unwrap();
        assert!(terminal.is_terminal());
        assert_eq!(
            terminal.into_event(),
            Ok(LlmEvent::Incomplete(LlmIncompleteReason::ContentFilter))
        );
    }

    #[test]
    fn failure_frames_keep_account_and_rate_details_as_typed_values() {
        for error in [
            ChatGptPlanError::Account(ChatGptAuthError::SessionExpired).into(),
            ChatGptPlanError::RateLimited {
                retry_after: Some(17.5),
            }
            .into(),
            LlmError::Cancelled,
        ] {
            let frame = Failure::from_error(error.clone());
            let encoded = serde_json::to_vec(&frame).unwrap();
            let decoded: Failure = serde_json::from_slice(&encoded).unwrap();
            assert_eq!(decoded.into_error(), error);
        }
        assert_eq!(
            Failure::from_error(LlmError::NoAnswerConnection).into_error(),
            ChatGptPlanError::SessionUnavailable.into()
        );
        assert_eq!(
            Failure::RateLimited {
                retry_after: Some(f64::INFINITY)
            }
            .into_error(),
            ChatGptPlanError::RateLimited { retry_after: None }.into()
        );
    }
}
