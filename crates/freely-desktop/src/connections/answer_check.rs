//! Recovery advice shared by both answer editors. Only typed failures reach
//! these notices. Never interpolate a server response or an entered key.
pub use freely_llm::AnswerConnectionIssue as Issue;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Denied,
    Confirmed,
}

/// A frozen answer may hide a newer result. A pending request, cancellation
/// or offline interruption says nothing about the selected account's access.
pub fn meeting_access(answer: &freely_app::AnswerSlice) -> Option<Access> {
    let latest = answer
        .presentation
        .latest_replacement()
        .or_else(|| answer.presentation.displayed())?;
    if latest
        .error
        .as_ref()
        .is_some_and(|error| error.domain == freely_core::AppErrorDomain::Credentials)
    {
        Some(Access::Denied)
    } else if latest.lifecycle == freely_core::AnswerLifecycle::Completed
        && !latest.text.trim().is_empty()
    {
        Some(Access::Confirmed)
    } else {
        None
    }
}

pub fn message(issue: Issue, russian: bool) -> &'static str {
    let (en, ru) = match issue {
        Issue::Plan => (
            "Reconnect the selected account and check model access.",
            "Подключите аккаунт заново и проверьте доступ к модели.",
        ),
        Issue::KeyUnavailable => (
            "The key is missing or locked. Unlock your credential store or enter a new key.",
            "Ключ недоступен. Разблокируйте хранилище или введите новый ключ.",
        ),
        Issue::Authentication => (
            "Authentication failed. Check the API key and load the models again.",
            "Ошибка авторизации. Проверьте ключ API и снова загрузите модели.",
        ),
        Issue::Permission => (
            "Access denied. Check this key’s project and model permissions.",
            "Доступ запрещён. Проверьте права ключа на доступ к проекту и модели.",
        ),
        Issue::LocalAuthentication => (
            "This local profile sends no key. For a server that requires one, use Custom server.",
            "Локальный профиль не отправляет ключ. Если нужен ключ, выберите «Свой сервер».",
        ),
        Issue::LocalUnavailable => (
            "Start the selected local server, check its address, then choose Load models again.",
            "Запустите выбранный локальный сервер, проверьте адрес и снова нажмите «Загрузить модели».",
        ),
        Issue::Billing => (
            "Check your provider’s API balance or spending limit before retrying.",
            "Проверьте баланс и лимит расходов на API у провайдера.",
        ),
        Issue::RateLimit => (
            "The request limit was reached. Wait a moment and try again.",
            "Достигнут лимит запросов. Подождите и повторите попытку.",
        ),
        Issue::Unreachable => (
            "The server did not respond. Check your connection and try again.",
            "Сервер не ответил. Проверьте подключение и повторите попытку.",
        ),
    };
    if russian {
        ru
    } else {
        en
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_llm::{
        AnthropicError, CompatibleChatError, GeminiError, LlmError, LocalAnswerError, OpenAiError,
        XaiError,
    };
    use freely_llm::{DesktopApiAnswerConnection, InMemoryCredentialStore};
    use freely_storage::ApiAnswerProvider;
    use std::sync::Arc;

    #[tokio::test]
    async fn all_named_routes_reject_a_missing_key_during_discovery_and_verification() {
        for provider in ApiAnswerProvider::ALL {
            let connection = DesktopApiAnswerConnection::new(
                provider,
                Arc::new(InMemoryCredentialStore::default()),
            );
            for error in [
                connection.models().await.unwrap_err(),
                connection.verify("fixture").await.unwrap_err(),
            ] {
                assert_eq!(
                    Issue::from_error(&error),
                    Some(Issue::KeyUnavailable),
                    "{provider:?} {error:?}"
                );
            }
        }
    }

    #[test]
    fn declined_plan_access_is_distinct_from_a_temporary_outage() {
        use freely_llm::{ChatGptAuthError, ChatGptPlanError, GrokBuildError};
        for error in [
            LlmError::ChatGptPlan(ChatGptPlanError::Unauthorized { status: 403 }),
            LlmError::ChatGptPlan(ChatGptAuthError::PlanApprovalRequired.into()),
            LlmError::ChatGptPlan(ChatGptAuthError::SessionExpired.into()),
            LlmError::GrokBuild(GrokBuildError::SignInRequired),
            LlmError::GrokBuild(GrokBuildError::ModelUnavailable),
        ] {
            let issue = Issue::from_error(&error).unwrap();
            assert!(issue.access_denied());
            assert!(!issue.needs_key());
        }
        for error in [
            LlmError::ChatGptPlan(ChatGptPlanError::Network),
            LlmError::ChatGptPlan(ChatGptAuthError::Connection.into()),
            LlmError::GrokBuild(GrokBuildError::TimedOut),
        ] {
            assert!(!Issue::from_error(&error).is_some_and(Issue::access_denied));
        }
    }

    #[test]
    fn only_authentication_failures_require_replacing_the_supplied_key() {
        for status in [401, 403] {
            let expected = if status == 403 {
                Issue::Permission
            } else {
                Issue::Authentication
            };
            let failure = CompatibleChatError::Unauthorized { status };
            for error in [
                LlmError::OpenAi(OpenAiError::Unauthorized { status }),
                LlmError::Anthropic(AnthropicError::Unauthorized { status }),
                LlmError::Gemini(GeminiError::Unauthorized { status }),
                LlmError::XaiCatalog(XaiError::Unauthorized { status }.into()),
                LlmError::Xai(XaiError::Unauthorized { status }),
                LlmError::CompatibleChat {
                    provider: ApiAnswerProvider::Groq,
                    error: failure.clone(),
                },
                LlmError::CustomAnswer(failure),
            ] {
                assert_eq!(Issue::from_error(&error), Some(expected));
            }
            assert_eq!(expected.needs_key(), status == 401);
            assert_ne!(message(expected, true), message(expected, false));
        }
        assert_eq!(
            Issue::from_error(&LlmError::Gemini(GeminiError::Unauthorized { status: 400 })),
            Some(Issue::Authentication)
        );
        assert_eq!(
            Issue::from_error(&LlmError::CustomAnswer(
                CompatibleChatError::PaymentRequired
            )),
            Some(Issue::Billing)
        );
        assert_eq!(
            Issue::from_error(&LlmError::LocalAnswer(LocalAnswerError::Unauthorized {
                status: 401
            })),
            Some(Issue::LocalAuthentication)
        );
        assert_eq!(Issue::from_error(&LlmError::AnswerVerificationFailed), None);
    }
}
