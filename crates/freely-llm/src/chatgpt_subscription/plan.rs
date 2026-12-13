use super::{ChatGptAuthError, ChatGptModel, ChatGptRegistration, ChatGptSignedInAccount};
use crate::jobs::RequestOutput;
use crate::request::InputMessage;
use crate::responses_http::{
    ResponsesHttp, ResponsesHttpConfiguration, ResponsesOutputGate, ResponsesProtocol,
};
use crate::{
    LlmError, LlmEvent, LlmEventStream, LlmProviding, LlmRequest, SharedRequestBudget,
    UploadAdmission, XaiError,
};
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::sync::watch;

#[derive(Clone, Debug, PartialEq, Error)]
pub enum ChatGptPlanError {
    #[error(transparent)]
    Account(#[from] ChatGptAuthError),
    #[error("Choose a model from this ChatGPT account's current catalog.")]
    ModelUnavailable,
    #[error("The selected context exceeds the ChatGPT plan request budget.")]
    ContextTooLarge,
    #[error("Image input is unavailable for this ChatGPT plan connection.")]
    UnsupportedImage,
    #[error("The ChatGPT plan request is invalid.")]
    InvalidRequest,
    #[error("ChatGPT denied the request. Check the selected account's plan permission and model.")]
    Unauthorized { status: u16 },
    #[error("The selected ChatGPT plan connection is rate limited. Try again shortly.")]
    RateLimited { retry_after: Option<f64> },
    #[error("The ChatGPT plan service is temporarily unavailable. Any partial answer has been preserved.")]
    Unavailable { status: u16 },
    #[error("ChatGPT rejected the plan request with HTTP status {status}.")]
    Rejected { status: u16 },
    #[error("The ChatGPT plan connection was interrupted. Any partial answer has been preserved.")]
    Network,
    #[error("The selected ChatGPT plan could not be reopened. Check the saved account or sign in again.")]
    SessionUnavailable,
    #[error("The ChatGPT plan request timed out. Any partial answer has been preserved.")]
    TimedOut,
    #[error("ChatGPT returned an invalid answer stream.")]
    MalformedStream,
    #[error("The ChatGPT answer stream closed before completion.")]
    Interrupted,
    #[error("ChatGPT reported a failed generation. Any partial answer has been preserved.")]
    ProviderFailure,
    #[error("The ChatGPT answer exceeded the app's output limit.")]
    OutputTooLarge,
}

impl ChatGptPlanError {
    pub(crate) fn from_transport(error: XaiError) -> Self {
        match error {
            XaiError::MissingCredential => ChatGptAuthError::PlanApprovalRequired.into(),
            XaiError::InvalidConfiguration => Self::InvalidRequest,
            XaiError::ContextTooLarge => Self::ContextTooLarge,
            XaiError::InvalidImage => Self::UnsupportedImage,
            XaiError::Unauthorized { status } => Self::Unauthorized { status },
            XaiError::RateLimited { retry_after } => Self::RateLimited { retry_after },
            XaiError::LocalRateLimited => Self::RateLimited { retry_after: None },
            XaiError::Server { status } => Self::Unavailable { status },
            XaiError::Rejected { status } => Self::Rejected { status },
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

/// Revocable, account-specific proof. Once removed, this approval never admits again.
pub(super) struct PlanApproval {
    grant: Mutex<Option<Grant>>,
    withdrawn: watch::Sender<bool>,
    expires_at: Instant,
}

struct Grant {
    bearer: String,
    models: HashSet<String>,
}

impl PlanApproval {
    pub(super) fn new(bearer: String, expires_at: Instant) -> Self {
        Self {
            grant: Mutex::new(Some(Grant {
                bearer,
                models: HashSet::new(),
            })),
            withdrawn: watch::channel(false).0,
            expires_at,
        }
    }

    pub(super) fn withdraw(&self) {
        drop(self.grant.lock().take());
        self.withdrawn.send_replace(true);
    }

    pub(super) fn catalog_bearer(&self) -> Result<String, ChatGptAuthError> {
        Ok(self.active(&mut self.grant.lock())?.bearer.clone())
    }

    pub(super) fn record_models(&self, models: &[ChatGptModel]) -> Result<(), ChatGptAuthError> {
        let slugs = models.iter().map(|model| model.slug.clone()).collect();
        self.active(&mut self.grant.lock())?.models = slugs;
        Ok(())
    }

    fn active<'a>(&self, state: &'a mut Option<Grant>) -> Result<&'a mut Grant, ChatGptAuthError> {
        let grant = state
            .as_mut()
            .ok_or(ChatGptAuthError::PlanApprovalRequired)?;
        if Instant::now() >= self.expires_at {
            return Err(ChatGptAuthError::SessionExpired);
        }
        Ok(grant)
    }

    fn for_model<'a>(
        &self,
        state: &'a mut Option<Grant>,
        model: &str,
    ) -> Result<&'a mut Grant, ChatGptPlanError> {
        let grant = self.active(state)?;
        if !grant.models.contains(model) {
            return Err(ChatGptPlanError::ModelUnavailable);
        }
        Ok(grant)
    }

