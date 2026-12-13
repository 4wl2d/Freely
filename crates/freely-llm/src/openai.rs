use crate::credentials::CredentialStoring;
use crate::image_probe;
use crate::request::{valid_inline_image, InputMessage};
use crate::responses_http::{
    http_error, load_api_key, ResponsesHttp, ResponsesHttpConfiguration, ResponsesProtocol,
};
use crate::types::{
    LlmError, LlmEventStream, LlmProviding, LlmRequest, SharedRequestBudget, XaiError,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;

const RESPONSES_ENDPOINT: &str = "https://api.openai.com/v1/responses";
const MAX_REQUEST_BYTES: usize = 8 * 1_024 * 1_024;
const MAX_TEXT_BYTES: usize = 128 * 1_024;
const MAX_CATALOG_BYTES: usize = 2 * 1_024 * 1_024;
const MAX_CATALOG_MODELS: usize = 4_096;

#[derive(Clone, Debug)]
pub struct OpenAiConfiguration {
    pub model: String,
    pub normal_output_tokens: usize,
    pub detailed_output_tokens: usize,
    /// Application budget, bounded by the selected model's known context limit when available.
    pub model_context_limit: usize,
    /// The caller must confirm this capability for the selected model before allowing images.
    pub vision_supported: bool,
}

impl OpenAiConfiguration {
    pub fn new(model: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            normal_output_tokens: 1_024,
            detailed_output_tokens: 4_096,
            model_context_limit: 24_000,
            vision_supported: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Error)]
pub enum OpenAiError {
    #[error(
        "Add an OpenAI API key for this connection. API billing is separate from a ChatGPT plan."
    )]
    MissingCredential,
    #[error("Check the OpenAI model identifier and configured request limits.")]
    InvalidConfiguration,
    #[error("Image support has not been confirmed for this OpenAI model.")]
    UnconfirmedVision,
    #[error("The selected context exceeds the OpenAI request budget.")]
    ContextTooLarge,
    #[error("Capture a smaller PNG or JPEG for this request.")]
    InvalidImage,
    #[error("OpenAI denied access. Check the API key, model access and API billing.")]
    Unauthorized { status: u16 },
    #[error("OpenAI rejected the request. Check the selected model and its supported inputs.")]
    Rejected { status: u16 },
    #[error("OpenAI is temporarily unavailable. Any partial answer has been preserved.")]
    Unavailable { status: u16 },
    #[error("OpenAI rate limited the request. Wait before trying again.")]
    RateLimited { retry_after: Option<f64> },
    #[error("The configured request limit has been reached. Try again shortly.")]
    LocalRateLimited,
    #[error("The OpenAI connection was interrupted. Any partial answer has been preserved.")]
    Network,
    #[error("The OpenAI request timed out. Any partial answer has been preserved.")]
    TimedOut,
    #[error("OpenAI returned a malformed answer stream. Any partial answer has been preserved.")]
    MalformedStream,
    #[error("OpenAI returned an invalid model catalog.")]
    MalformedCatalog,
    #[error("The OpenAI stream closed before a terminal response. Any partial answer has been preserved.")]
    Interrupted,
    #[error("OpenAI reported a failed generation. Any partial answer has been preserved.")]
    ProviderFailure,
    #[error("The OpenAI answer exceeded the app's local output limit. Ask for a shorter answer.")]
    OutputTooLarge,
}

impl OpenAiError {
    pub(crate) fn from_transport(error: XaiError) -> Self {
        match error {
            XaiError::MissingCredential => Self::MissingCredential,
            XaiError::InvalidConfiguration => Self::InvalidConfiguration,
            XaiError::ContextTooLarge => Self::ContextTooLarge,
            XaiError::InvalidImage => Self::InvalidImage,
            XaiError::Unauthorized { status } => Self::Unauthorized { status },
            XaiError::Rejected { status } => Self::Rejected { status },
            XaiError::Server { status } => Self::Unavailable { status },
            XaiError::RateLimited { retry_after } => Self::RateLimited { retry_after },
            XaiError::LocalRateLimited => Self::LocalRateLimited,
            XaiError::Offline | XaiError::Network => Self::Network,
            XaiError::FirstOutputTimeout
            | XaiError::InactivityTimeout
            | XaiError::DeadlineExceeded => Self::TimedOut,
            XaiError::MalformedStream => Self::MalformedStream,
            XaiError::EarlyEof => Self::Interrupted,
            XaiError::ProviderFailure => Self::ProviderFailure,
            XaiError::OutputBufferOverflow => Self::OutputTooLarge,
        }
    }
}

