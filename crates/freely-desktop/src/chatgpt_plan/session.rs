use super::{refresh_due, DesktopChatGptPlan, DesktopChatGptPlanError};
use freely_llm::{
    ChatGptAuthError, ChatGptPlanError, ChatGptPlanProvider, ChatGptPlanStateError, LlmError,
    LlmEventStream, LlmProviding, LlmRequest, SharedRequestBudget,
};
use parking_lot::Mutex;
use std::future::{poll_fn, Future};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::task::Poll;
use tokio::sync::{watch, Mutex as AsyncMutex};
use tokio::task::JoinHandle;

/// An admitted session owns one account lease and one exact model. Renewal
/// checks its existing registration and never resolves a different answer route.
pub struct DesktopChatGptSession {
    route: Arc<SessionRoute>,
}

struct SessionRoute {
    credentials: AsyncMutex<SessionCredentials>,
    admission: Mutex<Admission>,
    revised: watch::Sender<u64>,
    renewals: AtomicU64,
    model_slug: String,
    budget: Arc<SharedRequestBudget>,
}

struct SessionCredentials {
    owner: DesktopChatGptPlan,
    catalog_ready: bool,
}

struct Admission {
    epoch: u64,
    provider: Option<Arc<ChatGptPlanProvider>>,
}

impl DesktopChatGptSession {
    pub(super) fn new(
        owner: DesktopChatGptPlan,
        model_slug: String,
        budget: Arc<SharedRequestBudget>,
        provider: ChatGptPlanProvider,
    ) -> Self {
        Self {
            route: Arc::new(SessionRoute {
                credentials: AsyncMutex::new(SessionCredentials {
                    owner,
                    catalog_ready: true,
                }),
                admission: Mutex::new(Admission {
                    epoch: 0,
                    provider: Some(Arc::new(provider)),
                }),
                revised: watch::channel(0).0,
                renewals: AtomicU64::new(0),
                model_slug,
                budget,
            }),
        }
    }
}

impl SessionRoute {
    fn check_epoch(&self, epoch: u64) -> Result<(), LlmError> {
        if self.admission.lock().epoch != epoch {
            return Err(LlmError::Cancelled);
        }
        Ok(())
    }

    async fn prepare(
        &self,
        epoch: u64,
        observed_renewals: u64,
    ) -> Result<Arc<ChatGptPlanProvider>, LlmError> {
        let mut credentials = self.credentials.lock().await;
        self.check_epoch(epoch)?;
        let plan = &credentials
            .owner
            .open
            .as_ref()
            .ok_or(ChatGptPlanError::SessionUnavailable)?
            .plan;
        if self.renewals.load(Ordering::Acquire) == observed_renewals
            && refresh_due(plan).map_err(session_error)?
        {
            credentials.catalog_ready = false;
            // Once rotation starts, finish the durable token transaction even
            // when the request stops waiting. No meeting content is sent here.
            credentials
                .owner
                .renew_if_due()
                .await
                .map_err(session_error)?;
            self.renewals.fetch_add(1, Ordering::Release);
        }
        self.check_epoch(epoch)?;
        let remount = !credentials.catalog_ready;
        if remount {
            credentials
                .owner
                .read_catalog()
                .await
                .map_err(session_error)?;
            credentials.catalog_ready = true;
        }
        let mut admission = self.admission.lock();
        if admission.epoch != epoch {
            return Err(LlmError::Cancelled);
        }
        if remount {
            admission.provider = None;
        }
        if let Some(provider) = &admission.provider {
            return Ok(provider.clone());
        }
        let provider = Arc::new(credentials.owner.client.answer_provider(
            credentials.owner.signed_in().map_err(session_error)?,
            &self.model_slug,
            self.budget.clone(),
        )?);
        admission.provider = Some(provider.clone());
        Ok(provider)
    }
}

async fn wait_for_preparation<T>(
    mut revised: watch::Receiver<u64>,
    epoch: u64,
    preparation: JoinHandle<Result<T, LlmError>>,
) -> Result<T, LlmError> {
    tokio::select! {
        biased;
        _ = revised.wait_for(|current| *current != epoch) => Err(LlmError::Cancelled),
        result = preparation => result.map_err(|_| ChatGptPlanError::SessionUnavailable)?,
    }
}

impl LlmProviding for DesktopChatGptSession {
    fn stream(
        &self,
        request: LlmRequest,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        Box::pin(async move {
            let revised = self.route.revised.subscribe();
            let epoch = *revised.borrow();
            let route = self.route.clone();
            let observed_renewals = route.renewals.load(Ordering::Acquire);
            // The answer coordinator polls the opening future under its
            // generation lock. Vault and catalog work stays on a separate task.
            let preparation =
                tokio::spawn(async move { route.prepare(epoch, observed_renewals).await });
            let provider = wait_for_preparation(revised, epoch, preparation).await?;
            let mut opening = provider.stream(request);
            poll_fn(|cx| {
                let admission = self.route.admission.lock();
                if admission.epoch != epoch {
                    return Poll::Ready(Err(LlmError::Cancelled));
                }
                opening.as_mut().poll(cx)
            })
            .await
        })
    }

    fn cancel_all(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            let prior = {
                let mut admission = self.route.admission.lock();
                admission.epoch = admission.epoch.wrapping_add(1);
                self.route.revised.send_replace(admission.epoch);
                // The next admission builds a new transport from the same
                // approved catalog. It cannot be caught in this old cleanup.
                admission.provider.take()
            };
            if let Some(prior) = prior {
                prior.cancel_all().await;
            }
        })
    }
}

fn session_error(error: DesktopChatGptPlanError) -> LlmError {
    match error {
        DesktopChatGptPlanError::Response(error) => error,
        DesktopChatGptPlanError::Provider(error) => error.into(),
        DesktopChatGptPlanError::Authentication(error)
        | DesktopChatGptPlanError::Stored(ChatGptPlanStateError::Authentication(error)) => {
            ChatGptPlanError::Account(error).into()
        }
        DesktopChatGptPlanError::SignInRequired
        | DesktopChatGptPlanError::Stored(ChatGptPlanStateError::ReauthorizationRequired) => {
            ChatGptPlanError::Account(ChatGptAuthError::SessionExpired).into()
        }
        _ => ChatGptPlanError::SessionUnavailable.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::oneshot;

    #[tokio::test]
    async fn cancellation_stops_waiting_without_aborting_the_token_transaction() {
        let (revised, prior_epoch) = watch::channel(0);
        let (finish, finishing) = oneshot::channel();
        let (committed, commit_receipt) = oneshot::channel();
        let preparation = tokio::spawn(async move {
            finishing.await.unwrap();
            let _ = committed.send(());
            Ok(42_u8)
        });
        let waiting = tokio::spawn(wait_for_preparation(prior_epoch, 0, preparation));
        revised.send_replace(1);
        assert_eq!(waiting.await.unwrap(), Err(LlmError::Cancelled));
        finish.send(()).unwrap();
        commit_receipt.await.unwrap();
    }
}
