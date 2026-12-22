//! Why an answer did not arrive, for someone in the middle of a call. The
//! provider's own words describe a request, and a check in Settings shows
//! them. Diagnostics keep the exact failure.
use crate::{
    AnthropicError, ChatGptPlanError, CompatibleChatError, GeminiError, GrokBuildError, LlmError,
    LocalAnswerError, OpenAiError, XaiError,
};

/// The words are English and Russian. The English ones travel between the
/// processes, so they are also how an interface recognizes a failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnswerFailure {
    BrokeOff,
    Offline,
    Late,
    Stalled,
    Busy,
    TooOften,
    Payment,
    Refused,
    Settings,
    TooLong,
    NoImages,
    Unreadable,
    GaveUp,
    LocalBrokeOff,
    LongAnswer,
    TooFast,
    NoWords,
}

impl AnswerFailure {
    pub const ALL: [Self; 17] = [
        Self::BrokeOff,
        Self::Offline,
        Self::Late,
        Self::Stalled,
        Self::Busy,
        Self::TooOften,
        Self::Payment,
        Self::Refused,
        Self::Settings,
        Self::TooLong,
        Self::NoImages,
        Self::Unreadable,
        Self::GaveUp,
        Self::LocalBrokeOff,
        Self::LongAnswer,
        Self::TooFast,
        Self::NoWords,
    ];

    pub const fn words(self) -> (&'static str, &'static str) {
        match self {
            Self::BrokeOff => (
                "The connection broke off before the answer was finished.",
                "Соединение оборвалось до конца ответа.",
            ),
            Self::Offline => (
                "There is no network connection.",
                "Нет подключения к сети.",
            ),
            Self::Late => (
                "No answer came in time.",
                "Ответ не пришёл вовремя.",
            ),
            Self::Stalled => (
                "The rest of the answer did not come in time.",
                "Продолжение ответа не пришло вовремя.",
            ),
            Self::Busy => (
                "The service is busy. Try again in a moment.",
                "Сервис занят. Попробуйте ещё раз чуть позже.",
            ),
            Self::TooOften => (
                "Freely reached its limit of requests per minute. Try again in a moment.",
                "Достигнут предел запросов в минуту, заданный в Freely. Попробуйте ещё раз чуть позже.",
            ),
            Self::Payment => (
                "The service asks for payment. Check your account there.",
                "Сервис требует оплаты. Проверьте свой счёт на его сайте.",
            ),
            Self::Refused => (
                "The service did not accept the request. Check the model in Settings after the meeting.",
                "Сервис не принял запрос. Проверьте модель в настройках после встречи.",
            ),
            Self::Settings => (
                "This connection is not set up correctly. Check it in Settings after the meeting.",
                "Подключение настроено неверно. Проверьте его в настройках после встречи.",
            ),
            Self::TooLong => (
                "The question and the conversation around it are too long for this model.",
                "Вопрос вместе с разговором слишком длинный для этой модели.",
            ),
            Self::NoImages => (
                "This connection can't take a picture of the screen.",
                "Это подключение не принимает снимок экрана.",
            ),
            Self::Unreadable => (
                "The service sent an answer that Freely can't read. Try again.",
                "Freely не может прочитать ответ сервиса. Попробуйте ещё раз.",
            ),
            Self::GaveUp => (
                "The service could not finish the answer. Try again.",
                "Сервис не смог закончить ответ. Попробуйте ещё раз.",
            ),
            Self::LocalBrokeOff => (
                "The local server stopped before the answer was finished. Check that it is running.",
                "Локальный сервер остановился до конца ответа. Проверьте, что он работает.",
            ),
            Self::LongAnswer => (
                "The answer is longer than Freely can show. Ask for a shorter one.",
                "Ответ длиннее, чем Freely может показать. Попросите ответить короче.",
            ),
            Self::TooFast => (
                "The answer came faster than Freely could show it. Try again.",
                "Freely не успел показать ответ. Попробуйте ещё раз.",
            ),
            Self::NoWords => (
                "The model sent no words. Try again or choose another model.",
                "Модель ничего не написала. Попробуйте ещё раз или выберите другую модель.",
            ),
        }
    }

