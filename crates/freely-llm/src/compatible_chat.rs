//! Named cloud Chat Completions connections with fixed HTTPS origins.
use crate::chat_completions::{self, ChatError, ChatWire, CompatibleModels, NamedChatProfile};
use crate::credentials::CredentialStoring;
use crate::jobs::RequestJobs;
use crate::responses_http::load_api_key;
use crate::types::{
    LlmError, LlmEventStream, LlmProviding, LlmRequest, SharedRequestBudget, XaiError,
};
use freely_storage::{valid_local_model_id, ApiAnswerProvider};
use reqwest::Method;
use serde::Deserialize;
use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;
use tokio::time::timeout;

#[cfg(test)]
mod tests;

const MAX_MODELS: usize = 2_000;
const MAX_CONTEXT: usize = 32_768;

#[derive(Debug, Clone, PartialEq, Error)]
pub enum CompatibleChatError {
    #[error("The configured API key is missing or unavailable.")]
    MissingCredential,
    #[error("Check the exact API model identifier and request limits.")]
    InvalidConfiguration,
    #[error("This answer connection supports text requests.")]
    UnsupportedImage,
    #[error("The selected text exceeds the model's request budget.")]
    ContextTooLarge,
    #[error("Check authentication for the selected answer API.")]
    Unauthorized { status: u16 },
    #[error("Check the API billing balance or spending limit.")]
    PaymentRequired,
    #[error("The answer API or its request budget reached a rate limit. Try again shortly.")]
    RateLimited,
    #[error("The answer API rejected the request with HTTP status {status}.")]
    Rejected { status: u16 },
    #[error("The connection to the answer API was interrupted.")]
    Network,
    #[error("The answer API did not respond within the time limit.")]
    TimedOut,
    #[error("The answer API returned an invalid model catalogue.")]
    MalformedCatalogue,
    #[error("The answer API returned a malformed answer stream.")]
    MalformedStream,
    #[error("The answer API ended the stream before completion.")]
    Interrupted,
    #[error("The answer exceeded Freely's output limit.")]
    OutputTooLarge,
    #[error("Freely rejected a response containing the API credential.")]
    ProtectedResponse,
}

fn map_chat_error(profile: NamedChatProfile, error: ChatError) -> LlmError {
    let failure = match error {
        ChatError::Job(error) => return map_job_error(profile, error),
        ChatError::InvalidConfiguration => CompatibleChatError::InvalidConfiguration,
        ChatError::UnsupportedImage => CompatibleChatError::UnsupportedImage,
        ChatError::ContextTooLarge => CompatibleChatError::ContextTooLarge,
        ChatError::TimedOut => CompatibleChatError::TimedOut,
        ChatError::Network => CompatibleChatError::Network,
        ChatError::HttpStatus(status @ (401 | 403)) => CompatibleChatError::Unauthorized { status },
        ChatError::HttpStatus(402) => CompatibleChatError::PaymentRequired,
        ChatError::HttpStatus(429) => CompatibleChatError::RateLimited,
        ChatError::HttpStatus(status) => CompatibleChatError::Rejected { status },
        ChatError::MalformedResponse => CompatibleChatError::MalformedCatalogue,
        ChatError::MalformedStream => CompatibleChatError::MalformedStream,
        ChatError::Interrupted => CompatibleChatError::Interrupted,
        ChatError::OutputTooLarge => CompatibleChatError::OutputTooLarge,
        ChatError::ReflectedCredential => CompatibleChatError::ProtectedResponse,
    };
    profile.failure(failure)
}

fn map_job_error(profile: NamedChatProfile, error: LlmError) -> LlmError {
    match error {
        LlmError::Xai(XaiError::LocalRateLimited | XaiError::RateLimited { .. }) => {
            profile.failure(CompatibleChatError::RateLimited)
        }
        LlmError::Xai(XaiError::OutputBufferOverflow) => {
            profile.failure(CompatibleChatError::OutputTooLarge)
        }
        other => other,
    }
}

