use crate::credentials::{validate_credential, CredentialStoring};
use crate::jobs::{RequestJobs, RequestOutput};
use crate::oauth::OAuthError;
use crate::request::ResponsesRequest;
use crate::sse::{ResponsesStreamDecoder, SseParser};
use crate::subscription::OAuthTokenClient;
use crate::types::{
    LlmError, LlmEvent, LlmEventStream, LlmProviding, LlmRequest, SharedRequestBudget,
    XaiConfiguration, XaiError, RESPONSES_ENDPOINT,
};
use chrono::{DateTime, Utc};
use freely_diag::{
    DiagnosticField, DiagnosticLevel, DiagnosticName, DiagnosticScope, DiagnosticValue,
};
use parking_lot::Mutex;
use rand::Rng;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{timeout_at, Instant};
use url::{Host, Url};

struct StreamProgress {
    began: Instant,
    last_activity: Instant,
    has_first_output: bool,
    emitted_text: bool,
}

impl StreamProgress {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            began: now,
            last_activity: now,
            has_first_output: false,
            emitted_text: false,
        }
    }

    fn activity(&mut self) {
        self.last_activity = Instant::now();
    }

    fn text(&mut self, text: &str) {
        self.emitted_text = true;
        if !text.trim().is_empty() {
            self.has_first_output = true;
        }
    }

    fn watchdog(&self, deadline: Instant, config: &XaiConfiguration) -> (Instant, XaiError) {
        let mut result = (deadline, XaiError::DeadlineExceeded);
        if let Some(inactive) = self.last_activity.checked_add(config.inactivity_timeout) {
            if inactive < result.0 {
                result = (inactive, XaiError::InactivityTimeout);
            }
        }
        if !self.has_first_output {
            if let Some(first) = self.began.checked_add(config.first_output_timeout) {
                if first < result.0 {
                    result = (first, XaiError::FirstOutputTimeout);
                }
            }
        }
        result
    }
}

/// Persistent HTTP/2 TLS Responses API provider (`store: false`, zero cookies/caches/redirects).
pub struct XaiResponsesProvider {
    client: reqwest::Client,
    credentials: CredentialSource,
    configuration: XaiConfiguration,
    budget: Arc<SharedRequestBudget>,
    starts: Arc<Mutex<Vec<Instant>>>,
    jobs: RequestJobs,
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
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .pool_max_idle_per_host(2)
            .build()
            .expect("build rustls http2 client");
        Self {
            client,
            credentials,
            configuration,
            budget,
            starts: Arc::default(),
            jobs: RequestJobs::default(),
        }
    }

    pub fn http_error(status: u16, retry_after: Option<&str>, now: DateTime<Utc>) -> XaiError {
        match status {
            401 | 403 => XaiError::Unauthorized { status },
            429 => XaiError::RateLimited {
                retry_after: Self::parse_retry_after(retry_after, now),
            },
            500..=599 => XaiError::Server { status },
            _ => XaiError::Rejected { status },
        }
    }

    pub fn parse_retry_after(value: Option<&str>, now: DateTime<Utc>) -> Option<f64> {
        let value = value?.trim();
        if let Ok(secs) = value.parse::<f64>() {
            if secs.is_finite() && secs >= 0.0 {
                return Some(secs.min(86_400.0));
            }
            return None;
        }
        let parsed = DateTime::parse_from_rfc2822(value)
            .ok()
            .map(|dt| dt.with_timezone(&Utc))?;
        let diff = (parsed - now).num_milliseconds() as f64 / 1000.0;
        Some(diff.clamp(0.0, 86_400.0))
    }

    pub fn is_retryable(error: &XaiError) -> bool {
        matches!(
            error,
            XaiError::Server { .. }
                | XaiError::Network
                | XaiError::RateLimited { .. }
                | XaiError::FirstOutputTimeout
                | XaiError::InactivityTimeout
        )
    }

    pub fn retry_delay(failure: &XaiError, attempt: usize, jitter: f64) -> f64 {
        let base = 2.0_f64.powi(attempt as i32).min(4.0) * jitter.clamp(0.8, 1.2);
        if let XaiError::RateLimited { retry_after } = failure {
            return retry_after.unwrap_or(2.0).max(base);
        }
        base
    }

    fn redact_reqwest(err: &reqwest::Error) -> XaiError {
        if err.is_timeout() {
            XaiError::InactivityTimeout
        } else if err.is_connect() {
            XaiError::Offline
        } else {
            XaiError::Network
        }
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
            let epoch = self.jobs.admission_epoch()?;
            Self::validate_endpoint(&self.configuration.endpoint_url)?;
            let payload = ResponsesRequest::build(&request, &self.configuration)?;
            let body = serde_json::to_vec(&payload).map_err(|_| XaiError::InvalidConfiguration)?;
            let credential = match &self.credentials {
                CredentialSource::ApiKey(store) => {
                    let store = store.clone();
                    let key = tokio::task::spawn_blocking(move || store.load())
                        .await
                        .map_err(|_| XaiError::MissingCredential)?
                        .map_err(|_| XaiError::MissingCredential)?
                        .ok_or(XaiError::MissingCredential)?;
                    RequestCredential::ApiKey(
                        validate_credential(&key)
                            .map_err(|_| XaiError::MissingCredential)?
                            .to_owned(),
                    )
                }
                CredentialSource::Subscription(subscription) => {
                    if self.configuration.endpoint_url != RESPONSES_ENDPOINT {
                        return Err(XaiError::InvalidConfiguration.into());
                    }
                    RequestCredential::Subscription(subscription.clone())
                }
            };
            let job = XaiRequest {
                client: self.client.clone(),
                configuration: self.configuration.clone(),
                budget: Arc::clone(&self.budget),
                starts: Arc::clone(&self.starts),
                scope: DiagnosticScope {
                    session: request.diagnostic_session_id,
                    request: Some(request.diagnostic_request_id),
                    source: None,
                },
                detailed: request.detailed,
            };

            self.jobs.spawn(epoch, move |output| async move {
                let started = Instant::now();
                let result = tokio::select! {
                    biased;
                    _ = output.cancelled() => Err(LlmError::Cancelled),
                    result = async {
                        let bearer = credential.bearer().await?;
                        job.perform(body, &bearer, &output).await
                    } => result,
                };
                job.record_result(&result, started.elapsed());
                result
            })
        })
    }

    fn cancel_all(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(self.jobs.cancel_all())
    }
}

