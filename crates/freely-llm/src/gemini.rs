mod stream;
#[cfg(test)]
mod tests;

use crate::credentials::{load_api_key, CredentialStoring};
use crate::http::events::{self, FirstOutput, StreamFailure};
use crate::http::{has_content_type, parse_retry_after};
use crate::jobs::{RequestJobs, RequestOutput};
use crate::types::{
    LlmError, LlmEventStream, LlmProviding, LlmRequest, SharedRequestBudget, XaiError,
};
use chrono::Utc;
use reqwest::header::{self, HeaderValue};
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

const API_ORIGIN: &str = "https://generativelanguage.googleapis.com";
const MODELS_PATH: &str = "/v1beta/models";
const PAGE_SIZE: usize = 100;
const MAX_PAGE_BYTES: usize = 512 * 1_024;
const MAX_PAGES: usize = 20;
const FIRST_OUTPUT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug)]
pub struct GeminiConfiguration {
    pub model: String,
    pub normal_output_tokens: usize,
    pub detailed_output_tokens: usize,
    /// Local request budget. Set it to the selected model's known context capacity when available.
    pub model_context_limit: usize,
}

impl GeminiConfiguration {
    fn token_budget(&self) -> crate::limits::TokenBudget {
        crate::limits::TokenBudget::new(
            self.model_context_limit,
            self.normal_output_tokens,
            self.detailed_output_tokens,
        )
    }