/// Direct OpenAI API-key route. Pass the credential store for this specific connection.
pub struct OpenAiResponsesProvider {
    credentials: Arc<dyn CredentialStoring>,
    configuration: OpenAiConfiguration,
    transport: ResponsesHttp,
}

impl OpenAiResponsesProvider {
    pub fn new(
        credentials: Arc<dyn CredentialStoring>,
        configuration: OpenAiConfiguration,
        budget: Arc<SharedRequestBudget>,
    ) -> Self {
        Self::with_endpoint(
            credentials,
            configuration,
            budget,
            RESPONSES_ENDPOINT.to_owned(),
        )
    }

    /// Send one billable synthetic PNG to this exact API route and model.
    /// Call only after a separate affirmative user action. A successful probe
    /// does not grant consent to capture or send a meeting screenshot.
    pub async fn verify_image_input(
        credentials: Arc<dyn CredentialStoring>,
        exact_model: &str,
    ) -> Result<(), LlmError> {
        Self::verify_image_at(
            credentials,
            exact_model,
            RESPONSES_ENDPOINT,
            std::array::from_fn(|_| rand::random_range(0..10)),
        )
        .await
    }

    pub(crate) async fn verify_image_at(
        credentials: Arc<dyn CredentialStoring>,
        exact_model: &str,
        endpoint: &str,
        digits: [u8; image_probe::DIGIT_COUNT],
    ) -> Result<(), LlmError> {
        let mut provider = Self::with_endpoint(
            credentials,
            OpenAiConfiguration {
                vision_supported: true,
                normal_output_tokens: image_probe::PROBE_OUTPUT_TOKENS,
                detailed_output_tokens: image_probe::PROBE_OUTPUT_TOKENS,
                ..OpenAiConfiguration::new(exact_model)
            },
            Arc::new(SharedRequestBudget::new(1)),
            endpoint.to_owned(),
        );
        provider.transport.reject_refusals();
        image_probe::verify(&provider, "openai-image-input-test", digits).await
    }

    /// Lists the exact model identifiers advertised to the credential for this connection.
    /// The caller can drop this future to cancel discovery. Discovery grants no model capabilities.
    pub async fn models(&self) -> Result<Vec<String>, OpenAiError> {
        tokio::time::timeout(Duration::from_secs(10), async {
            let key = load_api_key(self.credentials.clone())
                .await
                .map_err(OpenAiError::from_transport)?;
            let (client, responses) = self.transport.client_and_endpoint();
            let url = reqwest::Url::parse(responses)
                .and_then(|url| url.join("/v1/models"))
                .map_err(|_| OpenAiError::InvalidConfiguration)?;
            let mut response = client
                .get(url)
                .bearer_auth(&key)
                .header(reqwest::header::ACCEPT, "application/json")
                .header(reqwest::header::CACHE_CONTROL, "no-store")
                .send()
                .await
                .map_err(catalog_transport_error)?;
            if !response.status().is_success() {
                let retry_after = response
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|value| value.to_str().ok());
                return Err(OpenAiError::from_transport(http_error(
                    response.status().as_u16(),
                    retry_after,
                    chrono::Utc::now(),
                )));
            }
            let json = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.split(';').next())
                .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"));
            if !json
                || response
                    .content_length()
                    .is_some_and(|size| size > MAX_CATALOG_BYTES as u64)
            {
                return Err(OpenAiError::MalformedCatalog);
            }
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(catalog_transport_error)? {
                if chunk.len() > MAX_CATALOG_BYTES - body.len() {
                    return Err(OpenAiError::MalformedCatalog);
                }
                body.extend_from_slice(&chunk);
            }
            let models = parse_catalog(&body)?;
            if models.iter().any(|id| id.contains(key.as_str())) {
                return Err(OpenAiError::MalformedCatalog);
            }
            Ok(models)
        })
        .await
        .map_err(|_| OpenAiError::TimedOut)?
    }

    #[cfg(test)]
    pub(crate) fn with_test_endpoint(
        credentials: Arc<dyn CredentialStoring>,
        configuration: OpenAiConfiguration,
        budget: Arc<SharedRequestBudget>,
        endpoint: String,
    ) -> Self {
        Self::with_endpoint(credentials, configuration, budget, endpoint)
    }

    fn with_endpoint(
        credentials: Arc<dyn CredentialStoring>,
        configuration: OpenAiConfiguration,
        budget: Arc<SharedRequestBudget>,
        endpoint: String,
    ) -> Self {
        let transport = ResponsesHttp::new(
            ResponsesHttpConfiguration {
                endpoint,
                first_output_timeout: Duration::from_secs(10),
                inactivity_timeout: Duration::from_secs(15),
                normal_deadline: Duration::from_secs(60),
                detailed_deadline: Duration::from_secs(120),
                max_retries: 0,
                request_starts_per_minute: 12,
            },
            budget,
            ResponsesProtocol::OpenAi,
        );
        Self {
            credentials,
            configuration,
            transport,
        }
    }
}

