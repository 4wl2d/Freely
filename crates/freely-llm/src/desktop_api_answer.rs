mod failure;
mod issue;
pub use failure::AnswerFailure;
pub use issue::AnswerConnectionIssue;

use crate::chat_completions::NamedChatProfile;
use crate::compatible_chat::CompatibleChatProvider;
use crate::{
    AnthropicConfiguration, AnthropicMessagesProvider, CredentialStoring, GeminiConfiguration,
    GeminiProvider, LlmError, LlmEvent, LlmIncompleteReason, LlmProviding, LlmRequest,
    OpenAiConfiguration, OpenAiResponsesProvider, SharedRequestBudget, XaiConfiguration,
    XaiResponsesProvider,
};
use freely_storage::{AiPreferences, ApiAnswerProvider, ApiAnswerSettings};
use std::sync::Arc;
use std::time::Duration;

#[cfg(target_os = "macos")]
pub fn desktop_api_keychain(
    settings: &ApiAnswerSettings,
) -> crate::macos_keychain::KeychainCredentialStore {
    crate::macos_keychain::KeychainCredentialStore::new(
        format!(
            "local.freely.desktop.answer.{}",
            provider_id(settings.provider)
        ),
        settings.credential_id.to_string(),
    )
}

#[cfg(target_os = "macos")]
pub fn desktop_api_credential_store(settings: &ApiAnswerSettings) -> Arc<dyn CredentialStoring> {
    Arc::new(desktop_api_keychain(settings))
}

#[cfg(target_os = "windows")]
pub fn desktop_api_credential_store(settings: &ApiAnswerSettings) -> Arc<dyn CredentialStoring> {
    use crate::windows_credman::WindowsCredentialStore;
    Arc::new(WindowsCredentialStore::new(format!(
        "Freely/Desktop/answer/{}/{}",
        provider_id(settings.provider),
        settings.credential_id
    )))
}

#[cfg(any(target_os = "macos", target_os = "windows", test))]
pub(crate) fn provider_id(provider: ApiAnswerProvider) -> &'static str {
    match provider {
        ApiAnswerProvider::OpenAi => "openai",
        ApiAnswerProvider::Anthropic => "anthropic",
        ApiAnswerProvider::Gemini => "gemini",
        ApiAnswerProvider::Xai => "xai",
        ApiAnswerProvider::DeepSeek => "deepseek",
        ApiAnswerProvider::Mistral => "mistral",
        ApiAnswerProvider::Groq => "groq",
        ApiAnswerProvider::OpenRouter => "openrouter",
    }
}

#[derive(Clone)]
pub struct DesktopApiAnswerConnection {
    provider: ApiAnswerProvider,
    credentials: Arc<dyn CredentialStoring>,
    verified_image_model: Option<String>,
}

impl DesktopApiAnswerConnection {
    pub fn new(provider: ApiAnswerProvider, credentials: Arc<dyn CredentialStoring>) -> Self {
        Self {
            provider,
            credentials,
            verified_image_model: None,
        }
    }

    pub fn for_saved(
        settings: &ApiAnswerSettings,
        credentials: Arc<dyn CredentialStoring>,
    ) -> Self {
        Self {
            provider: settings.provider,
            credentials,
            verified_image_model: settings
                .image_input_verified()
                .then(|| settings.model.clone()),
        }
    }

