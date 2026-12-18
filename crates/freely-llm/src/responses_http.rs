//! OpenAI, xAI and ChatGPT plan transports share the Responses wire format.
//! The selected protocol maps failures back to the correct user-facing route.

mod stream;
mod upload;

use crate::chatgpt_subscription::ChatGptPlanError;
use crate::credentials::SecretString;
use crate::http::{has_content_type, parse_retry_after};
use crate::jobs::{RequestJobs, RequestOutput};
use crate::openai::OpenAiError;
use crate::types::{
    LlmError, LlmEvent, LlmEventStream, LlmRequest, SharedRequestBudget, UploadAdmission, XaiError,
};
use chrono::{DateTime, Utc};
use freely_diag::{
    DiagnosticField, DiagnosticLevel, DiagnosticName, DiagnosticScope, DiagnosticValue,
};
use parking_lot::Mutex;
use rand::RngExt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use stream::StreamProgress;
use tokio::time::{timeout_at, Instant};
use upload::{check_upload_admission, RequestBody};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResponsesProtocol {
    Xai,
    OpenAi,
    ChatGptPlan,
}

impl ResponsesProtocol {
    fn scope_error(self, error: LlmError) -> LlmError {
        match (self, error) {
            (Self::OpenAi, LlmError::Xai(error)) => OpenAiError::from_transport(error).into(),
            (Self::ChatGptPlan, LlmError::Xai(error)) => {
                ChatGptPlanError::from_transport(error).into()
            }
            (_, error) => error,
        }
    }
}

#[derive(Clone)]
pub(crate) struct ResponsesHttpConfiguration {
    pub(crate) endpoint: String,
    pub(crate) first_output_timeout: Duration,
    pub(crate) inactivity_timeout: Duration,
    pub(crate) normal_deadline: Duration,
    pub(crate) detailed_deadline: Duration,
    pub(crate) max_retries: usize,
    pub(crate) request_starts_per_minute: usize,
}

pub(crate) struct ResponsesHttp {
    execution: ResponsesHttpExecution,
    jobs: RequestJobs,
}

/// Policy for event publication and any provider-specific upload admission.
pub(crate) trait ResponsesOutputGate: Clone + Send + Sync + 'static {
    fn upload_admission(&self) -> Option<UploadAdmission> {
        None
    }

    fn emit(&self, output: &RequestOutput, event: LlmEvent) -> Result<(), LlmError>;
    fn report_failure(&self, output: &RequestOutput, error: LlmError);
}

#[derive(Clone, Copy)]
struct DirectOutput;

impl ResponsesOutputGate for DirectOutput {
    fn emit(&self, output: &RequestOutput, event: LlmEvent) -> Result<(), LlmError> {
        output.emit(event)
    }

    fn report_failure(&self, output: &RequestOutput, error: LlmError) {
        output.report_failure(error);
    }
}

struct ResponsesOutput<'a, Gate> {
    output: &'a RequestOutput,
    gate: Gate,
}

impl<Gate: ResponsesOutputGate> ResponsesOutput<'_, Gate> {
    fn check_cancelled(&self) -> Result<(), LlmError> {
        self.output.check_cancelled()
    }

    fn emit(&self, event: LlmEvent) -> Result<(), LlmError> {
        self.gate.emit(self.output, event)
    }
}

#[derive(Clone)]
struct ResponsesHttpExecution {
    client: Result<reqwest::Client, XaiError>,
    configuration: ResponsesHttpConfiguration,
    budget: Arc<SharedRequestBudget>,
    starts: Arc<Mutex<Vec<Instant>>>,
    protocol: ResponsesProtocol,
    reject_refusals: bool,
}

impl ResponsesHttp {
    pub(crate) fn client_and_endpoint(&self) -> Result<(&reqwest::Client, &str), XaiError> {
        Ok((
            self.execution.client.as_ref().map_err(Clone::clone)?,
            &self.execution.configuration.endpoint,
        ))
    }

    pub(crate) fn new(
        configuration: ResponsesHttpConfiguration,
        budget: Arc<SharedRequestBudget>,
        protocol: ResponsesProtocol,
    ) -> Self {
        let mut builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            // The request owns retry policy, including one-time screen consent.
            .retry(reqwest::retry::never())
            .pool_max_idle_per_host(2);
        if protocol == ResponsesProtocol::ChatGptPlan {
            builder = builder.no_proxy();
        }
        let client = builder.build().map_err(|_| XaiError::Network);
        Self {
            execution: ResponsesHttpExecution {
                client,
                configuration,
                budget,
                starts: Arc::default(),
                protocol,
                reject_refusals: false,
            },
            jobs: RequestJobs::default(),
        }
    }

