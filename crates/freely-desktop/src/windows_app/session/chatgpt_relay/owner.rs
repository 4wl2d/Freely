use super::super::wire::{read_frame, write_frame};
use super::frames::{Event, Failure, Reply, Request, TextRequest, REQUEST_BYTES, RESPONSE_BYTES};
use super::WRITE_TIMEOUT;
use anyhow::{ensure, Context, Result};
use freely_llm::{ChatGptPlanError, LlmError, LlmProviding};
use parking_lot::Mutex;
use std::future::{poll_fn, Future};
use std::task::Poll;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;
use uuid::Uuid;

#[derive(Default)]
struct State {
    epoch: u64,
    active: Option<Uuid>,
    stopped: Option<Uuid>,
    draining: bool,
    closed: bool,
}

/// Owned by the panel, so a visible Stop or End never waits for a pipe write.
/// Its lock orders cancellation against a poll that admits a provider request.
#[derive(Default)]
pub(in crate::windows_app::session) struct PlanAdmission {
    state: Mutex<State>,
    changed: watch::Sender<()>,
}

impl PlanAdmission {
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
        ensure!(
            !state.closed && state.epoch == epoch && state.active.is_none(),
            "unexpected private plan request"
        );
        state.active = Some(id);
        Ok(())
    }

    fn start_drain(&self, epoch: u64) -> Result<()> {
        let mut state = self.state.lock();
        ensure!(
            !state.closed && !state.draining && state.epoch == epoch,
            "unexpected private plan cancellation"
        );
        state.draining = true;
        self.changed.send_replace(());
        Ok(())
    }

    fn finish_drain(&self, epoch: u64) -> Result<()> {
        let mut state = self.state.lock();
        ensure!(
            !state.closed && state.draining && state.epoch == epoch,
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
}

pub(super) async fn serve(
    pipe: impl AsyncRead + AsyncWrite + Unpin,
    admission: &PlanAdmission,
    provider: &dyn LlmProviding,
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
    let result = tokio::select! {
        biased;
        _ = admission.wait_closed() => Ok(()),
        result = inbound => result,
        result = relay => result,
    };
    admission.close();
    // Draining inference never waits for an auth-only renewal. The existing
    // panel retirement lease tracks that preparation on the owner's runtime.
    provider.cancel_all().await;
    result
}

async fn serve_request(
    writer: &mut (impl AsyncWrite + Unpin),
    admission: &PlanAdmission,
    provider: &dyn LlmProviding,
    epoch: u64,
    request: freely_llm::LlmRequest,
) -> Result<()> {
    let id = request.diagnostic_request_id;
    let result: Result<(), RelayError> = async {
        let mut opening = provider.stream(request);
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
