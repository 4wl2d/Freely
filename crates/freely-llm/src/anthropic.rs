mod stream;
#[cfg(test)]
mod tests;

use crate::credentials::{CredentialFilter, CredentialStoring};
use crate::jobs::{RequestJobs, RequestOutput};
use crate::responses_http::{load_api_key, parse_retry_after};
use crate::sse::SseParser;
use crate::types::{
    LlmError, LlmEvent, LlmEventStream, LlmProviding, LlmRequest, SharedRequestBudget, XaiError,
};
use chrono::Utc;
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;
use tokio::time::{timeout, timeout_at, Instant};
use url::Url;

const API_ORIGIN: &str = "https://api.anthropic.com";
const API_VERSION: &str = "2026-10-21";
const MAX_PAGE_BYTES: usize = 512 * 1_024;
const PAGE_LIMIT: usize = 100;
const MAX_CATALOG_PAGES: usize = 20;
const MAX_STREAM_BYTES: usize = 4 * 1_024 * 1_024;
const FIRST_OUTPUT_TIMEOUT: Duration = Duration::from_secs(10);
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Debug)]
pub struct AnthropicConfiguration {
    pub model: String,
    pub normal_output_tokens: usize,
    pub detailed_output_tokens: usize,
    /// Application context budget. Use the selected model's documented limit when known.
    pub model_context_limit: usize,
}

impl AnthropicConfiguration {
    pub fn new(model: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            normal_output_tokens: 1_024,
            detailed_output_tokens: 4_096,
            model_context_limit: 24_000,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AnthropicModel {
    pub id: String,
    pub display_name: String,
}

#[derive(Clone, Debug, Error, PartialEq)]
pub enum AnthropicError {
    #[error("Add an Anthropic API key for this connection.")]
    MissingCredential,
    #[error("Check the Claude model identifier and configured request limits.")]
    InvalidConfiguration,
    #[error("Image input is unavailable for this Claude connection.")]
    UnsupportedImage,
    #[error("The selected text exceeds the Claude request budget.")]
    ContextTooLarge,
    #[error("Anthropic denied access. Check the key and workspace permissions.")]
    Unauthorized { status: u16 },
    #[error("Anthropic rejected the request with HTTP status {status}.")]
    Rejected { status: u16 },
    #[error("The Claude connection is rate limited. Try again shortly.")]
    RateLimited { retry_after: Option<f64> },
    #[error("Anthropic returned a temporary HTTP error. Any partial answer has been preserved.")]
    Unavailable { status: u16 },
    #[error("The Claude connection was interrupted. Any partial answer has been preserved.")]
    Network,
    #[error("The Claude request timed out. Any partial answer has been preserved.")]
    TimedOut,
    #[error("Anthropic returned an invalid model catalog.")]
    MalformedCatalog,
    #[error("Anthropic returned a malformed answer stream.")]
    MalformedStream,
    #[error("The Claude stream ended before message completion.")]
    Interrupted,
    #[error("Anthropic reported a failed generation. Any partial answer has been preserved.")]
    ProviderFailure,
    #[error("The Claude answer exceeded the app's output limit.")]
    OutputTooLarge,
}

impl AnthropicError {
    fn transport(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            Self::TimedOut
        } else {
            Self::Network
        }
    }

    fn shared_error(error: LlmError) -> LlmError {
        match error {
            LlmError::Xai(XaiError::LocalRateLimited) => {
                Self::RateLimited { retry_after: None }.into()
            }
            LlmError::Xai(XaiError::RateLimited { retry_after }) => {
                Self::RateLimited { retry_after }.into()
            }
            LlmError::Xai(XaiError::OutputBufferOverflow) => Self::OutputTooLarge.into(),
            other => other,
        }
    }
}

/// Native Anthropic API-key connection. The caller supplies this connection's credential store.
pub struct AnthropicMessagesProvider {
    connection: Connection,
    configuration: AnthropicConfiguration,
    budget: Arc<SharedRequestBudget>,
    jobs: RequestJobs,
}

impl AnthropicMessagesProvider {
    pub fn new(
        credentials: Arc<dyn CredentialStoring>,
        configuration: AnthropicConfiguration,
        budget: Arc<SharedRequestBudget>,
    ) -> Self {
        Self::with_origin(credentials, configuration, budget, API_ORIGIN, true)
    }

