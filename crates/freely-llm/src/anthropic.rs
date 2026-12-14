mod stream;
#[cfg(test)]
mod tests;

use crate::credentials::{load_api_key, CredentialStoring, SecretString};
use crate::http::events::{self, FirstOutput, StreamFailure};
use crate::http::parse_retry_after;
use crate::jobs::{RequestJobs, RequestOutput};
use crate::types::{
    LlmError, LlmEventStream, LlmProviding, LlmRequest, SharedRequestBudget, XaiError,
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
const FIRST_OUTPUT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug)]
pub struct AnthropicConfiguration {
    pub model: String,
    pub normal_output_tokens: usize,
    pub detailed_output_tokens: usize,
    /// Application context budget. Use the selected model's documented limit when known.
    pub model_context_limit: usize,
}

impl AnthropicConfiguration {
    fn token_budget(&self) -> crate::limits::TokenBudget {
        crate::limits::TokenBudget::new(
            self.model_context_limit,
            self.normal_output_tokens,
            self.detailed_output_tokens,
        )
    }

    pub fn new(model: impl Into<String>) -> Self {
        let limits =
            crate::OutputTokenLimits::for_api(freely_storage::ApiAnswerProvider::Anthropic);
        Self {
            model: model.into(),
            normal_output_tokens: limits.normal,
            detailed_output_tokens: limits.detailed,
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
        let client = crate::http::direct_client(https_only).map_err(AnthropicError::transport);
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
    fn input_token_limit(&self, detailed: bool) -> usize {
        self.configuration.token_budget().input(detailed, 0)
    }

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
            let detailed = request.detailed;
            self.jobs
                .spawn(epoch, move |output| async move {
                    let request = connection.generate(body, &budget, &output);
                    output
                        .run_http(detailed, AnthropicError::TimedOut.into(), request)
                        .await
                        .map_err(AnthropicError::shared_error)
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
    client: Result<Client, AnthropicError>,
    credentials: Arc<dyn CredentialStoring>,
}

impl Connection {
    async fn key(&self) -> Result<SecretString, AnthropicError> {
        load_api_key(self.credentials.clone())
            .await
            .map_err(|_| AnthropicError::MissingCredential)
    }

    fn request(
        &self,
        method: Method,
        url: Url,
        key: &str,
    ) -> Result<RequestBuilder, AnthropicError> {
        Ok(self
            .client
            .as_ref()
            .map_err(Clone::clone)?
            .request(method, url)
            .bearer_auth(key)
            .header("anthropic-version", API_VERSION)
            .header(reqwest::header::CACHE_CONTROL, "no-store"))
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
                .request(Method::GET, url, &key)?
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
                    || !freely_storage::valid_model_id(&model.id)
                    || !valid_display_name(&model.display_name)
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
                    .filter(|id| freely_storage::valid_model_id(id))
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
            .request(Method::POST, url, &key)?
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
    let bytes = crate::http::json_body(
        &mut response,
        MAX_PAGE_BYTES,
        AnthropicError::MalformedCatalog,
        AnthropicError::transport,
    )
    .await?;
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
    let response = timeout_at(first_deadline, http.send())
        .await
        .map_err(|_| AnthropicError::TimedOut)?
        .map_err(AnthropicError::transport)?;
    check_status(&response)?;
    let mut decoder = stream::MessagesStream::default();
    events::receive(
        response,
        output,
        key,
        FirstOutput::By(first_deadline),
        |failure| match failure {
            StreamFailure::Job(error) => error,
            StreamFailure::TimedOut => AnthropicError::TimedOut.into(),
            StreamFailure::Network => AnthropicError::Network.into(),
            StreamFailure::Malformed | StreamFailure::ReflectedCredential => {
                AnthropicError::MalformedStream.into()
            }
        },
        |frame| match frame {
            Some(frame) => decoder.decode(frame).map_err(Into::into),
            None => Err(AnthropicError::Interrupted.into()),
        },
    )
    .await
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

fn valid_display_name(value: &str) -> bool {
    !value.is_empty() && value.len() <= 1_024 && !value.chars().any(char::is_control)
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
        let budget = configuration.token_budget();
        if request.image.is_some() {
            return Err(AnthropicError::UnsupportedImage);
        }
        if !freely_storage::valid_model_id(&configuration.model)
            || !budget.valid_output(1)
            || configuration.model_context_limit == 0
        {
            return Err(AnthropicError::InvalidConfiguration);
        }
        if !request.fits_text_budget(budget.input(request.detailed, 0)) {
            return Err(AnthropicError::ContextTooLarge);
        }
        let wire = MessagesRequest {
            model: &configuration.model,
            system: &request.trusted_instructions,
            messages: [UserMessage {
                role: "user",
                content: &request.selected_context,
            }],
            max_tokens: budget.output(request.detailed),
            stream: true,
        };
        serde_json::to_vec(&wire).map_err(|_| AnthropicError::InvalidConfiguration)
    }
}