struct XaiRequest {
    client: reqwest::Client,
    configuration: XaiConfiguration,
    budget: Arc<SharedRequestBudget>,
    starts: Arc<Mutex<Vec<Instant>>>,
    scope: DiagnosticScope,
    detailed: bool,
}

impl XaiRequest {
    async fn perform(
        &self,
        body: Vec<u8>,
        credential: &str,
        output: &RequestOutput,
    ) -> Result<(), LlmError> {
        let config = &self.configuration;
        let limit = if self.detailed {
            config.detailed_deadline
        } else {
            config.normal_deadline
        };
        let deadline = Instant::now()
            .checked_add(limit)
            .ok_or(XaiError::InvalidConfiguration)?;
        let template = self
            .client
            .post(&config.endpoint_url)
            .bearer_auth(credential)
            .header("Content-Type", "application/json")
            .header("Accept", "text/event-stream")
            .header("Cache-Control", "no-store")
            .body(body);

        for attempt in 0..=config.max_retries {
            output.check_cancelled()?;
            let now = Instant::now();
            if now >= deadline {
                return Err(XaiError::DeadlineExceeded.into());
            }
            {
                let mut starts = self.starts.lock();
                starts
                    .retain(|time| now.saturating_duration_since(*time) < Duration::from_secs(60));
                if starts.len() >= config.request_starts_per_minute {
                    return Err(XaiError::LocalRateLimited.into());
                }
                self.budget.acquire()?;
                starts.push(now);
            }

            let mut progress = StreamProgress::new();
            freely_diag::record(
                DiagnosticName::RequestStarted,
                DiagnosticLevel::Info,
                self.scope.clone(),
                &[(DiagnosticField::Attempt, DiagnosticValue::int(attempt + 1))],
                None,
            );

            let request = template.try_clone().ok_or(XaiError::InvalidConfiguration)?;
            let err = match self.attempt(request, output, deadline, &mut progress).await {
                Ok(()) => return Ok(()),
                Err(LlmError::Xai(err)) => err,
                Err(other) => return Err(other),
            };
            if let XaiError::RateLimited { retry_after } = err {
                self.budget.backoff(retry_after.unwrap_or(2.0));
            }
            if progress.emitted_text
                || attempt == config.max_retries
                || !XaiResponsesProvider::is_retryable(&err)
            {
                return Err(err.into());
            }
            let jitter: f64 = rand::rng().random_range(0.8..=1.2);
            let delay = XaiResponsesProvider::retry_delay(&err, attempt, jitter);
            let delay_duration = Duration::from_secs_f64(delay);
            if delay_duration >= deadline.saturating_duration_since(Instant::now()) {
                return Err(err.into());
            }
            freely_diag::record(
                DiagnosticName::RequestRetry,
                DiagnosticLevel::Warning,
                self.scope.clone(),
                &[
                    (DiagnosticField::Attempt, DiagnosticValue::int(attempt + 1)),
                    (
                        DiagnosticField::DelaySeconds,
                        DiagnosticValue::number(delay),
                    ),
                    (
                        DiagnosticField::Failure,
                        DiagnosticValue::failure(LlmError::Xai(err).classified_failure()),
                    ),
                ],
                None,
            );
            output.emit(LlmEvent::RetryScheduled {
                attempt: attempt + 1,
                delay_seconds: delay,
            })?;
            tokio::time::sleep(delay_duration).await;
        }
        Ok(())
    }

