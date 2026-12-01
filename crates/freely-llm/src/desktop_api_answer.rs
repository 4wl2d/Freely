use crate::chat_completions::NamedChatProfile;
use crate::compatible_chat::CompatibleChatProvider;
use crate::{
    AnthropicConfiguration, AnthropicMessagesProvider, CredentialStoring, GeminiConfiguration,
    GeminiProvider, LlmError, LlmEvent, LlmIncompleteReason, LlmProviding, LlmRequest,
    OpenAiConfiguration, OpenAiResponsesProvider, SharedRequestBudget, XaiConfiguration,
    XaiResponsesProvider,
};
use freely_storage::{ApiAnswerProvider, ApiAnswerSettings};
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
                self.named_chat(NamedChatProfile::DeepSeek, "", budget, None)
                    .models()
                    .await
            }
            ApiAnswerProvider::Mistral => {
                self.named_chat(NamedChatProfile::Mistral, "", budget, None)
                    .models()
                    .await
            }
            ApiAnswerProvider::Groq => {
                self.named_chat(NamedChatProfile::Groq, "", budget, None)
                    .models()
                    .await
            }
            ApiAnswerProvider::OpenRouter => {
                self.named_chat(NamedChatProfile::OpenRouter, "", budget, None)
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
        self.create_provider(model, budget, None)
    }

    /// Sends a fixed prompt without transcript, user notes or other session contents.
    /// The caller owns the explicit confirmation of the provider's API billing.
    pub async fn verify(&self, model: &str) -> Result<(), LlmError> {
        let provider = self.create_provider(model, Arc::default(), Some(128));
        verify_text(provider.as_ref(), "api-connection-test").await
    }

    fn create_provider(
        &self,
        model: &str,
        budget: Arc<SharedRequestBudget>,
        sample_limit: Option<usize>,
    ) -> Arc<dyn LlmProviding> {
        match self.provider {
            ApiAnswerProvider::OpenAi => {
                let mut config = OpenAiConfiguration::new(model);
                config.vision_supported = self.verified_image_model.as_deref() == Some(model);
                if let Some(limit) = sample_limit {
                    config.normal_output_tokens = limit;
                    config.detailed_output_tokens = limit;
                }
                Arc::new(OpenAiResponsesProvider::new(
                    self.credentials.clone(),
                    config,
                    budget,
                ))
            }
            ApiAnswerProvider::Anthropic => {
                let mut config = AnthropicConfiguration::new(model);
                if let Some(limit) = sample_limit {
                    config.normal_output_tokens = limit;
                    config.detailed_output_tokens = limit;
                }
                Arc::new(AnthropicMessagesProvider::new(
                    self.credentials.clone(),
                    config,
                    budget,
                ))
            }
            ApiAnswerProvider::Gemini => {
                let mut config = GeminiConfiguration::new(model);
                if let Some(limit) = sample_limit {
                    config.normal_output_tokens = limit;
                    config.detailed_output_tokens = limit;
                }
                Arc::new(GeminiProvider::new(
                    self.credentials.clone(),
                    config,
                    budget,
                ))
            }
            ApiAnswerProvider::Xai => {
                let mut config = XaiConfiguration {
                    model: model.to_owned(),
                    max_retries: 0,
                    ..XaiConfiguration::default()
                };
                if let Some(limit) = sample_limit {
                    config.normal_output_tokens = limit;
                    config.detailed_output_tokens = limit;
                }
                Arc::new(XaiResponsesProvider::new(
                    self.credentials.clone(),
                    config,
                    budget,
                ))
            }
            ApiAnswerProvider::DeepSeek => {
                Arc::new(self.named_chat(NamedChatProfile::DeepSeek, model, budget, sample_limit))
            }
            ApiAnswerProvider::Mistral => {
                Arc::new(self.named_chat(NamedChatProfile::Mistral, model, budget, sample_limit))
            }
            ApiAnswerProvider::Groq => {
                Arc::new(self.named_chat(NamedChatProfile::Groq, model, budget, sample_limit))
            }
            ApiAnswerProvider::OpenRouter => {
                Arc::new(self.named_chat(NamedChatProfile::OpenRouter, model, budget, sample_limit))
            }
        }
    }

    fn named_chat(
        &self,
        profile: NamedChatProfile,
        model: &str,
        budget: Arc<SharedRequestBudget>,
        sample_limit: Option<usize>,
    ) -> CompatibleChatProvider {
        CompatibleChatProvider::new(
            profile,
            self.credentials.clone(),
            model,
            budget,
            sample_limit,
        )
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