    async fn wait_for_withdrawal(self: Arc<Self>) {
        let mut signal = self.withdrawn.subscribe();
        let _ = signal.wait_for(|withdrawn| *withdrawn).await;
    }
}

#[derive(Clone)]
struct PlanOutput {
    approval: Arc<PlanApproval>,
    upload: Option<UploadAdmission>,
}

impl ResponsesOutputGate for PlanOutput {
    fn upload_admission(&self) -> Option<UploadAdmission> {
        // The HTTP client may poll the body after the generation future has
        // stopped polling. Check both owners again for every outgoing chunk.
        let approval = self.approval.clone();
        let upload = self.upload.clone();
        Some(Arc::new(move || {
            upload.as_ref().is_none_or(|admitted| admitted())
                && approval.active(&mut approval.grant.lock()).is_ok()
        }))
    }

    fn emit(&self, output: &RequestOutput, event: LlmEvent) -> Result<(), LlmError> {
        // Queue publication shares the lock with withdrawal so a ready HTTP chunk
        // cannot publish new events after the grant is removed.
        let grant = self.approval.grant.lock();
        if grant.is_none() {
            return Err(LlmError::Cancelled);
        }
        let result = output.emit(event);
        drop(grant);
        result
    }

    fn report_failure(&self, output: &RequestOutput, error: LlmError) {
        let grant = self.approval.grant.lock();
        let error = if grant.is_some() {
            error
        } else {
            LlmError::Cancelled
        };
        output.report_failure(error);
        drop(grant);
    }
}

/// One exact model selected from an approved ChatGPT account's catalog.
pub struct ChatGptPlanProvider {
    registration: ChatGptRegistration,
    approval: Arc<PlanApproval>,
    model: String,
    transport: Arc<ResponsesHttp>,
}

impl ChatGptPlanProvider {
    pub(super) fn new(
        registration: ChatGptRegistration,
        approval: Arc<PlanApproval>,
        model: &str,
        endpoint: &str,
        budget: Arc<SharedRequestBudget>,
    ) -> Result<Self, ChatGptPlanError> {
        approval.for_model(&mut approval.grant.lock(), model)?;
        Ok(Self {
            registration,
            approval,
            model: model.to_owned(),
            transport: Arc::new(ResponsesHttp::new(
                ResponsesHttpConfiguration {
                    endpoint: endpoint.to_owned(),
                    first_output_timeout: Duration::from_secs(10),
                    inactivity_timeout: Duration::from_secs(15),
                    normal_deadline: Duration::from_secs(60),
                    detailed_deadline: Duration::from_secs(120),
                    max_retries: 0,
                    request_starts_per_minute: 12,
                },
                budget,
                ResponsesProtocol::ChatGptPlan,
            )),
        })
    }

    /// Mount a renewed grant for this registration and model while retaining the
    /// existing rate window, active job registry, and cancellation barrier.
    pub fn remount(&self, account: &ChatGptSignedInAccount) -> Result<Self, ChatGptPlanError> {
        self.remount_approval(account.registration(), account.approval()?.clone())
    }

    fn remount_approval(
        &self,
        registration: &ChatGptRegistration,
        approval: Arc<PlanApproval>,
    ) -> Result<Self, ChatGptPlanError> {
        if &self.registration != registration {
            return Err(ChatGptAuthError::InvalidIdentity.into());
        }
        approval.for_model(&mut approval.grant.lock(), &self.model)?;
        Ok(Self {
            registration: self.registration.clone(),
            approval,
            model: self.model.clone(),
            transport: self.transport.clone(),
        })
    }

    /// Enqueue a checked plan request without performing network I/O here.
    pub fn start_stream(&self, request: LlmRequest) -> Result<LlmEventStream, LlmError> {
        self.start_stream_with_upload_admission(request, None)
    }

    /// Carry the owner of an IPC-backed request into its detached transport.
    /// Authorization can become closed at any point before or during upload.
    pub fn start_stream_with_upload_admission(
        &self,
        request: LlmRequest,
        upload: Option<UploadAdmission>,
    ) -> Result<LlmEventStream, LlmError> {
        self.approval
            .for_model(&mut self.approval.grant.lock(), &self.model)?;
        let epoch = self.transport.admission_epoch()?;
        let body = PlanRequest::build(&self.model, &request)?;
        let approval = self.approval.clone();
        let model = self.model.clone();
        self.transport.stream_until(
            epoch,
            &request,
            body,
            async move {
                // Recheck eligibility in the actual transport task, after queuing.
                let bearer = approval
                    .for_model(&mut approval.grant.lock(), &model)?
                    .bearer
                    .clone();
                Ok(bearer)
            },
            self.approval.clone().wait_for_withdrawal(),
            PlanOutput {
                approval: self.approval.clone(),
                upload,
            },
        )
    }
}

impl LlmProviding for ChatGptPlanProvider {
    fn stream(
        &self,
        request: LlmRequest,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        Box::pin(async move { self.start_stream(request) })
    }

