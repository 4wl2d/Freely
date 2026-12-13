use crate::chatgpt_subscription::ChatGptPlanError;
use crate::credentials::{validate_credential, CredentialFilter, CredentialStoring};
use crate::jobs::{RequestJobs, RequestOutput};
use crate::openai::OpenAiError;
use crate::sse::{ResponsesStreamDecoder, SseParser};
use crate::types::{
    LlmError, LlmEvent, LlmEventStream, LlmRequest, SharedRequestBudget, UploadAdmission, XaiError,
};
use chrono::{DateTime, Utc};
use freely_diag::{
    DiagnosticField, DiagnosticLevel, DiagnosticName, DiagnosticScope, DiagnosticValue,
};
use futures_util::{stream, Stream};
use parking_lot::Mutex;
use rand::Rng;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{timeout_at, Instant};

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
    client: reqwest::Client,
    configuration: ResponsesHttpConfiguration,
    budget: Arc<SharedRequestBudget>,
    starts: Arc<Mutex<Vec<Instant>>>,
    protocol: ResponsesProtocol,
    reject_refusals: bool,
}

struct RequestBody {
    bytes: Vec<u8>,
    admission: Option<UploadAdmission>,
}

impl ResponsesHttp {
    pub(crate) fn client_and_endpoint(&self) -> (&reqwest::Client, &str) {
        (
            &self.execution.client,
            &self.execution.configuration.endpoint,
        )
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
        let client = builder.build().expect("build rustls http2 client");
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
        authenticate: impl Future<Output = Result<String, LlmError>> + Send + 'static,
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
        authenticate: impl Future<Output = Result<String, LlmError>> + Send + 'static,
        authorization_ended: impl Future<Output = ()> + Send + 'static,
        gate: impl ResponsesOutputGate,
    ) -> Result<LlmEventStream, LlmError> {
        let execution = self.execution.clone();
        let detailed = request.detailed;
        let admission = gate.upload_admission().or_else(|| {
            request
                .image
                .as_ref()
                .and_then(|image| image.admission())
                .cloned()
        });
        let max_retries = if request.image.is_some() || admission.is_some() {
            0
        } else {
            execution.configuration.max_retries
        };
        let body = RequestBody {
            bytes: body,
            admission,
        };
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
                            execution.perform(body, &bearer, detailed, max_retries, &scope, &output).await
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

pub(crate) async fn load_api_key(store: Arc<dyn CredentialStoring>) -> Result<String, XaiError> {
    let key = tokio::task::spawn_blocking(move || store.load())
        .await
        .map_err(|_| XaiError::MissingCredential)?
        .map_err(|_| XaiError::MissingCredential)?
        .ok_or(XaiError::MissingCredential)?;
    validate_credential(&key)
        .map(str::to_owned)
        .map_err(|_| XaiError::MissingCredential)
}

struct StreamProgress<'a> {
    secret: CredentialFilter<'a>,
    began: Instant,
    last_activity: Instant,
    has_first_output: bool,
    emitted_text: bool,
}

impl<'a> StreamProgress<'a> {
    fn new(credential: &'a str) -> Self {
        let now = Instant::now();
        Self {
            secret: CredentialFilter::new(credential),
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

    fn watchdog(
        &self,
        deadline: Instant,
        config: &ResponsesHttpConfiguration,
    ) -> (Instant, XaiError) {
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

pub(crate) fn parse_retry_after(value: Option<&str>, now: DateTime<Utc>) -> Option<f64> {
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

const UPLOAD_CHUNK_BYTES: usize = 16 * 1024;

fn gated_upload_chunks(
    body: Vec<u8>,
    admission: UploadAdmission,
) -> impl Stream<Item = Result<Vec<u8>, LlmError>> + Send + 'static {
    let mut offset: usize = 0;
    // Reqwest may poll the request body independently of the generation task.
    stream::iter(std::iter::from_fn(move || {
        if offset == body.len() {
            return None;
        }
        let end = offset.saturating_add(UPLOAD_CHUNK_BYTES).min(body.len());
        let chunk = admission().then(|| body[offset..end].to_vec());
        if let Some(chunk) = chunk.filter(|_| admission()) {
            offset = end;
            return Some(Ok(chunk));
        }
        offset = body.len();
        Some(Err(LlmError::Cancelled))
    }))
}

fn check_upload_admission(admission: Option<&UploadAdmission>) -> Result<(), LlmError> {
    if admission.is_some_and(|admission| !admission()) {
        return Err(LlmError::Cancelled);
    }
    Ok(())
}

impl ResponsesHttpExecution {
    async fn perform(
        &self,
        body: RequestBody,
        credential: &str,
        detailed: bool,
        max_retries: usize,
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
        let RequestBody { bytes, admission } = body;
        let admission: Option<UploadAdmission> = admission.map(|admission| {
            let request_output = RequestOutput::clone(output.output);
            Arc::new(move || admission() && request_output.check_cancelled().is_ok())
                as UploadAdmission
        });
        let template = self
            .client
            .post(&config.endpoint)
            .bearer_auth(credential)
            .header("Content-Type", "application/json")
            .header("Accept", "text/event-stream")
            .header("Cache-Control", "no-store");
        let mut template = Some(match &admission {
            Some(admission) => template
                .header(reqwest::header::CONTENT_LENGTH, bytes.len().to_string())
                .body(reqwest::Body::wrap_stream(gated_upload_chunks(
                    bytes,
                    Arc::clone(admission),
                ))),
            None => template.body(bytes),
        });

        for attempt in 0..=max_retries {
            output.check_cancelled()?;
            check_upload_admission(admission.as_ref())?;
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

            let mut progress = StreamProgress::new(credential);
            freely_diag::record(
                DiagnosticName::RequestStarted,
                DiagnosticLevel::Info,
                scope.clone(),
                &[(DiagnosticField::Attempt, DiagnosticValue::int(attempt + 1))],
                None,
            );

            let request = if admission.is_some() {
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
            if progress.emitted_text || attempt == max_retries || !is_retryable(&err) {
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
        let valid_content_type = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("text/event-stream"));
        if !valid_content_type {
            return Err(XaiError::MalformedStream.into());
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

        let mut parser = SseParser::default();
        let mut decoder = ResponsesStreamDecoder::with_refusal_rejection(self.reject_refusals);
        let mut total_bytes = 0;
        let mut answer_bytes = 0;
        loop {
            let (limit, timeout) = progress.watchdog(deadline, config);
            let chunk = timeout_at(limit, response.chunk()).await;
            if !matches!(&chunk, Ok(Ok(_))) {
                check_upload_admission(admission)?;
            }
            let chunk = chunk.map_err(|_| timeout)?.map_err(redact_reqwest)?;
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
                    let events = decoder.decode(&event)?;
                    for decoded in progress
                        .secret
                        .filter(events)
                        .map_err(|_| XaiError::MalformedStream)?
                    {
                        if let LlmEvent::TextDelta(text) = &decoded {
                            answer_bytes += text.len();
                            if answer_bytes > 128 * 1_024 {
                                return Err(XaiError::OutputBufferOverflow.into());
                            }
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

#[cfg(test)]
mod upload_tests {
    use super::*;
    use futures_util::StreamExt;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;
    use tokio::time::timeout;

    #[derive(Clone)]
    struct TextUpload(UploadAdmission);

    impl ResponsesOutputGate for TextUpload {
        fn upload_admission(&self) -> Option<UploadAdmission> {
            Some(Arc::clone(&self.0))
        }

        fn emit(&self, output: &RequestOutput, event: LlmEvent) -> Result<(), LlmError> {
            output.emit(event)
        }

        fn report_failure(&self, output: &RequestOutput, error: LlmError) {
            output.report_failure(error);
        }
    }

    #[tokio::test]
    async fn text_revoked_after_enqueue_does_not_open_a_provider_socket() {
        timeout(Duration::from_secs(3), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let http = ResponsesHttp::new(
                ResponsesHttpConfiguration {
                    endpoint: format!("http://{}/fixture", listener.local_addr().unwrap()),
                    first_output_timeout: Duration::from_secs(1),
                    inactivity_timeout: Duration::from_secs(1),
                    normal_deadline: Duration::from_secs(1),
                    detailed_deadline: Duration::from_secs(1),
                    max_retries: 0,
                    request_starts_per_minute: 12,
                },
                Arc::default(),
                ResponsesProtocol::ChatGptPlan,
            );
            let admitted = Arc::new(AtomicBool::new(true));
            let upload = Arc::clone(&admitted);
            let (started, started_receipt) = oneshot::channel();
            let (release, authorized) = oneshot::channel();
            let mut events = http
                .stream_until(
                    http.admission_epoch().unwrap(),
                    &LlmRequest::new("fixture instructions", "fixture context", 10, "fixture"),
                    b"{\"input\":\"fixture prompt\"}".to_vec(),
                    async move {
                        started.send(()).unwrap();
                        authorized.await.unwrap();
                        Ok("fixture-bearer".to_owned())
                    },
                    std::future::pending(),
                    TextUpload(Arc::new(move || upload.load(Ordering::Acquire))),
                )
                .unwrap();
            started_receipt.await.unwrap();
            admitted.store(false, Ordering::Release);
            release.send(()).unwrap();
            assert_eq!(events.recv().await, Some(Err(LlmError::Cancelled)));
            assert!(timeout(Duration::ZERO, listener.accept()).await.is_err());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn upload_aborts_if_revoked_during_chunk_copy() {
        let checks = AtomicUsize::new(0);
        let upload = gated_upload_chunks(
            vec![7; UPLOAD_CHUNK_BYTES + 1],
            Arc::new(move || checks.fetch_add(1, Ordering::Relaxed) < 3),
        );
        tokio::pin!(upload);
        assert_eq!(upload.next().await, Some(Ok(vec![7; UPLOAD_CHUNK_BYTES])),);
        assert_eq!(upload.next().await, Some(Err(LlmError::Cancelled)));
        assert!(upload.next().await.is_none());
    }

    #[tokio::test]
    async fn admitted_upload_preserves_the_exact_body() {
        let mut body = vec![7; UPLOAD_CHUNK_BYTES];
        body.extend_from_slice(&[8, 9]);
        let upload = gated_upload_chunks(body.clone(), Arc::new(|| true));
        let chunks: Vec<_> = upload.collect().await;
        let streamed = chunks
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .concat();
        assert_eq!(streamed, body);
    }
}