impl NamedChatProfile {
    fn failure(self, error: CompatibleChatError) -> LlmError {
        let provider = match self {
            Self::DeepSeek => ApiAnswerProvider::DeepSeek,
            Self::Mistral => ApiAnswerProvider::Mistral,
            Self::Groq => ApiAnswerProvider::Groq,
            Self::OpenRouter => ApiAnswerProvider::OpenRouter,
        };
        LlmError::CompatibleChat { provider, error }
    }

    fn origin(self) -> &'static str {
        match self {
            Self::DeepSeek => "https://api.deepseek.com",
            Self::Mistral => "https://api.mistral.ai",
            Self::Groq => "https://api.groq.com",
            Self::OpenRouter => "https://openrouter.ai",
        }
    }

    fn chat_path(self) -> &'static str {
        match self {
            Self::DeepSeek => "/chat/completions",
            Self::Mistral => "/v1/chat/completions",
            Self::Groq => "/openai/v1/chat/completions",
            Self::OpenRouter => "/api/v1/chat/completions",
        }
    }

    fn models_path(self) -> &'static str {
        match self {
            Self::DeepSeek => "/models",
            Self::Mistral => "/v1/models",
            Self::Groq => "/openai/v1/models",
            Self::OpenRouter => "/api/v1/models/user",
        }
    }
}

#[derive(Clone)]
struct Connection {
    profile: NamedChatProfile,
    client: Result<reqwest::Client, CompatibleChatError>,
    credentials: Arc<dyn CredentialStoring>,
    #[cfg(test)]
    fixture_origin: Option<String>,
}

impl Connection {
    fn url(&self, path: &str) -> String {
        #[cfg(test)]
        if let Some(origin) = &self.fixture_origin {
            return format!("{origin}{path}");
        }
        format!("{}{path}", self.profile.origin())
    }

    fn request(
        &self,
        method: Method,
        path: &str,
        key: &str,
        accept: &'static str,
    ) -> Result<reqwest::RequestBuilder, LlmError> {
        let client = self
            .client
            .as_ref()
            .map_err(|error| self.profile.failure(error.clone()))?;
        Ok(client
            .request(method, self.url(path))
            .bearer_auth(key)
            .header(reqwest::header::ACCEPT, accept)
            .header(reqwest::header::CACHE_CONTROL, "no-store"))
    }

    async fn credential(&self) -> Result<String, LlmError> {
        load_api_key(self.credentials.clone())
            .await
            .map_err(|_| self.profile.failure(CompatibleChatError::MissingCredential))
    }
}

pub(crate) struct CompatibleChatProvider {
    connection: Connection,
    model: String,
    budget: Arc<SharedRequestBudget>,
    output_override: Option<usize>,
    jobs: RequestJobs,
}