    fn cancel_all(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(self.transport.cancel_all())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::RequestJobs;
    use tokio::sync::oneshot;

    #[test]
    fn remount_retains_the_transport_and_requires_the_same_registration_and_model() {
        let host = uuid::Uuid::new_v4();
        let registration =
            ChatGptRegistration::restore(host, "fixture-client", "fixture-subject").unwrap();
        let grant = |model: &str| {
            let approval = Arc::new(PlanApproval::new(
                "fixture-token".into(),
                Instant::now() + Duration::from_secs(30),
            ));
            approval
                .record_models(&[ChatGptModel {
                    slug: model.into(),
                    display_name: model.into(),
                }])
                .unwrap();
            approval
        };
        let original = ChatGptPlanProvider::new(
            registration.clone(),
            grant("exact-model"),
            "exact-model",
            "http://127.0.0.1:9/v1/responses",
            Arc::default(),
        )
        .unwrap();
        let renewed = original
            .remount_approval(&registration, grant("exact-model"))
            .unwrap();
        assert!(Arc::ptr_eq(&original.transport, &renewed.transport));
        assert!(!Arc::ptr_eq(&original.approval, &renewed.approval));
        assert!(matches!(
            original.remount_approval(&registration, grant("other-model")),
            Err(ChatGptPlanError::ModelUnavailable)
        ));
        let other = ChatGptRegistration::restore(host, "other-client", "fixture-subject").unwrap();
        assert!(matches!(
            original.remount_approval(&other, grant("exact-model")),
            Err(ChatGptPlanError::Account(ChatGptAuthError::InvalidIdentity))
        ));
    }

    #[test]
    fn plan_withdrawal_stops_pending_upload_even_if_the_relay_is_still_active() {
        let approval = Arc::new(PlanApproval::new(
            "fixture-token".into(),
            Instant::now() + Duration::from_secs(60),
        ));
        let check_upload = |upload| {
            PlanOutput {
                approval: approval.clone(),
                upload,
            }
            .upload_admission()
            .unwrap()
        };
        let relayed = check_upload(Some(Arc::new(|| true)));
        assert!(relayed());
        assert!(!check_upload(Some(Arc::new(|| false)))());
        let direct = check_upload(None);
        assert!(direct());
        approval.withdraw();
        assert!(!relayed());
        assert!(!direct());
    }

    #[tokio::test]
    async fn withdrawal_fences_prepared_events_and_errors_before_enqueue() {
        tokio::time::timeout(Duration::from_secs(5), async {
            for prepared in [
                Ok(LlmEvent::TextDelta("decoded before withdrawal".into())),
                Ok(LlmEvent::Completed),
                Err(LlmError::ChatGptPlan(ChatGptPlanError::Network)),
            ] {
                let approval = Arc::new(PlanApproval::new(
                    "fixture-token".into(),
                    Instant::now() + Duration::from_secs(60),
                ));
                let gate = PlanOutput {
                    approval: approval.clone(),
                    upload: None,
                };
                let failure_gate = gate.clone();
                let jobs = RequestJobs::default();
                let (ready, prepared_to_publish) = oneshot::channel();
                let (resume, may_publish) = oneshot::channel();
                let mut stream = jobs
                    .spawn_with_failure(
                        jobs.admission_epoch().unwrap(),
                        move |output| async move {
                            ready.send(()).unwrap();
                            may_publish.await.unwrap();
                            gate.emit(&output, prepared?)
                        },
                        move |output, error| failure_gate.report_failure(output, error),
                    )
                    .unwrap();

                prepared_to_publish.await.unwrap();
                approval.withdraw();
                resume.send(()).unwrap();

                assert_eq!(stream.recv().await, Some(Err(LlmError::Cancelled)));
                assert_eq!(stream.recv().await, None);
            }
        })
        .await
        .unwrap();
    }
}

/// ChatGPT plan usage has its own closed request shape, as documented by OpenAI.
#[derive(Serialize)]
struct PlanRequest<'a> {
    model: &'a str,
    instructions: &'a str,
    input: [InputMessage; 1],
    store: bool,
    stream: bool,
}

impl PlanRequest<'_> {
    fn build(model: &str, request: &LlmRequest) -> Result<Vec<u8>, ChatGptPlanError> {
        if request.image.is_some() {
            return Err(ChatGptPlanError::UnsupportedImage);
        }
        let text_bytes = request
            .trusted_instructions
            .len()
            .saturating_add(request.selected_context.len());
        if request.estimated_input_tokens == 0
            || request.estimated_input_tokens.max(text_bytes.div_ceil(4)) > 16_000
            || request.selected_context.trim().is_empty()
        {
            return Err(ChatGptPlanError::ContextTooLarge);
        }
        serde_json::to_vec(&PlanRequest {
            model,
            instructions: &request.trusted_instructions,
            input: [InputMessage::user(request, "auto")],
            store: false,
            stream: true,
        })
        .map_err(|_| ChatGptPlanError::InvalidRequest)
    }
}
