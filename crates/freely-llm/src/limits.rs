//! Output allowances for desktop meeting connections. Both settings and the
//! request builders must apply the same per-route ceiling.

use freely_storage::{AiPreferences, ApiAnswerProvider};

pub(crate) const MAX_OUTPUT_TOKENS: usize = 32_768;
pub(crate) const MAX_ANSWER_BYTES: usize = 128 * 1_024;
pub(crate) const IMAGE_TOKENS: usize = 8_000;

/// Keep the coordinator and wire encoders in agreement. Each model needs
/// space for the answer and 1,024 tokens for protocol framing.
pub(crate) fn input_token_limit(context: usize, output: usize) -> usize {
    context
        .saturating_sub(output)
        .saturating_sub(1_024)
        .min(16_000)
}

/// The same model budget is used before context selection and again when
/// encoding the request. Image tokens are reserved before the text cap.
#[derive(Clone, Copy)]
pub(crate) struct TokenBudget {
    context: usize,
    output: OutputTokenLimits,
}

impl TokenBudget {
    pub(crate) fn new(context: usize, normal: usize, detailed: usize) -> Self {
        Self {
            context,
            output: OutputTokenLimits { normal, detailed },
        }
    }

    pub(crate) fn valid_output(self, minimum: usize) -> bool {
        let range = minimum..=MAX_OUTPUT_TOKENS;
        range.contains(&self.output.normal) && range.contains(&self.output.detailed)
    }

    pub(crate) fn output(self, detailed: bool) -> usize {
        self.output.select(detailed)
    }

    pub(crate) fn input(self, detailed: bool, image_tokens: usize) -> usize {
        input_token_limit(
            self.context.saturating_sub(image_tokens),
            self.output(detailed),
        )
    }
}

/// Maximum normal and detailed answer lengths for one connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputTokenLimits {
    pub normal: usize,
    pub detailed: usize,
}

impl OutputTokenLimits {
    const CHAT_COMPLETIONS: Self = Self {
        normal: 256,
        detailed: 1_024,
    };

    pub(crate) fn select(self, detailed: bool) -> usize {
        if detailed {
            self.detailed
        } else {
            self.normal
        }
    }

    pub const fn for_api(provider: ApiAnswerProvider) -> Self {
        match provider {
            ApiAnswerProvider::OpenAi
            | ApiAnswerProvider::Anthropic
            | ApiAnswerProvider::Gemini => Self {
                normal: 1_024,
                detailed: 4_096,
            },
            ApiAnswerProvider::Xai => Self {
                normal: MAX_OUTPUT_TOKENS,
                detailed: MAX_OUTPUT_TOKENS,
            },
            ApiAnswerProvider::DeepSeek
            | ApiAnswerProvider::Mistral
            | ApiAnswerProvider::Groq
            | ApiAnswerProvider::OpenRouter => Self::CHAT_COMPLETIONS,
        }
    }

    pub const fn local() -> Self {
        Self::CHAT_COMPLETIONS
    }

    pub const fn custom() -> Self {
        Self::CHAT_COMPLETIONS
    }

    /// Preferences may lower either allowance. They cannot raise the route's ceiling.
    pub fn capped_by(self, preferences: &AiPreferences) -> Self {
        let maximum = preferences.max_output_tokens();
        Self {
            normal: self
                .normal
                .min(preferences.effective_normal_output_tokens())
                .min(maximum),
            detailed: self
                .detailed
                .min(preferences.detailed_output_tokens)
                .min(maximum),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LocalAnswerConfiguration, XaiConfiguration};

    #[test]
    fn meeting_limits_honor_both_preferences_and_context_without_raising_route_caps() {
        let defaults = AiPreferences::default();
        assert_eq!(
            OutputTokenLimits::local().capped_by(&defaults),
            OutputTokenLimits::local()
        );
        // Older preferences may carry a normal limit larger than the context.
        let ai = AiPreferences {
            normal_output_tokens: 4_096,
            detailed_output_tokens: 128,
            model_context_limit: 1_536,
            ..AiPreferences::default()
        };
        for provider in ApiAnswerProvider::ALL {
            let route = OutputTokenLimits::for_api(provider);
            let effective = route.capped_by(&ai);
            assert_eq!(effective.normal, 128);
            assert_eq!(effective.detailed, 128);
        }
        let xai = XaiConfiguration::from(&ai);
        assert_eq!(
            (xai.normal_output_tokens, xai.detailed_output_tokens),
            (128, 128)
        );
        let local = LocalAnswerConfiguration::new("fixture").with_output_caps(&ai);
        assert_eq!(
            (local.normal_output_tokens, local.detailed_output_tokens),
            (128, 128)
        );
        assert_eq!(
            OutputTokenLimits::custom().capped_by(&ai),
            OutputTokenLimits {
                normal: 128,
                detailed: 128
            }
        );
    }
}