    async fn attempt(
        &self,
        request: reqwest::RequestBuilder,
        output: &RequestOutput,
        deadline: Instant,
        progress: &mut StreamProgress,
    ) -> Result<(), LlmError> {
        let config = &self.configuration;
        let (limit, timeout) = progress.watchdog(deadline, config);
        let mut response = timeout_at(limit, request.send())
            .await
            .map_err(|_| timeout)?
            .map_err(|err| XaiResponsesProvider::redact_reqwest(&err))?;
        let status = response.status().as_u16();
        freely_diag::record(
            DiagnosticName::ResponseReceived,
            DiagnosticLevel::Info,
            self.scope.clone(),
            &[(DiagnosticField::HttpStatus, DiagnosticValue::int(status))],
            None,
        );
        if !response.status().is_success() {
            let retry_after = response
                .headers()
                .get("retry-after")
                .and_then(|value| value.to_str().ok());
            return Err(XaiResponsesProvider::http_error(status, retry_after, Utc::now()).into());
        }
        let valid_content_type = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("text/event-stream"));
        if !valid_content_type {
            return Err(XaiError::MalformedStream.into());
        }
        let zero_data_retention = response
            .headers()
            .get("x-zero-data-retention")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| match value.to_ascii_lowercase().as_str() {
                "true" => Some(true),
                "false" => Some(false),
                _ => None,
            });
        output.emit(LlmEvent::ProviderPrivacy {
            zero_data_retention,
        })?;

        let mut parser = SseParser::default();
        let mut decoder = ResponsesStreamDecoder::default();
        let mut total_bytes = 0;
        loop {
            let (limit, timeout) = progress.watchdog(deadline, config);
            let chunk = timeout_at(limit, response.chunk())
                .await
                .map_err(|_| timeout)?
                .map_err(|err| XaiResponsesProvider::redact_reqwest(&err))?;
            let Some(chunk) = chunk else { break };
            output.check_cancelled()?;
            for byte in chunk {
                total_bytes += 1;
                if total_bytes > 4 * 1_024 * 1_024 {
                    return Err(XaiError::MalformedStream.into());
                }
                let event = parser.append_byte(byte)?;
                if matches!(byte, b'\n' | b'\r') {
                    progress.activity();
                }
                if let Some(event) = event {
                    for decoded in decoder.decode(&event)? {
                        if let LlmEvent::TextDelta(text) = &decoded {
                            progress.text(text);
                        }
                        output.emit(decoded)?;
                    }
                    if decoder.is_terminal() {
                        return Ok(());
                    }
                }
            }
        }
        parser.finish()?;
        Err(XaiError::EarlyEof.into())
    }

    fn record_result(&self, result: &Result<(), LlmError>, elapsed: Duration) {
        let (name, level, fields) = match result {
            Ok(()) => (
                DiagnosticName::RequestFinished,
                DiagnosticLevel::Info,
                vec![],
            ),
            Err(LlmError::Cancelled) => (
                DiagnosticName::RequestCancelled,
                DiagnosticLevel::Info,
                vec![],
            ),
            Err(error) => (
                DiagnosticName::RequestFailed,
                DiagnosticLevel::Error,
                vec![(
                    DiagnosticField::Failure,
                    DiagnosticValue::failure(error.classified_failure()),
                )],
            ),
        };
        freely_diag::record(
            name,
            level,
            self.scope.clone(),
            &fields,
            Some(elapsed.as_secs_f64()),
        );
    }
}
