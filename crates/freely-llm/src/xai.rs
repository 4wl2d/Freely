//! xAI Responses with either a saved API key or a registered xAI OAuth account.

mod subscription;
#[cfg(test)]
mod tests;

use crate::credentials::{load_api_key, CredentialStoring, SecretString};
use crate::image_probe;
use crate::oauth::OAuthError;
use crate::request::ResponsesRequest;
use crate::responses_http::{self, ResponsesHttp, ResponsesHttpConfiguration, ResponsesProtocol};
use crate::types::{
    LlmError, LlmEventStream, LlmProviding, LlmRequest, SharedRequestBudget, XaiConfiguration,
    XaiError, RESPONSES_ENDPOINT,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
pub use subscription::{OAuthAuthorizationAttempt, OAuthTokenClient};
use thiserror::Error;
use url::{Host, Url};

const LANGUAGE_MODELS_ENDPOINT: &str = "https://api.x.ai/v1/language-models";
const MAX_CATALOG_BYTES: usize = 1_024 * 1_024;
const MAX_CATALOG_MODELS: usize = 2_000;

#[derive(Debug, Clone, PartialEq, Error)]
pub enum XaiCatalogError {
    #[error("The xAI model catalog requires an API-key connection.")]
    ApiKeyRequired,
    #[error("xAI returned an invalid language model catalog.")]
    MalformedCatalog,
    #[error("The xAI language model catalog request timed out.")]
    TimedOut,
    #[error(transparent)]
    Provider(#[from] XaiError),
}

/// Persistent HTTP/2 TLS Responses API provider (`store: false`, zero cookies/caches/redirects).
pub struct XaiResponsesProvider {
    credentials: CredentialSource,
    configuration: XaiConfiguration,
    transport: ResponsesHttp,
    vision_supported: bool,
}

enum CredentialSource {
    ApiKey(Arc<dyn CredentialStoring>),
    Subscription(Arc<OAuthTokenClient>),
}

enum RequestCredential {
    ApiKey(SecretString),
    Subscription(Arc<OAuthTokenClient>),
}

impl RequestCredential {
    async fn bearer(self) -> Result<SecretString, LlmError> {
        match self {
            Self::ApiKey(key) => Ok(key),
            Self::Subscription(subscription) => subscription
                .access_token()
                .await
                .map(SecretString::new)
                .map_err(|error| {
                    if error == OAuthError::Cancelled {
                        LlmError::Cancelled
                    } else {
                        error.into()
                    }
                }),
        }
    }
}

impl XaiResponsesProvider {
    pub fn new(
        credentials: Arc<dyn CredentialStoring>,
        configuration: XaiConfiguration,
        budget: Arc<SharedRequestBudget>,
    ) -> Self {
        Self::with_source(CredentialSource::ApiKey(credentials), configuration, budget)
    }

    pub(crate) fn with_image_capability(mut self, verified: bool) -> Self {
        self.vision_supported = verified;
        self
    }

    pub(crate) async fn verify_image_at(
        credentials: Arc<dyn CredentialStoring>,
        exact_model: &str,
        endpoint: &str,
        digits: [u8; image_probe::DIGIT_COUNT],
    ) -> Result<(), LlmError> {
        let mut provider = Self::new(
            credentials,
            XaiConfiguration {
                model: exact_model.to_owned(),
                endpoint_url: endpoint.to_owned(),
                normal_output_tokens: image_probe::PROBE_OUTPUT_TOKENS,
                detailed_output_tokens: image_probe::PROBE_OUTPUT_TOKENS,
                max_retries: 0,
                ..XaiConfiguration::default()
            },
            Arc::new(SharedRequestBudget::new(1)),
        );
        provider.transport.reject_refusals();
        image_probe::verify(&provider, "xai-image-input-test", digits).await
    }

    /// Explicit native OAuth connection. It never reads the optional API-key item.
    pub fn with_subscription(
        subscription: Arc<OAuthTokenClient>,
        configuration: XaiConfiguration,
        budget: Arc<SharedRequestBudget>,
    ) -> Self {
        Self::with_source(
            CredentialSource::Subscription(subscription),
            configuration,
            budget,
        )
    }

    fn with_source(
        credentials: CredentialSource,
        configuration: XaiConfiguration,
        budget: Arc<SharedRequestBudget>,
    ) -> Self {
        let transport = ResponsesHttp::new(
            ResponsesHttpConfiguration {
                endpoint: configuration.endpoint_url.clone(),
                first_output_timeout: configuration.first_output_timeout,
                inactivity_timeout: configuration.inactivity_timeout,
                normal_deadline: configuration.normal_deadline,
                detailed_deadline: configuration.detailed_deadline,
                max_retries: configuration.max_retries,
                request_starts_per_minute: configuration.request_starts_per_minute,
            },
            budget,
            ResponsesProtocol::Xai,
        );
        Self {
            credentials,
            configuration,
            transport,
            // The low-level transport also serves the original direct xAI route.
            // Desktop narrows this to the saved credential and exact model.
            vision_supported: true,
        }
    }

    /// The selected API key's text-output language model IDs in provider order.
    pub async fn models(&self) -> Result<Vec<String>, XaiCatalogError> {
        let endpoint = Url::parse(LANGUAGE_MODELS_ENDPOINT).expect("fixed xAI catalog URL");
        self.models_at(endpoint).await
    }

    async fn models_at(&self, endpoint: Url) -> Result<Vec<String>, XaiCatalogError> {
        let CredentialSource::ApiKey(credentials) = &self.credentials else {
            return Err(XaiCatalogError::ApiKeyRequired);
        };
        tokio::time::timeout(Duration::from_secs(15), async {
            let key = load_api_key(credentials.clone())
                .await
                .map_err(|_| XaiError::MissingCredential)?;
            let client = crate::http::direct_client(endpoint.scheme() == "https")
                .map_err(catalog_transport_error)?;
            let mut response = client
                .get(endpoint)
                .bearer_auth(key.as_str())
                .header(reqwest::header::ACCEPT, "application/json")
                .header(reqwest::header::CACHE_CONTROL, "no-store")
                .send()
                .await
                .map_err(catalog_transport_error)?;
            if response.status() != reqwest::StatusCode::OK {
                let retry_after = response
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|value| value.to_str().ok());
                return Err(
                    Self::http_error(response.status().as_u16(), retry_after, Utc::now()).into(),
                );
            }
            let body = crate::http::json_body(
                &mut response,
                MAX_CATALOG_BYTES,
                XaiCatalogError::MalformedCatalog,
                catalog_transport_error,
            )
            .await?;
            let models = decode_catalog(&body)?;
            if models.iter().any(|id| id.contains(key.as_str())) {
                return Err(XaiCatalogError::MalformedCatalog);
            }
            Ok(models)
        })
        .await
        .map_err(|_| XaiCatalogError::TimedOut)?
    }

    pub fn http_error(status: u16, retry_after: Option<&str>, now: DateTime<Utc>) -> XaiError {
        responses_http::http_error(status, retry_after, now)
    }

    pub fn parse_retry_after(value: Option<&str>, now: DateTime<Utc>) -> Option<f64> {
        crate::http::parse_retry_after(value, now)
    }

    pub fn is_retryable(error: &XaiError) -> bool {
        responses_http::is_retryable(error)
    }

    pub fn retry_delay(failure: &XaiError, attempt: usize, jitter: f64) -> f64 {
        responses_http::retry_delay(failure, attempt, jitter)
    }

    fn validate_endpoint(value: &str) -> Result<(), XaiError> {
        if value == RESPONSES_ENDPOINT {
            return Ok(());
        }
        // HTTP is limited to literal loopback addresses for local transport fixtures.
        let endpoint = Url::parse(value).map_err(|_| XaiError::InvalidConfiguration)?;
        let loopback = match endpoint.host() {
            Some(Host::Ipv4(address)) => address.is_loopback(),
            Some(Host::Ipv6(address)) => address.is_loopback(),
            _ => false,
        };
        if endpoint.scheme() == "http"
            && loopback
            && endpoint.username().is_empty()
            && endpoint.password().is_none()
            && endpoint.fragment().is_none()
        {
            return Ok(());
        }
        Err(XaiError::InvalidConfiguration)
    }
}

pub(crate) fn valid_model_id(id: &str) -> bool {
    id.len() <= 128 && freely_storage::valid_model_id(id)
}

fn decode_catalog(body: &[u8]) -> Result<Vec<String>, XaiCatalogError> {
    #[derive(Deserialize)]
    struct Catalog {
        models: Vec<WireModel>,
    }

    #[derive(Deserialize)]
    struct WireModel {
        id: String,
        output_modalities: Vec<String>,
    }

    let catalog: Catalog =
        serde_json::from_slice(body).map_err(|_| XaiCatalogError::MalformedCatalog)?;
    if catalog.models.len() > MAX_CATALOG_MODELS {
        return Err(XaiCatalogError::MalformedCatalog);
    }
    let mut seen = HashSet::new();
    if catalog
        .models
        .iter()
        .any(|model| !valid_model_id(&model.id) || !seen.insert(model.id.as_bytes()))
    {
        return Err(XaiCatalogError::MalformedCatalog);
    }
    Ok(catalog
        .models
        .into_iter()
        .filter(|model| {
            model
                .output_modalities
                .iter()
                .any(|modality| modality == "text")
        })
        .map(|model| model.id)
        .collect())
}

fn catalog_transport_error(error: reqwest::Error) -> XaiCatalogError {
    if error.is_timeout() {
        XaiCatalogError::TimedOut
    } else if error.is_connect() {
        XaiError::Offline.into()
    } else {
        XaiError::Network.into()
    }
}

impl LlmProviding for XaiResponsesProvider {
    fn input_token_limit(&self, detailed: bool) -> usize {
        self.configuration.token_budget().input(detailed, 0)
    }

    fn visual_input_token_limit(&self, detailed: bool) -> usize {
        self.configuration
            .token_budget()
            .input(detailed, crate::limits::IMAGE_TOKENS)
    }

    fn stream(
        &self,
        request: LlmRequest,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        Box::pin(async move {
            let epoch = self.transport.admission_epoch()?;
            if request.image.is_some() && !self.vision_supported {
                return Err(XaiError::InvalidImage.into());
            }
            Self::validate_endpoint(&self.configuration.endpoint_url)?;
            let payload = ResponsesRequest::build(&request, &self.configuration)?;
            let body = serde_json::to_vec(&payload).map_err(|_| XaiError::InvalidConfiguration)?;
            let credential = match &self.credentials {
                CredentialSource::ApiKey(store) => RequestCredential::ApiKey(
                    load_api_key(store.clone())
                        .await
                        .map_err(|_| XaiError::MissingCredential)?,
                ),
                CredentialSource::Subscription(subscription) => {
                    if self.configuration.endpoint_url != RESPONSES_ENDPOINT {
                        return Err(XaiError::InvalidConfiguration.into());
                    }
                    RequestCredential::Subscription(subscription.clone())
                }
            };
            self.transport
                .stream(epoch, &request, body, credential.bearer())
        })
    }

    fn cancel_all(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(self.transport.cancel_all())
    }
}
