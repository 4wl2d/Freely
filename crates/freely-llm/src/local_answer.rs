use crate::chat_completions::{self, ChatError, ChatWire, CompatibleModels};
use crate::credentials::{load_api_key, CredentialStoring, SecretString};
use crate::jobs::{RequestJobs, RequestOutput};
use crate::types::{
    LlmError, LlmEvent, LlmEventStream, LlmIncompleteReason, LlmProviding, LlmRequest,
    SharedRequestBudget, XaiError,
};
pub use freely_storage::LocalAnswerProfile;
use freely_storage::{local_answer_origin, valid_model_id};
use reqwest::Method;
use serde::{de::DeserializeOwned, Deserialize};
use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;
use url::Url;

const CHAT: &str = "/v1/chat/completions";
const MAX_MODELS: usize = 2_000;
const OLLAMA_COLD_START_WINDOW: Duration = Duration::from_secs(30);

#[derive(Clone, Debug)]
pub struct LocalAnswerConfiguration {
    pub model: String,
    pub normal_output_tokens: usize,
    pub detailed_output_tokens: usize,
    /// Application budget for this connection. Set it to the server's active context size when known.
    pub context_limit: usize,
}

impl LocalAnswerConfiguration {
    fn token_budget(&self) -> crate::limits::TokenBudget {
        crate::limits::TokenBudget::new(
            self.context_limit,
            self.normal_output_tokens,
            self.detailed_output_tokens,
        )
    }

    pub fn new(model: impl Into<String>) -> Self {
        let limits = crate::OutputTokenLimits::local();
        Self {
            model: model.into(),
            normal_output_tokens: limits.normal,
            detailed_output_tokens: limits.detailed,
            context_limit: 8_192,
        }
    }

    pub fn with_output_caps(mut self, ai: &freely_storage::AiPreferences) -> Self {
        let limits = crate::OutputTokenLimits::local().capped_by(ai);
        self.normal_output_tokens = self.normal_output_tokens.min(limits.normal);
        self.detailed_output_tokens = self.detailed_output_tokens.min(limits.detailed);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Error)]
pub enum LocalAnswerError {
    #[error("Enter a local HTTP server address on 127.0.0.1, ::1 or localhost.")]
    InvalidEndpoint,
    #[error("The configured local server key is missing or unavailable.")]
    MissingCredential,
    #[error("Check the exact local model identifier and request limits.")]
    InvalidConfiguration,
    #[error("The local server has no confirmed image support for this connection.")]
    UnsupportedImage,
    #[error("The selected text exceeds the local model's request budget.")]
    ContextTooLarge,
    #[error("Disable cloud features in Ollama before using it for local answers.")]
    CloudEnabled,
    #[error("Freely could not confirm Ollama's cloud settings. Use an Ollama version that reports cloud status.")]
    CloudStatusUnavailable,
    #[error("Check authentication for the local server.")]
    Unauthorized { status: u16 },
    #[error("The local server rejected the request with HTTP status {status}.")]
    Rejected { status: u16 },
    #[error("The configured requests-per-minute limit has been reached. Try again shortly.")]
    RateLimited,
    #[error("The connection to the local server was interrupted.")]
    Network,
    #[error("The local server did not respond within the time limit.")]
    TimedOut,
    #[error("The local server returned an invalid catalog or settings response.")]
    MalformedResponse,
    #[error("The local server returned a malformed answer stream.")]
    MalformedStream,
    #[error("The local server closed the answer stream before completing it.")]
    Interrupted,
    #[error("The local answer exceeded the app's output limit.")]
    OutputTooLarge,
    #[error("The selected model did not return any visible text in the connection test.")]
    NoAnswer,
}

impl LocalAnswerError {
    fn from_request_error(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            Self::TimedOut
        } else {
            Self::Network
        }
    }

    fn from_chat_error(error: ChatError) -> Self {
        match error {
            ChatError::InvalidConfiguration => Self::InvalidConfiguration,
            ChatError::UnsupportedImage => Self::UnsupportedImage,
            ChatError::ContextTooLarge => Self::ContextTooLarge,
            ChatError::TimedOut => Self::TimedOut,
            ChatError::Network => Self::Network,
            ChatError::HttpStatus(status @ (401 | 403)) => Self::Unauthorized { status },
            ChatError::HttpStatus(429) => Self::RateLimited,
            ChatError::HttpStatus(status) => Self::Rejected { status },
            ChatError::MalformedResponse => Self::MalformedResponse,
            ChatError::MalformedStream
            | ChatError::ReflectedCredential
            | ChatError::UnexpectedModel
            | ChatError::Job(_) => Self::MalformedStream,
            ChatError::Interrupted => Self::Interrupted,
            ChatError::OutputTooLarge => Self::OutputTooLarge,
        }
    }

    fn from_job_error(error: LlmError) -> LlmError {
        match error {
            LlmError::Xai(XaiError::LocalRateLimited | XaiError::RateLimited { .. }) => {
                Self::RateLimited.into()
            }
            LlmError::Xai(XaiError::OutputBufferOverflow) => Self::OutputTooLarge.into(),
            other => other,
        }
    }
}