    pub fn new(model: impl Into<String>) -> Self {
        let limits = crate::OutputTokenLimits::for_api(freely_storage::ApiAnswerProvider::Gemini);
        Self {
            model: model.into(),
            normal_output_tokens: limits.normal,
            detailed_output_tokens: limits.detailed,
            model_context_limit: 24_000,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GeminiModel {
    /// Exact resource name returned by the configured key's catalog.
    pub id: String,
    pub display_name: String,
}

#[derive(Clone, Debug, Error, PartialEq)]
pub enum GeminiError {
    #[error("Add a Gemini API key for this connection.")]
    MissingCredential,
    #[error("Check the Gemini model identifier and configured request limits.")]
    InvalidConfiguration,
    #[error("Image input is unavailable for this Gemini connection.")]
    UnsupportedImage,
    #[error("The selected text exceeds the Gemini request budget.")]
    ContextTooLarge,
    #[error("Google denied access. Check the Gemini key and project permissions.")]
    Unauthorized { status: u16 },
    #[error("Google rejected the Gemini request with HTTP status {status}.")]
    Rejected { status: u16 },
    #[error("The Gemini connection is rate limited. Try again shortly.")]
    RateLimited { retry_after: Option<f64> },
    #[error("The Gemini API is temporarily unavailable. Any partial answer has been preserved.")]
    Unavailable { status: u16 },
    #[error("The Gemini connection was interrupted. Any partial answer has been preserved.")]
    Network,
    #[error("The Gemini request timed out. Any partial answer has been preserved.")]
    TimedOut,
    #[error("Google returned an invalid Gemini model catalog.")]
    MalformedCatalog,
    #[error("Google returned a malformed Gemini answer stream.")]
    MalformedStream,
    #[error("The Gemini stream ended before the model reported completion.")]
    Interrupted,
    #[error("Google reported a failed Gemini generation. Any partial answer has been preserved.")]
    ProviderFailure,
    #[error("The Gemini answer exceeded the app's output limit.")]
    OutputTooLarge,
}

impl GeminiError {
    fn transport(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            Self::TimedOut
        } else {
            Self::Network
        }
    }

    fn shared(error: LlmError) -> LlmError {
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

/// Native Gemini Developer API connection. Supply the key store for this exact project connection.
pub struct GeminiProvider {
    connection: Connection,
    configuration: GeminiConfiguration,
    budget: Arc<SharedRequestBudget>,
    jobs: RequestJobs,
}

impl GeminiProvider {
    pub fn new(
        credentials: Arc<dyn CredentialStoring>,
        configuration: GeminiConfiguration,
        budget: Arc<SharedRequestBudget>,
    ) -> Self {
        Self::with_origin(credentials, configuration, budget, API_ORIGIN, true)
    }

    #[cfg(test)]
    fn with_test_origin(
        credentials: Arc<dyn CredentialStoring>,
        configuration: GeminiConfiguration,
        budget: Arc<SharedRequestBudget>,
        origin: &str,
    ) -> Self {
        Self::with_origin(credentials, configuration, budget, origin, false)
    }

    fn with_origin(
        credentials: Arc<dyn CredentialStoring>,
        configuration: GeminiConfiguration,
        budget: Arc<SharedRequestBudget>,
        origin: &str,
        https_only: bool,
    ) -> Self {
        let client = crate::http::direct_client(https_only).map_err(GeminiError::transport);
        Self {
            connection: Connection {
                origin: Url::parse(origin).expect("valid fixed Gemini origin"),
                client,
                credentials,
            },
            configuration,
            budget,
            jobs: RequestJobs::default(),
        }
    }

    /// Lists the available GenerateContent resources for this key. Dropping the future cancels it.
    pub async fn models(&self) -> Result<Vec<GeminiModel>, GeminiError> {
        timeout(Duration::from_secs(30), self.connection.models())
            .await
            .map_err(|_| GeminiError::TimedOut)?
    }
}

impl LlmProviding for GeminiProvider {
    fn input_token_limit(&self, detailed: bool) -> usize {
        self.configuration.token_budget().input(detailed, 0)
    }

    fn stream(
        &self,
        request: LlmRequest,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        Box::pin(async move {
            let epoch = self.jobs.admission_epoch().map_err(GeminiError::shared)?;
            let model =
                model_id(&self.configuration.model).ok_or(GeminiError::InvalidConfiguration)?;
            let body = GenerateRequest::build(&request, &self.configuration)?;
            let url = self.connection.generate_url(model);
            let connection = self.connection.clone();
            let budget = self.budget.clone();
            let detailed = request.detailed;
            self.jobs
                .spawn(epoch, move |output| async move {
                    let request = connection.generate(url, body, &budget, &output);
                    output
                        .run_http(detailed, GeminiError::TimedOut.into(), request)
                        .await
                        .map_err(GeminiError::shared)
                })
                .map_err(GeminiError::shared)
        })
    }

    fn cancel_all(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(self.jobs.cancel_all())
    }
}

#[derive(Clone)]
struct Connection {
    origin: Url,
    client: Result<Client, GeminiError>,
    credentials: Arc<dyn CredentialStoring>,
}

impl Connection {
    async fn key(&self) -> Result<HeaderValue, GeminiError> {
        let key = load_api_key(self.credentials.clone())
            .await
            .map_err(|_| GeminiError::MissingCredential)?;
        let mut header = HeaderValue::from_str(&key).map_err(|_| GeminiError::MissingCredential)?;
        header.set_sensitive(true);
        Ok(header)
    }

    fn request(
        &self,
        method: Method,
        url: Url,
        key: HeaderValue,
    ) -> Result<RequestBuilder, GeminiError> {
        Ok(self
            .client
            .as_ref()
            .map_err(Clone::clone)?
            .request(method, url)
            .header("x-goog-api-key", key)
            .header(header::CACHE_CONTROL, "no-store"))
    }

    fn generate_url(&self, model: &str) -> Url {
        let path = format!("{MODELS_PATH}/{model}:streamGenerateContent");
        let mut url = self.origin.join(&path).expect("valid Gemini model path");
        url.query_pairs_mut().append_pair("alt", "sse");
        url
    }

    async fn models(&self) -> Result<Vec<GeminiModel>, GeminiError> {
        let key = self.key().await?;
        let reflects_key = |value: &str| {
            value
                .as_bytes()
                .windows(key.as_bytes().len())
                .any(|part| part == key.as_bytes())
        };
        let mut cursor = None::<String>;
        let mut seen_cursors = HashSet::new();
        let mut seen_ids = HashSet::new();
        let mut models = Vec::new();
        let page_size = PAGE_SIZE.to_string();
        for _ in 0..MAX_PAGES {
            let mut url = self
                .origin
                .join(MODELS_PATH)
                .expect("fixed Gemini models path");
            {
                let mut query = url.query_pairs_mut();
                query.append_pair("pageSize", &page_size);
                if let Some(cursor) = &cursor {
                    query.append_pair("pageToken", cursor);
                }
            }
            let mut response = self
                .request(Method::GET, url, key.clone())?
                .header(header::ACCEPT, "application/json")
                .timeout(Duration::from_secs(10))
                .send()
                .await
                .map_err(GeminiError::transport)?;
            check_status(&mut response).await?;
            let page = models_page(&mut response).await?;
            for model in page.models {
                if !model.name.starts_with("models/")
                    || model_id(&model.name).is_none()
                    || reflects_key(&model.name)
                    || !seen_ids.insert(model.name.clone())
                {
                    return Err(GeminiError::MalformedCatalog);
                }
                if model.supported_generation_methods.iter().any(|method| {
                    matches!(method.as_str(), "generateContent" | "streamGenerateContent")
                }) {
                    let display_name = model
                        .display_name
                        .filter(|name| !name.is_empty())
                        .unwrap_or_else(|| model.name.clone());
                    if display_name.len() > 512
                        || display_name.chars().any(char::is_control)
                        || reflects_key(&display_name)
                    {
                        return Err(GeminiError::MalformedCatalog);
                    }
                    models.push(GeminiModel {
                        id: model.name,
                        display_name,
                    });
                }
            }
            let Some(next) = page.next_page_token.filter(|token| !token.is_empty()) else {
                return Ok(models);
            };
            if next.len() > 4_096
                || next.chars().any(char::is_control)
                || reflects_key(&next)
                || !seen_cursors.insert(next.clone())
            {
                return Err(GeminiError::MalformedCatalog);
            }
            cursor = Some(next);
        }
        Err(GeminiError::MalformedCatalog)
    }

    async fn generate(
        &self,
        url: Url,
        body: Vec<u8>,
        budget: &SharedRequestBudget,
        output: &RequestOutput,
    ) -> Result<(), LlmError> {
        let key = self.key().await?;
        output.check_cancelled()?;
        budget.acquire()?;
        let http = self
            .request(Method::POST, url, key.clone())?
            .header(header::ACCEPT, "text/event-stream")
            .header(header::CONTENT_TYPE, "application/json")
            .body(body);
        let key =
            std::str::from_utf8(key.as_bytes()).map_err(|_| GeminiError::MissingCredential)?;
        let result = receive_events(http, output, key).await;
        if let Err(LlmError::Gemini(GeminiError::RateLimited { retry_after })) = &result {
            budget.backoff(retry_after.unwrap_or(2.0));
        }
        result
    }
}

fn model_id(name: &str) -> Option<&str> {
    let id = name.strip_prefix("models/").unwrap_or(name);
    (id.len() <= 256
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_')))
    .then_some(id)
}

async fn receive_events(
    http: RequestBuilder,
    output: &RequestOutput,
    key: &str,
) -> Result<(), LlmError> {
    let first_deadline = Instant::now() + FIRST_OUTPUT_TIMEOUT;
    let mut response = timeout_at(first_deadline, http.send())
        .await
        .map_err(|_| GeminiError::TimedOut)?
        .map_err(GeminiError::transport)?;
    check_status(&mut response).await?;
    let mut decoder = stream::GeminiStream::default();
    events::receive(
        response,
        output,
        key,
        FirstOutput::By(first_deadline),
        |failure| match failure {
            StreamFailure::Job(error) => error,
            StreamFailure::TimedOut => GeminiError::TimedOut.into(),
            StreamFailure::Network => GeminiError::Network.into(),
            StreamFailure::Malformed | StreamFailure::ReflectedCredential => {
                GeminiError::MalformedStream.into()
            }
        },
        |frame| match frame {
            Some(frame) => decoder.decode(frame).map_err(Into::into),
            None => decoder.finish().map_err(Into::into),
        },
    )
    .await
}

async fn check_status(response: &mut Response) -> Result<(), GeminiError> {
    let status = response.status();
    match status {
        StatusCode::OK => Ok(()),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(GeminiError::Unauthorized {
            status: status.as_u16(),
        }),
        StatusCode::TOO_MANY_REQUESTS => {
            let retry_after = response
                .headers()
                .get(header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok());
            Err(GeminiError::RateLimited {
                retry_after: parse_retry_after(retry_after, Utc::now()),
            })
        }
        status if status.is_server_error() => Err(GeminiError::Unavailable {
            status: status.as_u16(),
        }),
        StatusCode::BAD_REQUEST
            if has_content_type(response, "application/json") && key_rejected(response).await =>
        {
            Err(GeminiError::Unauthorized {
                status: status.as_u16(),
            })
        }
        _ => Err(GeminiError::Rejected {
            status: status.as_u16(),
        }),
    }
}

async fn key_rejected(response: &mut Response) -> bool {
    #[derive(Deserialize)]
    struct ErrorEnvelope {
        error: ErrorInfoList,
    }
    #[derive(Deserialize)]
    struct ErrorInfoList {
        details: Vec<ErrorInfo>,
    }
    #[derive(Deserialize)]
    struct ErrorInfo {
        #[serde(rename = "@type")]
        kind: Option<String>,
        domain: Option<String>,
        reason: Option<String>,
    }
    let Ok(Ok(bytes)) = timeout(
        Duration::from_secs(1),
        crate::http::bounded_body(
            response,
            16 * 1_024,
            GeminiError::MalformedCatalog,
            GeminiError::transport,
        ),
    )
    .await
    else {
        return false;
    };
    serde_json::from_slice::<ErrorEnvelope>(&bytes).is_ok_and(|envelope| {
        envelope.error.details.iter().any(|item| {
            item.kind.as_deref() == Some("type.googleapis.com/google.rpc.ErrorInfo")
                && item.domain.as_deref() == Some("googleapis.com")
                && matches!(
                    item.reason.as_deref(),
                    Some("API_KEY_INVALID" | "API_KEY_EXPIRED")
                )
        })
    })
}

async fn models_page(response: &mut Response) -> Result<ModelsPage, GeminiError> {
    let bytes = crate::http::json_body(
        response,
        MAX_PAGE_BYTES,
        GeminiError::MalformedCatalog,
        GeminiError::transport,
    )
    .await?;
    let page: ModelsPage =
        serde_json::from_slice(&bytes).map_err(|_| GeminiError::MalformedCatalog)?;
    if page.models.len() > PAGE_SIZE || page.error.is_some() {
        return Err(GeminiError::MalformedCatalog);
    }
    Ok(page)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelsPage {
    #[serde(default)]
    models: Vec<WireModel>,
    next_page_token: Option<String>,
    error: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireModel {
    name: String,
    display_name: Option<String>,
    #[serde(default)]
    supported_generation_methods: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GenerateRequest<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    system_instruction: Option<TextContent<'a>>,
    contents: [TextContent<'a>; 1],
    generation_config: GenerationConfig,
}

#[derive(Serialize)]
struct TextContent<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<&'static str>,
    parts: [TextPart<'a>; 1],
}

#[derive(Serialize)]
struct TextPart<'a> {
    text: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GenerationConfig {
    candidate_count: usize,
    max_output_tokens: usize,
}

impl GenerateRequest<'_> {
    fn build(
        request: &LlmRequest,
        configuration: &GeminiConfiguration,
    ) -> Result<Vec<u8>, GeminiError> {
        let budget = configuration.token_budget();
        if request.image.is_some() {
            return Err(GeminiError::UnsupportedImage);
        }
        if !budget.valid_output(1) || configuration.model_context_limit == 0 {
            return Err(GeminiError::InvalidConfiguration);
        }
        if !request.fits_text_budget(budget.input(request.detailed, 0)) {
            return Err(GeminiError::ContextTooLarge);
        }
        let wire = GenerateRequest {
            system_instruction: (!request.trusted_instructions.trim().is_empty()).then_some(
                TextContent {
                    parts: [TextPart {
                        text: &request.trusted_instructions,
                    }],
                    role: None,
                },
            ),
            contents: [TextContent {
                parts: [TextPart {
                    text: &request.selected_context,
                }],
                role: Some("user"),
            }],
            generation_config: GenerationConfig {
                candidate_count: 1,
                max_output_tokens: budget.output(request.detailed),
            },
        };
        serde_json::to_vec(&wire).map_err(|_| GeminiError::InvalidConfiguration)
    }
}
