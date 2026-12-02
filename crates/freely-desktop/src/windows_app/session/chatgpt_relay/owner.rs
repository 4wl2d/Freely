use super::super::wire::{read_frame, write_frame};
use super::frames::{Event, Failure, Reply, Request, TextRequest, REQUEST_BYTES, RESPONSE_BYTES};
use super::WRITE_TIMEOUT;
use anyhow::{ensure, Context, Result};
use freely_desktop::chatgpt_plan::DesktopChatGptSession;
use freely_llm::{
    ChatGptPlanError, LlmError, LlmEventStream, LlmProviding, LlmRequest, UploadAdmission,
};
use parking_lot::Mutex;
use std::future::{poll_fn, Future};
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;
use uuid::Uuid;

#[derive(Default)]
struct State {
    authorized: bool,
    epoch: u64,
    active: Option<Uuid>,
    stopped: Option<Uuid>,
    draining: bool,
    closed: bool,
}

#[derive(Debug, thiserror::Error)]
#[error("private plan relay retired")]
struct Retired;

/// Owned by the panel, so a visible Stop or End never waits for a pipe write.
/// Its lock orders cancellation against a poll that admits a provider request.
#[derive(Default)]
pub(in crate::windows_app::session) struct PlanAdmission {
    state: Mutex<State>,
    changed: watch::Sender<()>,
}

impl PlanAdmission {
    pub(super) fn authorize(&self) -> Result<bool> {
        let mut state = self.state.lock();
        if state.closed {
            return Ok(false);
        }
        ensure!(!state.authorized, "unexpected private plan authorization");
        state.authorized = true;
        Ok(true)
    }

    pub(in crate::windows_app::session) fn stop(&self, id: Uuid) {
        let mut state = self.state.lock();
        if !state.closed && state.active.is_none_or(|active| active == id) {
            state.stopped = Some(id);
            self.changed.send_replace(());
        }
    }

    pub(in crate::windows_app::session) fn close(&self) {
        self.state.lock().closed = true;
        self.changed.send_replace(());
    }

    pub(super) async fn wait_closed(&self) {
        let mut changed = self.changed.subscribe();
        while !self.state.lock().closed {
            let _ = changed.changed().await;
        }
    }

    fn begin(&self, epoch: u64, id: Uuid) -> Result<()> {
        let mut state = self.state.lock();
        ensure!(!state.closed, Retired);
        ensure!(
            state.authorized && state.epoch == epoch && state.active.is_none(),
            "unexpected private plan request"
        );
        state.active = Some(id);
        Ok(())
    }

    fn start_drain(&self, epoch: u64) -> Result<()> {
        let mut state = self.state.lock();
        ensure!(!state.closed, Retired);
        ensure!(
            state.authorized && !state.draining && state.epoch == epoch,
            "unexpected private plan cancellation"
        );
        state.draining = true;
        self.changed.send_replace(());
        Ok(())
    }

    fn finish_drain(&self, epoch: u64) -> Result<()> {
        let mut state = self.state.lock();
        ensure!(!state.closed, Retired);
        ensure!(
            state.draining && state.epoch == epoch,
            "unexpected private plan cancellation receipt"
        );
        state.epoch = epoch
            .checked_add(1)
            .context("private plan epoch overflow")?;
        state.draining = false;
        state.active = None;
        state.stopped = None;
        Ok(())
    }

    fn valid(state: &State, epoch: u64, id: Uuid) -> bool {
        !state.closed
            && !state.draining
            && state.epoch == epoch
            && state.active == Some(id)
            && state.stopped != Some(id)
    }

    async fn wait_cancelled(&self, epoch: u64, id: Uuid) {
        let mut changed = self.changed.subscribe();
        while Self::valid(&self.state.lock(), epoch, id) {
            let _ = changed.changed().await;
        }
    }

    fn upload(self: &Arc<Self>, epoch: u64, id: Uuid) -> UploadAdmission {
        let owner = Arc::clone(self);
        Arc::new(move || Self::valid(&owner.state.lock(), epoch, id))
    }
}