    /// Catalog requests are read-only. Identifiers are returned as supplied by the provider.
    pub async fn models(&self) -> Result<Vec<String>, LlmError> {
        let budget = Arc::default();
        match self.provider {
            ApiAnswerProvider::OpenAi => Ok(OpenAiResponsesProvider::new(
                self.credentials.clone(),
                OpenAiConfiguration::new(""),
                budget,
            )
            .models()
            .await?),
            ApiAnswerProvider::Anthropic => Ok(AnthropicMessagesProvider::new(
                self.credentials.clone(),
                AnthropicConfiguration::new(""),
                budget,
            )
            .models()
            .await?
            .into_iter()
            .map(|model| model.id)
            .collect()),
            ApiAnswerProvider::Gemini => Ok(GeminiProvider::new(
                self.credentials.clone(),
                GeminiConfiguration::new(""),
                budget,
            )
            .models()
            .await?
            .into_iter()
            .map(|model| model.id)
            .collect()),
            ApiAnswerProvider::Xai => Ok(XaiResponsesProvider::new(
                self.credentials.clone(),
                XaiConfiguration::default(),
                budget,
            )
            .models()
            .await?),
            ApiAnswerProvider::DeepSeek => {
                self.named_chat(NamedChatProfile::DeepSeek, "", budget)
                    .models()
                    .await
            }
            ApiAnswerProvider::Mistral => {
                self.named_chat(NamedChatProfile::Mistral, "", budget)
                    .models()
                    .await
            }
            ApiAnswerProvider::Groq => {
                self.named_chat(NamedChatProfile::Groq, "", budget)
                    .models()
                    .await
            }
            ApiAnswerProvider::OpenRouter => {
                self.named_chat(NamedChatProfile::OpenRouter, "", budget)
                    .models()
                    .await
            }
        }
    }

    pub fn answer_provider(
        &self,
        model: &str,
        budget: Arc<SharedRequestBudget>,
    ) -> Arc<dyn LlmProviding> {
        self.meeting_provider(model, budget, &AiPreferences::default())
    }

    /// Sends a fixed prompt without transcript, user notes or other session contents.
    /// The caller owns the explicit confirmation of the provider's API billing.
    pub async fn verify(&self, model: &str) -> Result<(), LlmError> {
        let sample = AiPreferences {
            normal_output_tokens: 128,
            detailed_output_tokens: 128,
            ..Default::default()
        };
        let provider = self.meeting_provider(model, Arc::default(), &sample);
        verify_text(provider.as_ref(), "api-connection-test").await
    }

    /// Run only after approval for one billable synthetic image on this exact route.
    /// This verifies the model's capability and grants no meeting capture permission.
    pub async fn verify_image_input(&self, model: &str) -> Result<(), LlmError> {
        match self.provider {
            ApiAnswerProvider::OpenAi => {
                OpenAiResponsesProvider::verify_image_input(self.credentials.clone(), model).await
            }
            ApiAnswerProvider::Xai => {
                XaiResponsesProvider::verify_image_at(
                    self.credentials.clone(),
                    model,
                    crate::types::RESPONSES_ENDPOINT,
                    std::array::from_fn(|_| rand::random_range(0..10)),
                )
                .await
            }
            _ => Err(LlmError::AnswerVerificationFailed),
        }
    }

    /// Apply the meeting's approved limits without changing the verified model or route.
    pub fn meeting_provider(
        &self,
        model: &str,
        budget: Arc<SharedRequestBudget>,
        ai: &AiPreferences,
    ) -> Arc<dyn LlmProviding> {
        let limits = crate::OutputTokenLimits::for_api(self.provider).capped_by(ai);
        let named = |profile| -> Arc<dyn LlmProviding> {
            Arc::new(
                self.named_chat(profile, model, budget.clone())
                    .with_output_caps(ai),
            )
        };
        match self.provider {
            ApiAnswerProvider::OpenAi => {
                let mut config = OpenAiConfiguration::new(model);
                config.vision_supported = self.verified_image_model.as_deref() == Some(model);
                config.normal_output_tokens = limits.normal;
                config.detailed_output_tokens = limits.detailed;
                Arc::new(OpenAiResponsesProvider::new(
                    self.credentials.clone(),
                    config,
                    budget,
                ))
            }
            ApiAnswerProvider::Anthropic => {
                let mut config = AnthropicConfiguration::new(model);
                config.normal_output_tokens = limits.normal;
                config.detailed_output_tokens = limits.detailed;
                Arc::new(AnthropicMessagesProvider::new(
                    self.credentials.clone(),
                    config,
                    budget,
                ))
            }
            ApiAnswerProvider::Gemini => {
                let mut config = GeminiConfiguration::new(model);
                config.normal_output_tokens = limits.normal;
                config.detailed_output_tokens = limits.detailed;
                Arc::new(GeminiProvider::new(
                    self.credentials.clone(),
                    config,
                    budget,
                ))
            }
            ApiAnswerProvider::Xai => {
                let config = xai_meeting_configuration(model, ai);
                Arc::new(
                    XaiResponsesProvider::new(self.credentials.clone(), config, budget)
                        .with_image_capability(self.verified_image_model.as_deref() == Some(model)),
                )
            }
            ApiAnswerProvider::DeepSeek => named(NamedChatProfile::DeepSeek),
            ApiAnswerProvider::Mistral => named(NamedChatProfile::Mistral),
            ApiAnswerProvider::Groq => named(NamedChatProfile::Groq),
            ApiAnswerProvider::OpenRouter => named(NamedChatProfile::OpenRouter),
        }
    }