fn catalog_transport_error(error: reqwest::Error) -> OpenAiError {
    if error.is_timeout() {
        OpenAiError::TimedOut
    } else {
        OpenAiError::Network
    }
}

fn parse_catalog(body: &[u8]) -> Result<Vec<String>, OpenAiError> {
    #[derive(Deserialize)]
    struct Model {
        id: String,
    }
    #[derive(Deserialize)]
    struct Catalog {
        object: String,
        data: Vec<Model>,
    }

    let catalog: Catalog =
        serde_json::from_slice(body).map_err(|_| OpenAiError::MalformedCatalog)?;
    if catalog.object != "list" || catalog.data.len() > MAX_CATALOG_MODELS {
        return Err(OpenAiError::MalformedCatalog);
    }
    let mut seen = HashSet::with_capacity(catalog.data.len());
    for model in &catalog.data {
        if model.id.trim().is_empty()
            || model.id.len() > 256
            || model.id.chars().any(char::is_control)
            || !seen.insert(model.id.as_str())
        {
            return Err(OpenAiError::MalformedCatalog);
        }
    }
    Ok(catalog.data.into_iter().map(|model| model.id).collect())
}

impl LlmProviding for OpenAiResponsesProvider {
    fn stream(
        &self,
        request: LlmRequest,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        Box::pin(async move {
            let epoch = self.transport.admission_epoch()?;
            let body = OpenAiRequest::build(&self.configuration, &request)?;
            let key = load_api_key(self.credentials.clone())
                .await
                .map_err(OpenAiError::from_transport)?;
            self.transport
                .stream(epoch, &request, body, async move { Ok(key) })
        })
    }

    fn cancel_all(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(self.transport.cancel_all())
    }
}

#[derive(Serialize)]
struct OpenAiRequest<'a> {
    model: &'a str,
    instructions: &'a str,
    input: [InputMessage; 1],
    max_output_tokens: usize,
    store: bool,
    stream: bool,
}

impl OpenAiRequest<'_> {
    fn build(
        configuration: &OpenAiConfiguration,
        request: &LlmRequest,
    ) -> Result<Vec<u8>, OpenAiError> {
        if configuration.model.is_empty()
            || configuration.model.len() > 256
            || configuration.model.chars().any(char::is_control)
            || configuration.model_context_limit == 0
            || !(16..=32_768).contains(&configuration.normal_output_tokens)
            || !(16..=32_768).contains(&configuration.detailed_output_tokens)
        {
            return Err(OpenAiError::InvalidConfiguration);
        }
        let max_output_tokens = if request.detailed {
            configuration.detailed_output_tokens
        } else {
            configuration.normal_output_tokens
        };
        let text_bytes = request
            .trusted_instructions
            .len()
            .saturating_add(request.selected_context.len());
        let input_tokens = request.estimated_input_tokens.max(text_bytes.div_ceil(4));
        let image_tokens = match &request.image {
            Some(_) if !configuration.vision_supported => {
                return Err(OpenAiError::UnconfirmedVision)
            }
            Some(image) if !valid_inline_image(image) => return Err(OpenAiError::InvalidImage),
            Some(image) => image.estimated_tokens,
            None => 0,
        };
        if text_bytes > MAX_TEXT_BYTES
            || request.selected_context.trim().is_empty()
            || request.estimated_input_tokens == 0
            || input_tokens > 16_000
            || image_tokens > 8_000
            || input_tokens + image_tokens + max_output_tokens + 1_024
                > configuration.model_context_limit
        {
            return Err(OpenAiError::ContextTooLarge);
        }
        let wire = OpenAiRequest {
            model: &configuration.model,
            instructions: &request.trusted_instructions,
            input: [InputMessage::user(request, "auto")],
            max_output_tokens,
            store: false,
            stream: true,
        };
        let body = serde_json::to_vec(&wire).map_err(|_| OpenAiError::InvalidConfiguration)?;
        if body.len() > MAX_REQUEST_BYTES {
            return Err(OpenAiError::ContextTooLarge);
        }
        Ok(body)
    }
}