    /// The failure behind a provider's error. An access problem has words of
    /// its own, and so has a sign-in.
    pub fn from_error(error: &LlmError) -> Option<Self> {
        use LlmError::*;
        Some(match error {
            AnswerVerificationFailed => Self::NoWords,
            Xai(error) => match error {
                XaiError::InvalidConfiguration => Self::Settings,
                XaiError::ContextTooLarge => Self::TooLong,
                XaiError::InvalidImage => Self::NoImages,
                XaiError::RateLimited { .. } | XaiError::Server { .. } => Self::Busy,
                XaiError::LocalRateLimited => Self::TooOften,
                XaiError::Rejected { status: 402 } => Self::Payment,
                XaiError::Rejected { .. } => Self::Refused,
                XaiError::Offline => Self::Offline,
                XaiError::Network | XaiError::EarlyEof => Self::BrokeOff,
                XaiError::FirstOutputTimeout => Self::Late,
                XaiError::InactivityTimeout | XaiError::DeadlineExceeded => Self::Stalled,
                XaiError::MalformedStream => Self::Unreadable,
                XaiError::ProviderFailure => Self::GaveUp,
                XaiError::OutputBufferOverflow => Self::TooFast,
                XaiError::MissingCredential | XaiError::Unauthorized { .. } => return None,
            },
            OpenAi(error) => match error {
                OpenAiError::InvalidConfiguration => Self::Settings,
                OpenAiError::ContextTooLarge => Self::TooLong,
                OpenAiError::UnconfirmedVision | OpenAiError::InvalidImage => Self::NoImages,
                OpenAiError::RateLimited { .. } | OpenAiError::Unavailable { .. } => Self::Busy,
                OpenAiError::LocalRateLimited => Self::TooOften,
                OpenAiError::Rejected { status: 402 } => Self::Payment,
                OpenAiError::Rejected { .. } => Self::Refused,
                OpenAiError::Network | OpenAiError::Interrupted => Self::BrokeOff,
                OpenAiError::TimedOut => Self::Late,
                OpenAiError::MalformedStream => Self::Unreadable,
                OpenAiError::ProviderFailure => Self::GaveUp,
                OpenAiError::OutputTooLarge => Self::LongAnswer,
                _ => return None,
            },
            Anthropic(error) => match error {
                AnthropicError::InvalidConfiguration => Self::Settings,
                AnthropicError::ContextTooLarge => Self::TooLong,
                AnthropicError::UnsupportedImage => Self::NoImages,
                AnthropicError::RateLimited { .. } | AnthropicError::Unavailable { .. } => {
                    Self::Busy
                }
                AnthropicError::Rejected { status: 402 } => Self::Payment,
                AnthropicError::Rejected { .. } => Self::Refused,
                AnthropicError::Network | AnthropicError::Interrupted => Self::BrokeOff,
                AnthropicError::TimedOut => Self::Late,
                AnthropicError::MalformedStream => Self::Unreadable,
                AnthropicError::ProviderFailure => Self::GaveUp,
                AnthropicError::OutputTooLarge => Self::LongAnswer,
                _ => return None,
            },
            Gemini(error) => match error {
                GeminiError::InvalidConfiguration => Self::Settings,
                GeminiError::ContextTooLarge => Self::TooLong,
                GeminiError::UnsupportedImage => Self::NoImages,
                GeminiError::RateLimited { .. } | GeminiError::Unavailable { .. } => Self::Busy,
                GeminiError::Rejected { status: 402 } => Self::Payment,
                GeminiError::Rejected { .. } => Self::Refused,
                GeminiError::Network | GeminiError::Interrupted => Self::BrokeOff,
                GeminiError::TimedOut => Self::Late,
                GeminiError::MalformedStream => Self::Unreadable,
                GeminiError::ProviderFailure => Self::GaveUp,
                GeminiError::OutputTooLarge => Self::LongAnswer,
                _ => return None,
            },
            ChatGptPlan(error) => match error {
                ChatGptPlanError::ContextTooLarge => Self::TooLong,
                ChatGptPlanError::UnsupportedImage => Self::NoImages,
                ChatGptPlanError::InvalidRequest => Self::Settings,
                ChatGptPlanError::RateLimited { .. } | ChatGptPlanError::Unavailable { .. } => {
                    Self::Busy
                }
                ChatGptPlanError::Rejected { .. } => Self::Refused,
                ChatGptPlanError::Network | ChatGptPlanError::Interrupted => Self::BrokeOff,
                ChatGptPlanError::TimedOut => Self::Late,
                ChatGptPlanError::MalformedStream => Self::Unreadable,
                ChatGptPlanError::ProviderFailure => Self::GaveUp,
                ChatGptPlanError::OutputTooLarge => Self::LongAnswer,
                _ => return None,
            },
            CompatibleChat { error, .. } | CustomAnswer(error) => match error {
                CompatibleChatError::InvalidConfiguration
                | CompatibleChatError::ModelUnavailable
                | CompatibleChatError::UnexpectedModel => Self::Settings,
                CompatibleChatError::ContextTooLarge => Self::TooLong,
                CompatibleChatError::UnsupportedImage => Self::NoImages,
                CompatibleChatError::RateLimited => Self::Busy,
                CompatibleChatError::PaymentRequired => Self::Payment,
                CompatibleChatError::Rejected { status: 500.. } => Self::Busy,
                CompatibleChatError::Rejected { .. } => Self::Refused,
                CompatibleChatError::Network | CompatibleChatError::Interrupted => Self::BrokeOff,
                CompatibleChatError::TimedOut => Self::Late,
                CompatibleChatError::MalformedStream | CompatibleChatError::ProtectedResponse => {
                    Self::Unreadable
                }
                CompatibleChatError::OutputTooLarge => Self::LongAnswer,
                _ => return None,
            },
            LocalAnswer(error) => match error {
                LocalAnswerError::InvalidConfiguration => Self::Settings,
                LocalAnswerError::ContextTooLarge => Self::TooLong,
                LocalAnswerError::UnsupportedImage => Self::NoImages,
                LocalAnswerError::RateLimited => Self::TooOften,
                LocalAnswerError::Interrupted => Self::LocalBrokeOff,
                LocalAnswerError::MalformedStream => Self::Unreadable,
                LocalAnswerError::OutputTooLarge => Self::LongAnswer,
                LocalAnswerError::NoAnswer => Self::NoWords,
                _ => return None,
            },
            GrokBuild(error) => match error {
                GrokBuildError::InvalidResponse => Self::Unreadable,
                GrokBuildError::RequestFailed => Self::GaveUp,
                GrokBuildError::TimedOut => Self::Late,
                GrokBuildError::OutputTooLarge => Self::LongAnswer,
                _ => return None,
            },
            XaiCatalog(_) | OAuth(_) | NoAnswerConnection | Cancelled => return None,
        })
    }