impl CompatibleChatProvider {
    pub(crate) fn new(
        profile: NamedChatProfile,
        credentials: Arc<dyn CredentialStoring>,
        model: &str,
        budget: Arc<SharedRequestBudget>,
        output_override: Option<usize>,
    ) -> Self {
        let client = reqwest::Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(5))
            .pool_max_idle_per_host(2)
            .build()
            .map_err(|_| CompatibleChatError::Network);
        Self {
            connection: Connection {
                profile,
                client,
                credentials,
                #[cfg(test)]
                fixture_origin: None,
            },
            model: model.to_owned(),
            budget,
            output_override,
            jobs: RequestJobs::default(),
        }
    }

    #[cfg(test)]
    fn with_fixture_origin(mut self, origin: &str) -> Self {
        let parsed = url::Url::parse(origin).expect("fixture URL");
        assert!(
            parsed.scheme() == "http"
                && parsed.path() == "/"
                && parsed.query().is_none()
                && parsed.fragment().is_none()
                && parsed.username().is_empty()
                && parsed.password().is_none()
                && matches!(parsed.host(), Some(url::Host::Ipv4(ip)) if ip.is_loopback())
        );
        self.connection.fixture_origin = Some(origin.trim_end_matches('/').to_string());
        self.connection.client = Ok(reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .expect("fixture client"));
        self
    }

    pub(crate) async fn models(&self) -> Result<Vec<String>, LlmError> {
        let profile = self.connection.profile;
        let key = self.connection.credential().await?;
        let request = self.connection.request(
            Method::GET,
            self.connection.profile.models_path(),
            &key,
            "application/json",
        )?;
        let catalogue: CompatibleModels<ProfileModel> = chat_completions::bounded_json(request)
            .await
            .map_err(|error| map_chat_error(profile, error))?;
        if catalogue.data.len() > MAX_MODELS {
            return Err(profile.failure(CompatibleChatError::MalformedCatalogue));
        }
        let mut seen = HashSet::with_capacity(catalogue.data.len());
        for model in &catalogue.data {
            if model.id.contains(key.as_str()) {
                return Err(profile.failure(CompatibleChatError::ProtectedResponse));
            }
            if model.id.trim().is_empty()
                || !valid_local_model_id(&model.id)
                || !seen.insert(model.id.as_str())
            {
                return Err(profile.failure(CompatibleChatError::MalformedCatalogue));
            }
        }
        drop(seen);
        Ok(catalogue
            .data
            .into_iter()
            .filter(|model| match self.connection.profile {
                NamedChatProfile::Groq => model.active != Some(false),
                NamedChatProfile::Mistral => {
                    model
                        .capabilities
                        .as_ref()
                        .and_then(|caps| caps.get("completion_chat"))
                        .and_then(serde_json::Value::as_bool)
                        != Some(false)
                }
                _ => true,
            })
            .map(|model| model.id)
            .collect())
    }

    fn start(&self, request: LlmRequest) -> Result<LlmEventStream, LlmError> {
        let profile = self.connection.profile;
        if self.model.trim().is_empty() {
            return Err(profile.failure(CompatibleChatError::InvalidConfiguration));
        }
        let epoch = self
            .jobs
            .admission_epoch()
            .map_err(|error| map_job_error(profile, error))?;
        let wire = ChatWire::Named(profile);
        let output_limit =
            self.output_override
                .unwrap_or(if request.detailed { 1_024 } else { 256 });
        let body = chat_completions::encode(wire, &self.model, &request, output_limit, MAX_CONTEXT)
            .map_err(|error| map_chat_error(profile, error))?;
        let deadline = Duration::from_secs(if request.detailed { 120 } else { 60 });
        let connection = self.connection.clone();
        let budget = self.budget.clone();
        self.jobs.spawn(epoch, move |output| async move {
            tokio::select! {
                biased;
                _ = output.cancelled() => Err(LlmError::Cancelled),
                outcome = timeout(deadline, async {
                    let key = connection.credential().await?;
                    output.check_cancelled()?;
                    budget.acquire().map_err(LlmError::from).map_err(|error| map_job_error(profile, error))?;
                    let http = connection.request(
                        Method::POST, connection.profile.chat_path(), &key, "text/event-stream",
                    )?
                    .header(reqwest::header::CONTENT_TYPE, "application/json")
                    .body(body);
                    chat_completions::receive(wire, http, &output, Some(&key))
                        .await
                        .map_err(|error| map_chat_error(profile, error))
                }) => outcome.map_err(|_| profile.failure(CompatibleChatError::TimedOut))?,
            }
        }).map_err(|error| map_job_error(profile, error))
    }
}

impl LlmProviding for CompatibleChatProvider {
    fn stream(
        &self,
        request: LlmRequest,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        Box::pin(async move { self.start(request) })
    }

    fn cancel_all(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(self.jobs.cancel_all())
    }
}

#[derive(Deserialize)]
struct ProfileModel {
    id: String,
    active: Option<bool>,
    capabilities: Option<serde_json::Value>,
}