    fn named_chat(
        &self,
        profile: NamedChatProfile,
        model: &str,
        budget: Arc<SharedRequestBudget>,
    ) -> CompatibleChatProvider {
        CompatibleChatProvider::new(profile, self.credentials.clone(), model, budget, None)
    }
}

fn xai_meeting_configuration(model: &str, ai: &AiPreferences) -> XaiConfiguration {
    XaiConfiguration {
        model: model.to_owned(),
        max_retries: 0,
        ..XaiConfiguration::from(ai)
    }
}

pub(crate) async fn verify_text(
    provider: &dyn LlmProviding,
    cache_key: &'static str,
) -> Result<(), LlmError> {
    let proof = tokio::time::timeout(Duration::from_secs(20), async {
        let mut stream = provider
            .stream(LlmRequest::new(
                "Return a one-word response.",
                "Say hello.",
                32,
                cache_key,
            ))
            .await?;
        let mut visible = false;
        while let Some(event) = stream.recv().await {
            match event? {
                LlmEvent::TextDelta(text) => visible |= !text.trim().is_empty(),
                LlmEvent::Completed | LlmEvent::Incomplete(LlmIncompleteReason::OutputLimit)
                    if visible =>
                {
                    return Ok(())
                }
                LlmEvent::Completed | LlmEvent::Incomplete(_) => break,
                _ => {}
            }
        }
        Err(LlmError::AnswerVerificationFailed)
    })
    .await;
    provider.cancel_all().await;
    proof.unwrap_or(Err(LlmError::AnswerVerificationFailed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ResponsesRequest;
    use freely_storage::XaiReasoningEffort;

    #[tokio::test]
    async fn blank_models_are_rejected_before_credential_lookup_or_job_start() {
        for provider in ApiAnswerProvider::ALL {
            let connection = DesktopApiAnswerConnection::new(
                provider,
                Arc::new(crate::InMemoryCredentialStore::default()),
            );
            let adapter = connection.answer_provider(" \u{2003} ", Arc::default());
            let request = LlmRequest::new("fixture", "hello", 10, "fixture");
            let result = adapter.stream(request).await;
            assert!(
                matches!(
                    result,
                    Err(LlmError::OpenAi(crate::OpenAiError::InvalidConfiguration)
                        | LlmError::Xai(crate::XaiError::InvalidConfiguration)
                        | LlmError::Gemini(crate::GeminiError::InvalidConfiguration)
                        | LlmError::Anthropic(crate::AnthropicError::InvalidConfiguration)
                        | LlmError::CompatibleChat {
                            error: crate::CompatibleChatError::InvalidConfiguration,
                            ..
                        })
                ),
                "{provider:?}"
            );
        }
    }

    #[test]
    fn selected_xai_model_keeps_meeting_reasoning_and_output_limits() {
        let ai = AiPreferences {
            model: "previous-model".into(),
            normal_output_tokens: 256,
            detailed_output_tokens: 512,
            reasoning_effort: XaiReasoningEffort::High,
            ..Default::default()
        };
        let config = xai_meeting_configuration("verified-model", &ai);
        for (detailed, expected) in [(false, 256), (true, 512)] {
            let mut input = LlmRequest::new("Answer briefly.", "What is next?", 42, "test");
            input.detailed = detailed;
            let request = ResponsesRequest::build(&input, &config).unwrap();
            assert_eq!(request.model, "verified-model");
            assert_eq!(request.max_output_tokens, expected);
            assert_eq!(request.reasoning.effort, XaiReasoningEffort::High);
        }
        assert_eq!(config.max_retries, 0);
    }
}