    /// The failure that an error names in these words, wherever they stand
    /// in it.
    pub fn named(error: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|failure| error.contains(failure.words().0))
    }

    /// Whether the network of this computer is the place to look.
    pub fn is_about_the_network(self) -> bool {
        matches!(self, Self::BrokeOff | Self::Offline | Self::Stalled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_failure_is_named_by_its_own_words_in_both_languages() {
        for failure in AnswerFailure::ALL {
            let (english, russian) = failure.words();
            assert_eq!(AnswerFailure::named(english), Some(failure));
            assert_eq!(
                AnswerFailure::named(&format!("Timed out\n{english}")),
                Some(failure)
            );
            assert!(english.ends_with('.') && russian.ends_with('.'));
            assert!(russian.chars().any(|letter| ('а'..='я').contains(&letter)));
            for technical in ["stream", "terminal", "backoff", "HTTP", "budget", "timeout"] {
                assert!(!english.contains(technical), "{english}");
            }
        }
        assert_eq!(AnswerFailure::named("Rate limited"), None);
    }

    #[test]
    fn a_lost_connection_sounds_the_same_for_every_provider() {
        let lost: [LlmError; 6] = [
            XaiError::Network.into(),
            OpenAiError::Network.into(),
            AnthropicError::Network.into(),
            GeminiError::Network.into(),
            ChatGptPlanError::Network.into(),
            LlmError::CustomAnswer(CompatibleChatError::Network),
        ];
        for error in &lost {
            assert_eq!(
                AnswerFailure::from_error(error),
                Some(AnswerFailure::BrokeOff)
            );
        }
        assert!(AnswerFailure::BrokeOff.is_about_the_network());
        // A server on this computer needs no network.
        let local = AnswerFailure::from_error(&LocalAnswerError::Interrupted.into()).unwrap();
        assert!(!local.is_about_the_network());
        assert_eq!(
            AnswerFailure::from_error(&OpenAiError::Unauthorized { status: 401 }.into()),
            None
        );
    }
}