    #[cfg(test)]
    fn with_test_origin(
        credentials: Arc<dyn CredentialStoring>,
        configuration: AnthropicConfiguration,
        budget: Arc<SharedRequestBudget>,
        origin: &str,
    ) -> Self {
        Self::with_origin(credentials, configuration, budget, origin, false)
    }

    fn with_origin(
        credentials: Arc<dyn CredentialStoring>,
        configuration: AnthropicConfiguration,
        budget: Arc<SharedRequestBudget>,
        origin: &str,
        https_only: bool,
    ) -> Self {
        let client = Client::builder()
            .https_only(https_only)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(5))
            .pool_max_idle_per_host(2)
            .build()
            .expect("build rustls http2 client");
        Self {
            connection: Connection {
                origin: Url::parse(origin).expect("valid fixed Anthropic origin"),
                client,
                credentials,
            },
            configuration,
            budget,
            jobs: RequestJobs::default(),
        }
    }

    /// List the models visible to this connection's API key. Dropping the future cancels the lookup.
    pub async fn models(&self) -> Result<Vec<AnthropicModel>, AnthropicError> {
        timeout(Duration::from_secs(30), self.connection.models())
            .await
            .map_err(|_| AnthropicError::TimedOut)?
    }
}

impl LlmProviding for AnthropicMessagesProvider {
    fn stream(
        &self,
        request: LlmRequest,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        Box::pin(async move {
            let epoch = self
                .jobs
                .admission_epoch()
                .map_err(AnthropicError::shared_error)?;
            let body = MessagesRequest::build(&request, &self.configuration)?;
            let connection = self.connection.clone();
            let budget = self.budget.clone();
            let deadline = Duration::from_secs(if request.detailed { 120 } else { 60 });
            self.jobs
                .spawn(epoch, move |output| async move {
                    let result = tokio::select! {
                        biased;
                        _ = output.cancelled() => Err(LlmError::Cancelled),
                        result = timeout(deadline, connection.generate(body, &budget, &output)) =>
                            result.unwrap_or_else(|_| Err(AnthropicError::TimedOut.into())),
                    };
                    result.map_err(AnthropicError::shared_error)
                })
                .map_err(AnthropicError::shared_error)
        })
    }

    fn cancel_all(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(self.jobs.cancel_all())
    }
}

#[derive(Clone)]
struct Connection {
    origin: Url,
    client: Client,
    credentials: Arc<dyn CredentialStoring>,
}

impl Connection {
    async fn key(&self) -> Result<String, AnthropicError> {
        load_api_key(self.credentials.clone())
            .await
            .map_err(|_| AnthropicError::MissingCredential)
    }

    fn request(&self, method: Method, url: Url, key: &str) -> RequestBuilder {
        self.client
            .request(method, url)
            .bearer_auth(key)
            .header("anthropic-version", API_VERSION)
            .header(reqwest::header::CACHE_CONTROL, "no-store")
    }

