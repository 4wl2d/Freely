mod stream;

use crate::credentials::CredentialStoring;
use crate::jobs::{RequestJobs, RequestOutput};
use crate::responses_http::load_api_key;
use crate::types::{
    LlmError, LlmEvent, LlmEventStream, LlmIncompleteReason, LlmProviding, LlmRequest,
    SharedRequestBudget, XaiError,
};
use reqwest::{Method, Response, StatusCode};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;
use tokio::time::timeout;
use url::{Host, Url};

const CHAT: &str = "/v1/chat/completions";
const MAX_METADATA_BYTES: usize = 1_024 * 1_024;
const MAX_MODELS: usize = 2_000;
const MAX_TEXT_BYTES: usize = 128 * 1_024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalAnswerProfile {
    Ollama,
    LmStudio,
    LlamaServer,
}

impl LocalAnswerProfile {
    pub const fn default_endpoint(self) -> &'static str {
        match self {
            Self::Ollama => "http://127.0.0.1:11434",
            Self::LmStudio => "http://127.0.0.1:1234",
            Self::LlamaServer => "http://127.0.0.1:9931",
        }
    }
}

#[derive(Clone, Debug)]
pub struct LocalAnswerConfiguration {
    pub model: String,
    pub normal_output_tokens: usize,
    pub detailed_output_tokens: usize,
    /// Application budget for this connection. Set it to the server's active context size when known.
    pub context_limit: usize,
}

impl LocalAnswerConfiguration {
    pub fn new(model: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            normal_output_tokens: 256,
            detailed_output_tokens: 1_024,
            context_limit: 8_192,
        }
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
        let origin = local_origin(endpoint)?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(5))
            .pool_max_idle_per_host(2)
            .build()
            .map_err(LocalAnswerError::from_request_error)?;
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
        let ids: Vec<String> = match self.profile {
            LocalAnswerProfile::Ollama => {
                let tags: OllamaTags = self.get_json("/api/tags", credential.as_deref()).await?;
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
                let catalog: CompatibleModels =
                    self.get_json("/v1/models", credential.as_deref()).await?;
                catalog.data.into_iter().map(|entry| entry.id).collect()
            }
        };
        let mut seen = HashSet::with_capacity(ids.len().min(MAX_MODELS));
        if ids.len() > MAX_MODELS || ids.iter().any(|id| !valid_model_id(id) || !seen.insert(id)) {
            return Err(LocalAnswerError::MalformedResponse);
        }
        Ok(ids)
    }

    async fn credential(&self) -> Result<Option<String>, LocalAnswerError> {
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
        timeout(Duration::from_secs(10), async {
            let mut response = self
                .request(Method::GET, path, credential, "application/json")
                .send()
                .await
                .map_err(LocalAnswerError::from_request_error)?;
            check_status(&response)?;
            if !has_content_type(&response, "application/json") {
                return Err(LocalAnswerError::MalformedResponse);
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(LocalAnswerError::from_request_error)?
            {
                if chunk.len() > MAX_METADATA_BYTES - bytes.len() {
                    return Err(LocalAnswerError::MalformedResponse);
                }
                bytes.extend_from_slice(&chunk);
            }
            serde_json::from_slice(&bytes).map_err(|_| LocalAnswerError::MalformedResponse)
        })
        .await
        .map_err(|_| LocalAnswerError::TimedOut)?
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
        let body = ChatRequest::build(&self.configuration, &request, output_override)?;
        if self.connection.profile == LocalAnswerProfile::Ollama
            && cloud_model_name(&self.configuration.model)
        {
            return Err(LocalAnswerError::CloudEnabled.into());
        }
        let deadline = Duration::from_secs(if request.detailed { 120 } else { 60 });
        let connection = self.connection.clone();
        let budget = self.budget.clone();
        self.jobs
            .spawn(epoch, move |output| async move {
                tokio::select! {
                    biased;
                    _ = output.cancelled() => Err(LlmError::Cancelled),
                    outcome = timeout(deadline, generate(connection, body, budget, &output)) =>
                        outcome.map_err(|_| LocalAnswerError::TimedOut)?,
                }
            })
            .map_err(LocalAnswerError::from_job_error)
    }
}