/// A profile with a fixed loopback origin and an optional credential scoped to that origin.
/// Execution beyond the connection depends on the server, including LM Studio's LM Link.
#[derive(Clone)]
pub struct LocalAnswerConnection {
    profile: LocalAnswerProfile,
    origin: Url,
    client: reqwest::Client,
    credentials: Option<Arc<dyn CredentialStoring>>,
}

impl LocalAnswerConnection {
    pub fn new(
        profile: LocalAnswerProfile,
        endpoint: &str,
        credentials: Option<Arc<dyn CredentialStoring>>,
    ) -> Result<Self, LocalAnswerError> {
        let origin = local_answer_origin(endpoint).ok_or(LocalAnswerError::InvalidEndpoint)?;
        let client =
            crate::http::direct_client(false).map_err(LocalAnswerError::from_request_error)?;
        Ok(Self {
            profile,
            origin,
            client,
            credentials,
        })
    }

    pub fn provider(
        &self,
        configuration: LocalAnswerConfiguration,
        budget: Arc<SharedRequestBudget>,
    ) -> LocalAnswerProvider {
        LocalAnswerProvider {
            connection: self.clone(),
            configuration,
            budget,
            jobs: RequestJobs::default(),
        }
    }

    pub async fn models(&self) -> Result<Vec<String>, LocalAnswerError> {
        let credential = self.credential().await?;
        let credential = credential.as_deref().map(String::as_str);
        let ids: Vec<String> = match self.profile {
            LocalAnswerProfile::Ollama => {
                let tags: OllamaTags = self.get_json("/api/tags", credential).await?;
                if tags.models.len() > MAX_MODELS {
                    return Err(LocalAnswerError::MalformedResponse);
                }
                tags.models
                    .into_iter()
                    .filter(|item| {
                        item.remote_host.as_deref().is_none_or(str::is_empty)
                            && item.remote_model.as_deref().is_none_or(str::is_empty)
                            && !cloud_model_name(&item.model)
                    })
                    .map(|item| item.model)
                    .collect()
            }
            LocalAnswerProfile::LmStudio | LocalAnswerProfile::LlamaServer => {
                let catalog: CompatibleModels = self.get_json("/v1/models", credential).await?;
                catalog.data.into_iter().map(|entry| entry.id).collect()
            }
        };
        let mut seen = HashSet::with_capacity(ids.len().min(MAX_MODELS));
        if ids.len() > MAX_MODELS
            || ids.iter().any(|id| {
                !valid_model_id(id)
                    || credential.is_some_and(|key| id.contains(key))
                    || !seen.insert(id)
            })
        {
            return Err(LocalAnswerError::MalformedResponse);
        }
        Ok(ids)
    }

    async fn credential(&self) -> Result<Option<SecretString>, LocalAnswerError> {
        let Some(store) = self.credentials.clone() else {
            return Ok(None);
        };
        load_api_key(store)
            .await
            .map(Some)
            .map_err(|_| LocalAnswerError::MissingCredential)
    }

    async fn require_offline_ollama(
        &self,
        credential: Option<&str>,
    ) -> Result<(), LocalAnswerError> {
        if self.profile == LocalAnswerProfile::Ollama {
            let status: OllamaStatus =
                self.get_json("/api/status", credential)
                    .await
                    .map_err(|error| match error {
                        LocalAnswerError::Rejected { status: 404 }
                        | LocalAnswerError::MalformedResponse => {
                            LocalAnswerError::CloudStatusUnavailable
                        }
                        error => error,
                    })?;
            if !status.cloud.disabled {
                return Err(LocalAnswerError::CloudEnabled);
            }
        }
        Ok(())
    }

    fn request(
        &self,
        method: Method,
        path: &str,
        credential: Option<&str>,
        accept: &'static str,
    ) -> reqwest::RequestBuilder {
        let mut url = self.origin.clone();
        url.set_path(path);
        let request = self
            .client
            .request(method, url)
            .header(reqwest::header::ACCEPT, accept)
            .header(reqwest::header::CACHE_CONTROL, "no-store");
        match credential {
            Some(key) => request.bearer_auth(key),
            None => request,
        }
    }

    async fn get_json<T: DeserializeOwned>(
        &self,
        path: &str,
        credential: Option<&str>,
    ) -> Result<T, LocalAnswerError> {
        chat_completions::bounded_json(self.request(
            Method::GET,
            path,
            credential,
            "application/json",
        ))
        .await
        .map_err(LocalAnswerError::from_chat_error)
    }
}