    async fn models(&self) -> Result<Vec<AnthropicModel>, AnthropicError> {
        let key = self.key().await?;
        let mut models = Vec::new();
        let mut seen = HashSet::new();
        let mut cursor = None::<String>;
        for _ in 0..MAX_CATALOG_PAGES {
            let mut url = self
                .origin
                .join("/v1/models")
                .expect("fixed Anthropic models path");
            {
                let mut query = url.query_pairs_mut();
                query.append_pair("limit", &PAGE_LIMIT.to_string());
                if let Some(cursor) = &cursor {
                    query.append_pair("after_id", cursor);
                }
            }
            let response = self
                .request(Method::GET, url, &key)
                .header(reqwest::header::ACCEPT, "application/json")
                .timeout(Duration::from_secs(10))
                .send()
                .await
                .map_err(AnthropicError::transport)?;
            let page = read_page(response).await?;
            if page.has_more
                && page.last_id.as_deref() != page.data.last().map(|entry| entry.id.as_str())
            {
                return Err(AnthropicError::MalformedCatalog);
            }
            for model in page.data {
                if model.kind != "model"
                    || !valid_identifier(&model.id, 256)
                    || !valid_identifier(&model.display_name, 1_024)
                    || model.id.contains(key.as_str())
                    || model.display_name.contains(key.as_str())
                    || !seen.insert(model.id.clone())
                {
                    return Err(AnthropicError::MalformedCatalog);
                }
                models.push(AnthropicModel {
                    id: model.id,
                    display_name: model.display_name,
                });
            }
            if !page.has_more {
                return Ok(models);
            }
            cursor = Some(
                page.last_id
                    .filter(|id| valid_identifier(id, 256))
                    .ok_or(AnthropicError::MalformedCatalog)?,
            );
        }
        Err(AnthropicError::MalformedCatalog)
    }

    async fn generate(
        &self,
        body: Vec<u8>,
        budget: &SharedRequestBudget,
        output: &RequestOutput,
    ) -> Result<(), LlmError> {
        let key = self.key().await?;
        output.check_cancelled()?;
        budget.acquire()?;
        let url = self
            .origin
            .join("/v1/messages")
            .expect("fixed Anthropic messages path");
        let http = self
            .request(Method::POST, url, &key)
            .header(reqwest::header::ACCEPT, "text/event-stream")
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body);
        let result = receive_messages(http, output, &key).await;
        if let Err(LlmError::Anthropic(AnthropicError::RateLimited { retry_after })) = &result {
            budget.backoff(retry_after.unwrap_or(2.0));
        }
        result
    }
}

async fn read_page(mut response: Response) -> Result<ModelsPage, AnthropicError> {
    check_status(&response)?;
    if !has_content_type(&response, "application/json") {
        return Err(AnthropicError::MalformedCatalog);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(AnthropicError::transport)? {
        if chunk.len() > MAX_PAGE_BYTES - bytes.len() {
            return Err(AnthropicError::MalformedCatalog);
        }
        bytes.extend_from_slice(&chunk);
    }
    let page: ModelsPage =
        serde_json::from_slice(&bytes).map_err(|_| AnthropicError::MalformedCatalog)?;
    if page.data.len() > PAGE_LIMIT {
        return Err(AnthropicError::MalformedCatalog);
    }
    Ok(page)
}

async fn receive_messages(
    http: RequestBuilder,
    output: &RequestOutput,
    key: &str,
) -> Result<(), LlmError> {
    let first_deadline = Instant::now() + FIRST_OUTPUT_TIMEOUT;
    let mut response = timeout_at(first_deadline, http.send())
        .await
        .map_err(|_| AnthropicError::TimedOut)?
        .map_err(AnthropicError::transport)?;
    check_status(&response)?;
    if !has_content_type(&response, "text/event-stream") {
        return Err(AnthropicError::MalformedStream.into());
    }
    let mut framer = SseParser::default();
    let mut decoder = stream::MessagesStream::default();
    let mut secret = CredentialFilter::new(key);
    let mut visible = false;
    let mut total_bytes = 0;
    loop {
        let idle_deadline = Instant::now() + STREAM_IDLE_TIMEOUT;
        let deadline = if visible {
            idle_deadline
        } else {
            idle_deadline.min(first_deadline)
        };
        let Some(chunk) = timeout_at(deadline, response.chunk())
            .await
            .map_err(|_| AnthropicError::TimedOut)?
            .map_err(AnthropicError::transport)?
        else {
            break;
        };
        output.check_cancelled()?;
        if chunk.len() > MAX_STREAM_BYTES - total_bytes {
            return Err(AnthropicError::MalformedStream.into());
        }
        total_bytes += chunk.len();
        for byte in chunk {
            if let Some(frame) = framer
                .append_byte(byte)
                .map_err(|_| AnthropicError::MalformedStream)?
            {
                for event in secret
                    .filter(decoder.decode(frame)?)
                    .map_err(|_| AnthropicError::MalformedStream)?
                {
                    if let LlmEvent::TextDelta(text) = &event {
                        visible |= !text.trim().is_empty();
                    }
                    output.emit(event)?;
                }
                if decoder.is_terminal() {
                    return Ok(());
                }
            }
        }
    }
    framer
        .finish()
        .map_err(|_| AnthropicError::MalformedStream)?;
    Err(AnthropicError::Interrupted.into())
}

fn check_status(response: &Response) -> Result<(), AnthropicError> {
    let status = response.status();
    match status {
        StatusCode::OK => Ok(()),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(AnthropicError::Unauthorized {
            status: status.as_u16(),
        }),
        StatusCode::TOO_MANY_REQUESTS => {
            let retry = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok());
            Err(AnthropicError::RateLimited {
                retry_after: parse_retry_after(retry, Utc::now()),
            })
        }
        status if status.is_server_error() => Err(AnthropicError::Unavailable {
            status: status.as_u16(),
        }),
        _ => Err(AnthropicError::Rejected {
            status: status.as_u16(),
        }),
    }
}

