//! Recognize access failures without parsing or forwarding provider text.
use crate::{
    AnthropicError, ChatGptAuthError, ChatGptPlanError, CompatibleChatError, GeminiError,
    GrokBuildError, LlmError, LocalAnswerError, OpenAiError, XaiCatalogError, XaiError,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnswerConnectionIssue {
    Plan,
    KeyUnavailable,
    Authentication,
    Permission,
    LocalAuthentication,
    LocalUnavailable,
    Billing,
    RateLimit,
    Unreachable,
}

impl AnswerConnectionIssue {
    pub fn from_error(error: &LlmError) -> Option<Self> {
        use LlmError::*;
        match error {
            ChatGptPlan(
                ChatGptPlanError::Unauthorized { status: 401 | 403 }
                | ChatGptPlanError::ModelUnavailable
                | ChatGptPlanError::SessionUnavailable
                | ChatGptPlanError::Account(
                    ChatGptAuthError::Denied
                    | ChatGptAuthError::InvalidGrant
                    | ChatGptAuthError::ClientRejected
                    | ChatGptAuthError::InvalidIdentity
                    | ChatGptAuthError::PlanPermissionMissing
                    | ChatGptAuthError::PlanApprovalRequired
                    | ChatGptAuthError::SessionExpired
                    | ChatGptAuthError::CatalogRejected { status: 401 | 403 },
                ),
            )
            | GrokBuild(
                GrokBuildError::SignInRequired
                | GrokBuildError::ModelUnavailable
                | GrokBuildError::NotInstalled,
            ) => Some(Self::Plan),
            XaiCatalog(XaiCatalogError::Provider(e)) => Self::from_error(&Xai(e.clone())),
            CompatibleChat { error, .. } | CustomAnswer(error) => match error {
                CompatibleChatError::MissingCredential => Some(Self::KeyUnavailable),
                CompatibleChatError::Unauthorized { status } => Some(Self::denial(*status)),
                CompatibleChatError::PaymentRequired => Some(Self::Billing),
                CompatibleChatError::RateLimited => Some(Self::RateLimit),
                CompatibleChatError::Network | CompatibleChatError::TimedOut => {
                    Some(Self::Unreachable)
                }
                _ => None,
            },
            LocalAnswer(LocalAnswerError::Unauthorized { .. }) => Some(Self::LocalAuthentication),
            LocalAnswer(LocalAnswerError::Network | LocalAnswerError::TimedOut) => {
                Some(Self::LocalUnavailable)
            }
            Xai(XaiError::MissingCredential)
            | OpenAi(OpenAiError::MissingCredential)
            | Gemini(GeminiError::MissingCredential)
            | Anthropic(AnthropicError::MissingCredential) => Some(Self::KeyUnavailable),
            Xai(XaiError::Unauthorized { status })
            | OpenAi(OpenAiError::Unauthorized { status })
            | Gemini(GeminiError::Unauthorized { status })
            | Anthropic(AnthropicError::Unauthorized { status }) => Some(Self::denial(*status)),
            Xai(XaiError::Rejected { status: 402 })
            | OpenAi(OpenAiError::Rejected { status: 402 })
            | Gemini(GeminiError::Rejected { status: 402 })
            | Anthropic(AnthropicError::Rejected { status: 402 }) => Some(Self::Billing),
            Xai(XaiError::RateLimited { .. } | XaiError::LocalRateLimited)
            | OpenAi(OpenAiError::RateLimited { .. } | OpenAiError::LocalRateLimited)
            | Gemini(GeminiError::RateLimited { .. })
            | Anthropic(AnthropicError::RateLimited { .. }) => Some(Self::RateLimit),
            XaiCatalog(XaiCatalogError::TimedOut)
            | Xai(
                XaiError::Network
                | XaiError::Offline
                | XaiError::Server { .. }
                | XaiError::DeadlineExceeded
                | XaiError::FirstOutputTimeout
                | XaiError::InactivityTimeout,
            )
            | OpenAi(
                OpenAiError::Network | OpenAiError::TimedOut | OpenAiError::Unavailable { .. },
            )
            | Gemini(
                GeminiError::Network | GeminiError::TimedOut | GeminiError::Unavailable { .. },
            )
            | Anthropic(
                AnthropicError::Network
                | AnthropicError::TimedOut
                | AnthropicError::Unavailable { .. },
            ) => Some(Self::Unreachable),
            _ => None,
        }
    }

    fn denial(status: u16) -> Self {
        if status == 403 {
            Self::Permission
        } else {
            Self::Authentication
        }
    }

    pub fn needs_key(self) -> bool {
        matches!(self, Self::KeyUnavailable | Self::Authentication)
    }

    pub fn access_denied(self) -> bool {
        self.needs_key()
            || matches!(
                self,
                Self::Permission | Self::LocalAuthentication | Self::Plan
            )
    }
}