impl LlmProviding for LocalAnswerProvider {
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
    connection
        .require_offline_ollama(credential.as_deref())
        .await?;
    output.check_cancelled()?;
    budget
        .acquire()
        .map_err(LlmError::from)
        .map_err(LocalAnswerError::from_job_error)?;
    let http = connection
        .request(
            Method::POST,
            CHAT,
            credential.as_deref(),
            "text/event-stream",
        )
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body);
    stream::receive(http, output).await
}

fn local_origin(endpoint: &str) -> Result<Url, LocalAnswerError> {
    let mut origin = Url::parse(endpoint).map_err(|_| LocalAnswerError::InvalidEndpoint)?;
    if origin.scheme() != "http"
        || !origin.username().is_empty()
        || origin.password().is_some()
        || origin.query().is_some()
        || origin.fragment().is_some()
        || !matches!(origin.path(), "/" | "/v1" | "/v1/")
        || endpoint.contains(['@', '\\'])
    {
        return Err(LocalAnswerError::InvalidEndpoint);
    }
    match origin.host() {
        Some(Host::Ipv4(ip)) if ip.is_loopback() => {}
        Some(Host::Ipv6(ip)) if ip.is_loopback() => {}
        Some(Host::Domain("localhost")) => {
            origin
                .set_host(Some("127.0.0.1"))
                .map_err(|_| LocalAnswerError::InvalidEndpoint)?;
        }
        _ => return Err(LocalAnswerError::InvalidEndpoint),
    }
    origin.set_path("/");
    Ok(origin)
}

fn check_status(response: &Response) -> Result<(), LocalAnswerError> {
    let status = response.status();
    match status {
        StatusCode::OK => Ok(()),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(LocalAnswerError::Unauthorized {
            status: status.as_u16(),
        }),
        StatusCode::TOO_MANY_REQUESTS => Err(LocalAnswerError::RateLimited),
        _ => Err(LocalAnswerError::Rejected {
            status: status.as_u16(),
        }),
    }
}

fn has_content_type(response: &Response, expected: &str) -> bool {
    response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|header| header.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case(expected))
}

fn valid_model_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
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

#[derive(Deserialize)]
struct CompatibleModels {
    data: Vec<CompatibleModel>,
}

#[derive(Deserialize)]
struct CompatibleModel {
    id: String,
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: [ChatMessage<'a>; 2],
    max_tokens: usize,
    stream: bool,
}

#[derive(Serialize)]
struct ChatMessage<'a> {
    role: &'static str,
    content: &'a str,
}

impl ChatRequest<'_> {
    fn build(
        configuration: &LocalAnswerConfiguration,
        request: &LlmRequest,
        output_override: Option<usize>,
    ) -> Result<Vec<u8>, LocalAnswerError> {
        if request.image.is_some() {
            return Err(LocalAnswerError::UnsupportedImage);
        }
        if !valid_model_id(&configuration.model)
            || !(1..=32_768).contains(&configuration.normal_output_tokens)
            || !(1..=32_768).contains(&configuration.detailed_output_tokens)
            || configuration.context_limit == 0
        {
            return Err(LocalAnswerError::InvalidConfiguration);
        }
        let max_tokens = output_override.unwrap_or(if request.detailed {
            configuration.detailed_output_tokens
        } else {
            configuration.normal_output_tokens
        });
        let text_bytes = request
            .trusted_instructions
            .len()
            .saturating_add(request.selected_context.len());
        let input_tokens = request.estimated_input_tokens.max(text_bytes.div_ceil(4));
        if request.estimated_input_tokens == 0
            || request.selected_context.trim().is_empty()
            || text_bytes > MAX_TEXT_BYTES
            || input_tokens > 16_000
            || input_tokens + max_tokens + 1_024 > configuration.context_limit
        {
            return Err(LocalAnswerError::ContextTooLarge);
        }
        let wire = ChatRequest {
            model: &configuration.model,
            messages: [
                ChatMessage {
                    role: "system",
                    content: &request.trusted_instructions,
                },
                ChatMessage {
                    role: "user",
                    content: &request.selected_context,
                },
            ],
            max_tokens,
            stream: true,
        };
        serde_json::to_vec(&wire).map_err(|_| LocalAnswerError::InvalidConfiguration)
    }
}