fn has_content_type(response: &Response, expected: &str) -> bool {
    response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case(expected))
}

fn valid_identifier(value: &str, max_bytes: usize) -> bool {
    !value.is_empty() && value.len() <= max_bytes && !value.chars().any(char::is_control)
}

#[derive(Deserialize)]
struct ModelsPage {
    data: Vec<WireModel>,
    has_more: bool,
    last_id: Option<String>,
}

#[derive(Deserialize)]
struct WireModel {
    #[serde(rename = "type")]
    kind: String,
    id: String,
    display_name: String,
}

#[derive(Serialize)]
struct MessagesRequest<'a> {
    model: &'a str,
    system: &'a str,
    messages: [UserMessage<'a>; 1],
    max_tokens: usize,
    stream: bool,
}

#[derive(Serialize)]
struct UserMessage<'a> {
    role: &'static str,
    content: &'a str,
}

impl MessagesRequest<'_> {
    fn build(
        request: &LlmRequest,
        configuration: &AnthropicConfiguration,
    ) -> Result<Vec<u8>, AnthropicError> {
        if request.image.is_some() {
            return Err(AnthropicError::UnsupportedImage);
        }
        if !valid_identifier(&configuration.model, 256)
            || !(1..=32_768).contains(&configuration.normal_output_tokens)
            || !(1..=32_768).contains(&configuration.detailed_output_tokens)
            || configuration.model_context_limit == 0
        {
            return Err(AnthropicError::InvalidConfiguration);
        }
        let max_tokens = if request.detailed {
            configuration.detailed_output_tokens
        } else {
            configuration.normal_output_tokens
        };
        let text_bytes = request
            .trusted_instructions
            .len()
            .saturating_add(request.selected_context.len());
        let input_tokens = request.estimated_input_tokens.max(text_bytes.div_ceil(4));
        if request.estimated_input_tokens == 0
            || request.selected_context.trim().is_empty()
            || input_tokens > 16_000
            || input_tokens + max_tokens + 1_024 > configuration.model_context_limit
        {
            return Err(AnthropicError::ContextTooLarge);
        }
        let wire = MessagesRequest {
            model: &configuration.model,
            system: &request.trusted_instructions,
            messages: [UserMessage {
                role: "user",
                content: &request.selected_context,
            }],
            max_tokens,
            stream: true,
        };
        serde_json::to_vec(&wire).map_err(|_| AnthropicError::InvalidConfiguration)
    }
}