pub struct LocalAnswerProvider {
    connection: LocalAnswerConnection,
    configuration: LocalAnswerConfiguration,
    budget: Arc<SharedRequestBudget>,
    jobs: RequestJobs,
}

impl LocalAnswerProvider {
    /// Sends only a fixed test prompt. The test checks visible text and stream termination.
    pub async fn verify(&self) -> Result<(), LlmError> {
        let request = LlmRequest::new(
            "Return a one-word response.",
            "Say hello.",
            32,
            "local-connection-test",
        );
        let mut stream = self.start(request, Some(128))?;
        let mut visible_text = false;
        while let Some(event) = stream.recv().await {
            match event? {
                LlmEvent::TextDelta(text) => visible_text |= !text.trim().is_empty(),
                LlmEvent::Completed | LlmEvent::Incomplete(LlmIncompleteReason::OutputLimit)
                    if visible_text =>
                {
                    return Ok(())
                }
                LlmEvent::Completed | LlmEvent::Incomplete(_) => {
                    return Err(LocalAnswerError::NoAnswer.into())
                }
                _ => {}
            }
        }
        Err(LocalAnswerError::Interrupted.into())
    }

    fn start(
        &self,
        request: LlmRequest,
        output_override: Option<usize>,
    ) -> Result<LlmEventStream, LlmError> {
        let epoch = self
            .jobs
            .admission_epoch()
            .map_err(LocalAnswerError::from_job_error)?;
        if request.image.is_some() {
            return Err(LocalAnswerError::UnsupportedImage.into());
        }
        let config = &self.configuration;
        let tokens = config.token_budget();
        if !tokens.valid_output(1) {
            return Err(LocalAnswerError::InvalidConfiguration.into());
        }
        let output_limit = output_override.unwrap_or(tokens.output(request.detailed));
        let body = chat_completions::encode(
            ChatWire::Loopback,
            &config.model,
            &request,
            output_limit,
            config.context_limit,
        )
        .map_err(LocalAnswerError::from_chat_error)?;
        if self.connection.profile == LocalAnswerProfile::Ollama
            && cloud_model_name(&self.configuration.model)
        {
            return Err(LocalAnswerError::CloudEnabled.into());
        }
        let detailed = request.detailed;
        let connection = self.connection.clone();
        let budget = self.budget.clone();
        self.jobs
            .spawn(epoch, move |output| async move {
                let request = generate(connection, body, budget, &output);
                output
                    .run_http(detailed, LocalAnswerError::TimedOut.into(), request)
                    .await
            })
            .map_err(LocalAnswerError::from_job_error)
    }
}

impl LlmProviding for LocalAnswerProvider {
    fn input_token_limit(&self, detailed: bool) -> usize {
        self.configuration.token_budget().input(detailed, 0)
    }

    fn stream(
        &self,
        request: LlmRequest,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        Box::pin(async move { self.start(request, None) })
    }

    fn cancel_all(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(self.jobs.cancel_all())
    }
}

async fn generate(
    connection: LocalAnswerConnection,
    body: Vec<u8>,
    budget: Arc<SharedRequestBudget>,
    output: &RequestOutput,
) -> Result<(), LlmError> {
    let credential = connection.credential().await?;
    let credential = credential.as_deref().map(String::as_str);
    connection.require_offline_ollama(credential).await?;
    output.check_cancelled()?;
    budget
        .acquire()
        .map_err(LlmError::from)
        .map_err(LocalAnswerError::from_job_error)?;
    let http = connection
        .request(Method::POST, CHAT, credential, "text/event-stream")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body);
    let cold_start_window =
        (connection.profile == LocalAnswerProfile::Ollama).then_some(OLLAMA_COLD_START_WINDOW);
    chat_completions::receive(
        ChatWire::Loopback,
        http,
        output,
        credential,
        None,
        cold_start_window,
    )
    .await
    .map_err(|error| match error {
        ChatError::Job(error) => LocalAnswerError::from_job_error(error),
        other => LocalAnswerError::from_chat_error(other).into(),
    })
}

fn cloud_model_name(value: &str) -> bool {
    value
        .rsplit_once(':')
        .is_some_and(|(_, tag)| tag == "cloud" || tag.ends_with("-cloud"))
}

#[derive(Deserialize)]
struct OllamaTags {
    models: Vec<OllamaTag>,
}

#[derive(Deserialize)]
struct OllamaTag {
    model: String,
    remote_host: Option<String>,
    remote_model: Option<String>,
}

#[derive(Deserialize)]
struct OllamaStatus {
    cloud: OllamaCloudStatus,
}

#[derive(Deserialize)]
struct OllamaCloudStatus {
    disabled: bool,
}