    pub(crate) fn reject_refusals(&mut self) {
        self.execution.reject_refusals = true;
    }

    pub(crate) fn admission_epoch(&self) -> Result<u64, LlmError> {
        self.jobs
            .admission_epoch()
            .map_err(|error| self.execution.protocol.scope_error(error))
    }

    pub(crate) fn stream(
        &self,
        epoch: u64,
        request: &LlmRequest,
        body: Vec<u8>,
        authenticate: impl Future<Output = Result<SecretString, LlmError>> + Send + 'static,
    ) -> Result<LlmEventStream, LlmError> {
        self.stream_until(
            epoch,
            request,
            body,
            authenticate,
            std::future::pending(),
            DirectOutput,
        )
    }

    pub(crate) fn stream_until(
        &self,
        epoch: u64,
        request: &LlmRequest,
        body: Vec<u8>,
        authenticate: impl Future<Output = Result<SecretString, LlmError>> + Send + 'static,
        authorization_ended: impl Future<Output = ()> + Send + 'static,
        gate: impl ResponsesOutputGate,
    ) -> Result<LlmEventStream, LlmError> {
        let execution = self.execution.clone();
        let detailed = request.detailed;
        let body = RequestBody::new(
            request,
            body,
            gate.upload_admission(),
            execution.configuration.max_retries,
        );
        let scope = DiagnosticScope {
            session: request.diagnostic_session_id,
            request: Some(request.diagnostic_request_id),
            source: None,
        };
        let protocol = execution.protocol;
        let failure_gate = gate.clone();
        self.jobs
            .spawn_with_failure(
                epoch,
                move |output| async move {
                    let started = Instant::now();
                    let result = tokio::select! {
                        biased;
                        _ = output.cancelled() => Err(LlmError::Cancelled),
                        _ = authorization_ended => Err(LlmError::Cancelled),
                        result = async {
                            let bearer = authenticate.await?;
                            let output = ResponsesOutput { output: &output, gate };
                            execution.perform(body, &bearer, detailed, &scope, &output).await
                        } => result,
                    }
                    .map_err(|error| protocol.scope_error(error));
                    execution.record_result(&scope, &result, started.elapsed());
                    result
                },
                move |output, error| failure_gate.report_failure(output, error),
            )
            .map_err(|error| protocol.scope_error(error))
    }

    pub(crate) async fn cancel_all(&self) {
        self.jobs.cancel_all().await;
    }
}

pub(crate) fn http_error(status: u16, retry_after: Option<&str>, now: DateTime<Utc>) -> XaiError {
    match status {
        401 | 403 => XaiError::Unauthorized { status },
        429 => XaiError::RateLimited {
            retry_after: parse_retry_after(retry_after, now),
        },
        500..=599 => XaiError::Server { status },
        _ => XaiError::Rejected { status },
    }
}

pub(crate) fn is_retryable(error: &XaiError) -> bool {
    matches!(
        error,
        XaiError::Server { .. }
            | XaiError::Network
            | XaiError::RateLimited { .. }
            | XaiError::FirstOutputTimeout
            | XaiError::InactivityTimeout
    )
}

pub(crate) fn retry_delay(failure: &XaiError, attempt: usize, jitter: f64) -> f64 {
    let base = 2.0_f64.powi(attempt as i32).min(4.0) * jitter.clamp(0.8, 1.2);
    if let XaiError::RateLimited { retry_after } = failure {
        return retry_after.unwrap_or(2.0).max(base);
    }
    base
}

fn redact_reqwest(err: reqwest::Error) -> XaiError {
    if err.is_timeout() {
        XaiError::InactivityTimeout
    } else if err.is_connect() {
        XaiError::Offline
    } else {
        XaiError::Network
    }
}

impl ResponsesHttpExecution {
    fn admit_attempt(&self, deadline: Instant) -> Result<(), XaiError> {
        let now = Instant::now();
        if now >= deadline {
            return Err(XaiError::DeadlineExceeded);
        }
        let mut starts = self.starts.lock();
        starts.retain(|time| now.saturating_duration_since(*time) < Duration::from_secs(60));
        if starts.len() >= self.configuration.request_starts_per_minute {
            return Err(XaiError::LocalRateLimited);
        }
        self.budget.acquire()?;
        starts.push(now);
        Ok(())
    }

