use crate::credentials::CredentialStoring;
use crate::oauth::OAuthError;
use crate::request::ResponsesRequest;
use crate::responses_http::{
    self, load_api_key, ResponsesHttp, ResponsesHttpConfiguration, ResponsesProtocol,
};
use crate::subscription::OAuthTokenClient;
use crate::types::{
    LlmError, LlmEventStream, LlmProviding, LlmRequest, SharedRequestBudget, XaiConfiguration,
    XaiError, RESPONSES_ENDPOINT,
};
use chrono::{DateTime, Utc};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use url::{Host, Url};

/// Persistent HTTP/2 TLS Responses API provider (`store: false`, zero cookies/caches/redirects).
pub struct XaiResponsesProvider {
    credentials: CredentialSource,
    configuration: XaiConfiguration,
    transport: ResponsesHttp,
}

enum CredentialSource {
    ApiKey(Arc<dyn CredentialStoring>),
    Subscription(Arc<OAuthTokenClient>),
}

enum RequestCredential {
    ApiKey(String),
    Subscription(Arc<OAuthTokenClient>),
}

impl RequestCredential {
    async fn bearer(self) -> Result<String, LlmError> {
        match self {
            Self::ApiKey(key) => Ok(key),
            Self::Subscription(subscription) => {
                subscription.access_token().await.map_err(|error| {
                    if error == OAuthError::Cancelled {
                        LlmError::Cancelled
                    } else {
                        error.into()
                    }
                })
            }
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
        }
    }

    pub fn http_error(status: u16, retry_after: Option<&str>, now: DateTime<Utc>) -> XaiError {
        responses_http::http_error(status, retry_after, now)
    }

    pub fn parse_retry_after(value: Option<&str>, now: DateTime<Utc>) -> Option<f64> {
        responses_http::parse_retry_after(value, now)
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

impl LlmProviding for XaiResponsesProvider {
    fn stream(
        &self,
        request: LlmRequest,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        Box::pin(async move {
            let epoch = self.transport.admission_epoch()?;
            Self::validate_endpoint(&self.configuration.endpoint_url)?;
            let payload = ResponsesRequest::build(&request, &self.configuration)?;
            let body = serde_json::to_vec(&payload).map_err(|_| XaiError::InvalidConfiguration)?;
            let credential = match &self.credentials {
                CredentialSource::ApiKey(store) => {
                    RequestCredential::ApiKey(load_api_key(store.clone()).await?)
                }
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
