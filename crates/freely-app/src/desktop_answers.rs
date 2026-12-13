use crate::ProviderFactory;
use freely_llm::{
    DesktopApiAnswerConnection, LlmError, LlmEventStream, LlmProviding, LlmRequest,
    LocalAnswerConfiguration, LocalAnswerConnection,
};
use freely_storage::LocalAnswerSettings;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// Freeze the selected connection for a meeting. Connection failures stay on this route.
pub fn desktop_answer_factory(
    local: Option<LocalAnswerSettings>,
    api: Option<(DesktopApiAnswerConnection, String)>,
) -> ProviderFactory {
    match (local, api) {
        (Some(settings), None) => {
            let connection = LocalAnswerConnection::new(settings.profile, &settings.endpoint, None);
            let config = LocalAnswerConfiguration::new(settings.model);
            Arc::new(move |ai, budget, _| match &connection {
                Ok(connection) => {
                    let mut limits = config.clone();
                    limits.normal_output_tokens =
                        limits.normal_output_tokens.min(ai.normal_output_tokens);
                    limits.detailed_output_tokens =
                        limits.detailed_output_tokens.min(ai.detailed_output_tokens);
                    Arc::new(connection.provider(limits, budget))
                }
                Err(error) => Arc::new(UnavailableAnswer(error.clone().into())),
            })
        }
        (None, Some((connection, model))) => {
            Arc::new(move |ai, budget, _| connection.meeting_provider(&model, budget, ai))
        }
        _ => Arc::new(|_, _, _| Arc::new(UnavailableAnswer(LlmError::NoAnswerConnection))),
    }
}

struct UnavailableAnswer(LlmError);

impl LlmProviding for UnavailableAnswer {
    fn stream(
        &self,
        _: LlmRequest,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        Box::pin(async { Err(self.0.clone()) })
    }

    fn cancel_all(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async {})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_llm::{InMemoryCredentialStore, OpenAiError, SharedRequestBudget};
    use freely_storage::{AiPreferences, ApiAnswerProvider, LocalAnswerProfile};

    #[tokio::test]
    async fn desktop_api_route_with_missing_key_never_falls_back_to_another_connection() {
        let api = DesktopApiAnswerConnection::new(
            ApiAnswerProvider::OpenAi,
            Arc::new(InMemoryCredentialStore::default()),
        );
        let request = || LlmRequest::new("Return a short answer.", "Sample question", 32, "test");
        let only_api = desktop_answer_factory(None, Some((api.clone(), "test-model".into())));
        let chosen = only_api(
            &AiPreferences::default(),
            Arc::<SharedRequestBudget>::default(),
            false,
        );
        assert!(matches!(
            chosen.stream(request()).await,
            Err(LlmError::OpenAi(OpenAiError::MissingCredential))
        ));

        let conflicting = desktop_answer_factory(
            Some(LocalAnswerSettings {
                profile: LocalAnswerProfile::Ollama,
                endpoint: "http://127.0.0.1:11434".into(),
                model: "test-local".into(),
            }),
            Some((api, "test-model".into())),
        );
        let chosen = conflicting(&AiPreferences::default(), Arc::default(), false);
        assert!(matches!(
            chosen.stream(request()).await,
            Err(LlmError::NoAnswerConnection)
        ));
    }
}