    async fn perform(
        &self,
        body: RequestBody,
        credential: &str,
        detailed: bool,
        scope: &DiagnosticScope,
        output: &ResponsesOutput<'_, impl ResponsesOutputGate>,
    ) -> Result<(), LlmError> {
        let config = &self.configuration;
        let limit = if detailed {
            config.detailed_deadline
        } else {
            config.normal_deadline
        };
        let deadline = Instant::now()
            .checked_add(limit)
            .ok_or(XaiError::InvalidConfiguration)?;
        let template = self
            .client
            .as_ref()
            .map_err(Clone::clone)?
            .post(&config.endpoint)
            .bearer_auth(credential)
            .header("Content-Type", "application/json")
            .header("Accept", "text/event-stream")
            .header("Cache-Control", "no-store");
        let max_retries = body.max_retries;
        let (template, admission) = body.attach(template, output.output);
        let mut template = Some(template);

        for attempt in 0..=max_retries {
            output.check_cancelled()?;
            check_upload_admission(admission.as_ref())?;
            self.admit_attempt(deadline)?;
            let mut progress = StreamProgress::new(credential, self.reject_refusals);
            freely_diag::record(
                DiagnosticName::RequestStarted,
                DiagnosticLevel::Info,
                scope.clone(),
                &[(DiagnosticField::Attempt, DiagnosticValue::int(attempt + 1))],
                None,
            );

            let request = if attempt == max_retries {
                template.take()
            } else {
                template
                    .as_ref()
                    .and_then(reqwest::RequestBuilder::try_clone)
            }
            .ok_or(XaiError::InvalidConfiguration)?;
            let err = match self
                .attempt(
                    request,
                    output,
                    deadline,
                    &mut progress,
                    scope,
                    admission.as_ref(),
                )
                .await
            {
                Ok(()) => return Ok(()),
                Err(LlmError::Xai(err)) => err,
                Err(other) => return Err(other),
            };
            if let XaiError::RateLimited { retry_after } = err {
                self.budget.backoff(retry_after.unwrap_or(2.0));
            }
            if progress.emitted_text() || attempt == max_retries || !is_retryable(&err) {
                return Err(err.into());
            }
            let jitter: f64 = rand::rng().random_range(0.8..=1.2);
            let delay = retry_delay(&err, attempt, jitter);
            let delay_duration = Duration::from_secs_f64(delay);
            if delay_duration >= deadline.saturating_duration_since(Instant::now()) {
                return Err(err.into());
            }
            freely_diag::record(
                DiagnosticName::RequestRetry,
                DiagnosticLevel::Warning,
                scope.clone(),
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
        output: &ResponsesOutput<'_, impl ResponsesOutputGate>,
        deadline: Instant,
        progress: &mut StreamProgress<'_>,
        scope: &DiagnosticScope,
        admission: Option<&UploadAdmission>,
    ) -> Result<(), LlmError> {
        let config = &self.configuration;
        let (limit, timeout) = progress.watchdog(deadline, config);
        check_upload_admission(admission)?;
        let response = timeout_at(limit, request.send()).await;
        // A revoked upload surfaces as a transport error in Reqwest. Once a
        // request body has been sent, its upload deadline must not cut off
        // a valid response. The generation separately checks source scope.
        if !matches!(&response, Ok(Ok(_))) {
            check_upload_admission(admission)?;
        }
        let mut response = response.map_err(|_| timeout)?.map_err(redact_reqwest)?;
        let status = response.status().as_u16();
        freely_diag::record(
            DiagnosticName::ResponseReceived,
            DiagnosticLevel::Info,
            scope.clone(),
            &[(DiagnosticField::HttpStatus, DiagnosticValue::int(status))],
            None,
        );
        if !response.status().is_success() {
            let retry_after = response
                .headers()
                .get("retry-after")
                .and_then(|value| value.to_str().ok());
            return Err(http_error(status, retry_after, Utc::now()).into());
        }
        if !has_content_type(&response, "text/event-stream") {
            // The ChatGPT plan endpoint can return a valid event stream without
            // the SSE media type. Validate its framing on the original request.
            if self.protocol != ResponsesProtocol::ChatGptPlan || status != 200 {
                return Err(XaiError::MalformedStream.into());
            }
            progress.require_sse_fields();
        }
        if self.protocol == ResponsesProtocol::Xai {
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
        }

        loop {
            let (limit, timeout) = progress.watchdog(deadline, config);
            let chunk = timeout_at(limit, response.chunk()).await;
            if !matches!(&chunk, Ok(Ok(_))) {
                check_upload_admission(admission)?;
            }
            let chunk = chunk.map_err(|_| timeout)?.map_err(redact_reqwest)?;
            let Some(chunk) = chunk else {
                return progress.early_eof();
            };
            output.check_cancelled()?;
            if progress.consume(chunk, output)? {
                return Ok(());
            }
        }
    }

    fn record_result(
        &self,
        scope: &DiagnosticScope,
        result: &Result<(), LlmError>,
        elapsed: Duration,
    ) {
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
            scope.clone(),
            &fields,
            Some(elapsed.as_secs_f64()),
        );
    }
}