pub(super) trait RelayPlanProvider: LlmProviding {
    fn stream_admitted(
        &self,
        request: LlmRequest,
        upload: UploadAdmission,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>>;
}

impl RelayPlanProvider for DesktopChatGptSession {
    fn stream_admitted(
        &self,
        request: LlmRequest,
        upload: UploadAdmission,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        Box::pin(self.stream_with_upload_admission(request, Some(upload)))
    }
}

pub(super) async fn serve(
    pipe: impl AsyncRead + AsyncWrite + Unpin,
    admission: &Arc<PlanAdmission>,
    provider: &dyn RelayPlanProvider,
) -> Result<()> {
    let (mut reader, mut writer) = tokio::io::split(pipe);
    let (commands, mut next) = mpsc::channel(2);
    let inbound = async {
        while let Some(request) = read_frame::<Request>(&mut reader, REQUEST_BYTES).await? {
            if let Request::Drain { epoch } = &request {
                admission.start_drain(*epoch)?;
            }
            commands
                .try_send(request)
                .map_err(|_| anyhow::anyhow!("too many private plan commands"))?;
        }
        Ok(())
    };
    let relay = async {
        let mut session_id = None;
        while let Some(command) = next.recv().await {
            match command {
                Request::Start { epoch, request } => {
                    let id = request.id;
                    let request = request.into_request().map_err(anyhow::Error::from)?;
                    ensure!(
                        session_id.get_or_insert_with(|| request.session_cache_key.clone())
                            == &request.session_cache_key,
                        "the private plan request changed meeting"
                    );
                    admission.begin(epoch, id)?;
                    serve_request(&mut writer, admission, provider, epoch, request).await?;
                }
                Request::Drain { epoch } => {
                    provider.cancel_all().await;
                    // Advance before exposing the acknowledgement. A request
                    // in the new epoch may arrive as soon as it is written.
                    admission.finish_drain(epoch)?;
                    write(&mut writer, Reply::Drained { epoch }).await?;
                }
            }
        }
        Ok(())
    };
    let urgent_stop = async {
        let mut changed = admission.changed.subscribe();
        let mut cancelled = None;
        loop {
            let stopped = {
                let state = admission.state.lock();
                state.stopped.filter(|id| state.active == Some(*id))
            };
            if stopped.is_some() && stopped != cancelled {
                cancelled = stopped;
                // The answer writer may be backpressured. Cancel transport
                // even while that task finishes its already-started frame.
                provider.cancel_all().await;
            }
            if changed.changed().await.is_err() {
                return Ok(());
            }
        }
    };
    let result: Result<()> = tokio::select! {
        biased;
        _ = admission.wait_closed() => Ok(()),
        result = urgent_stop => result,
        result = inbound => result,
        result = relay => result,
    };
    let retired = admission.state.lock().closed;
    admission.close();
    // Draining inference never waits for an auth-only renewal. The existing
    // panel retirement lease tracks that preparation on the owner's runtime.
    provider.cancel_all().await;
    match result {
        Err(error)
            if error.is::<Retired>()
                || (retired
                    && error.downcast_ref::<io::Error>().is_some_and(|error| {
                        matches!(
                            error.kind(),
                            io::ErrorKind::BrokenPipe
                                | io::ErrorKind::ConnectionReset
                                | io::ErrorKind::UnexpectedEof
                        )
                    })) =>
        {
            Ok(())
        }
        result => result,
    }
}

async fn serve_request(
    writer: &mut (impl AsyncWrite + Unpin),
    admission: &Arc<PlanAdmission>,
    provider: &dyn RelayPlanProvider,
    epoch: u64,
    request: freely_llm::LlmRequest,
) -> Result<()> {
    let id = request.diagnostic_request_id;
    let result: Result<(), RelayError> = async {
        // Enqueuing the request and admitting its body are separate. The
        // detached HTTP task uses this exact owner, epoch and generation.
        let mut opening = provider.stream_admitted(request, admission.upload(epoch, id));
        let offer = poll_fn(|cx| {
            let state = admission.state.lock();
            if PlanAdmission::valid(&state, epoch, id) {
                opening.as_mut().poll(cx)
            } else {
                Poll::Ready(Err(LlmError::Cancelled))
            }
        });
        let mut stream = tokio::select! {
            biased;
            _ = admission.wait_cancelled(epoch, id) => Err(LlmError::Cancelled),
            opened = offer => opened,
        }?;
        loop {
            let next = tokio::select! {
                biased;
                _ = admission.wait_cancelled(epoch, id) => return Err(LlmError::Cancelled.into()),
                next = stream.recv() => next,
            };
            let event = Event::from_event(next.ok_or(ChatGptPlanError::Interrupted)??)?;
            if !PlanAdmission::valid(&admission.state.lock(), epoch, id) {
                return Err(LlmError::Cancelled.into());
            }
            let terminal = event.is_terminal();
            // Once a write starts, finish the frame or close the whole pipe.
            write(writer, Reply::Event { epoch, id, event }).await?;
            if terminal {
                return Ok(());
            }
        }
    }
    .await;
    match result {
        Ok(()) => Ok(()),
        Err(RelayError::Wire(error)) => Err(error),
        Err(RelayError::Plan(error)) => {
            if error == LlmError::Cancelled {
                provider.cancel_all().await;
            }
            write(
                writer,
                Reply::Failed {
                    epoch,
                    id,
                    failure: Failure::from_error(error),
                },
            )
            .await
        }
    }
}

enum RelayError {
    Plan(LlmError),
    Wire(anyhow::Error),
}

impl From<LlmError> for RelayError {
    fn from(error: LlmError) -> Self {
        Self::Plan(error)
    }
}

impl From<ChatGptPlanError> for RelayError {
    fn from(error: ChatGptPlanError) -> Self {
        Self::Plan(error.into())
    }
}

impl From<anyhow::Error> for RelayError {
    fn from(error: anyhow::Error) -> Self {
        Self::Wire(error)
    }
}

async fn write(writer: &mut (impl AsyncWrite + Unpin), reply: Reply) -> Result<()> {
    timeout(WRITE_TIMEOUT, write_frame(writer, &reply, RESPONSE_BYTES)).await??;
    Ok(())
}
