use super::frames::{Reply, Request, TextRequest, REQUEST_BYTES, RESPONSE_BYTES};
use super::WRITE_TIMEOUT;
use crate::session_wire::{read_frame, write_frame};
use anyhow::{ensure, Context, Result};
use freely_llm::{ChatGptPlanError, LlmError, LlmEvent, LlmEventStream, LlmProviding, LlmRequest};
use parking_lot::Mutex;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;
use uuid::Uuid;

const STREAM_CAPACITY: usize = 256;
// A peer can finish an event already in flight, cancel the provider, then
// write its acknowledgement. Failure to confirm retires this pipe permanently.
const DRAIN_TIMEOUT: std::time::Duration = WRITE_TIMEOUT.saturating_mul(3);

/// The child can request one text stream and a drain. It cannot select a
/// provider, submit credentials, or change the owner's account or model.
pub struct PlanProxy {
    starts: mpsc::Sender<Request>,
    control: Arc<Control>,
}

struct Control {
    state: Mutex<State>,
    drains: watch::Sender<Option<u64>>,
    receipts: watch::Sender<Receipt>,
}

#[derive(Default)]
struct State {
    epoch: u64,
    active: Option<Active>,
    draining: bool,
    closed: bool,
}

struct Active {
    id: Uuid,
    output: Option<mpsc::Sender<Result<LlmEvent, LlmError>>>,
}

#[derive(Clone, Copy)]
enum Receipt {
    Waiting,
    Drained(u64),
    Closed,
}

async fn wait_for_drain(receipts: &mut watch::Receiver<Receipt>, epoch: u64) {
    let _ = receipts
        .wait_for(|receipt| match receipt {
            Receipt::Waiting => false,
            Receipt::Drained(drained) => *drained >= epoch,
            Receipt::Closed => true,
        })
        .await;
}

impl PlanProxy {
    /// Start reading messages after authenticating the relay and reading Ready.
    pub fn start(pipe: impl AsyncRead + AsyncWrite + Unpin + Send + 'static) -> Self {
        let (starts, queued) = mpsc::channel(1);
        let control = Arc::new(Control {
            state: Mutex::default(),
            drains: watch::channel(None).0,
            receipts: watch::channel(Receipt::Waiting).0,
        });
        tokio::spawn(run(pipe, queued, Arc::clone(&control)));
        Self { starts, control }
    }
}

impl LlmProviding for PlanProxy {
    fn stream(
        &self,
        request: LlmRequest,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        Box::pin(async move {
            let wire = TextRequest::from_request(request)?;
            let id = wire.id;
            // Preserve one slot for a typed terminal error, just like the
            // direct transport. A burst must not disable the plan route.
            let (output, events) = mpsc::channel(STREAM_CAPACITY + 1);
            let mut state = self.control.state.lock();
            if state.closed || state.draining || state.active.is_some() {
                return Err(ChatGptPlanError::SessionUnavailable.into());
            }
            let epoch = state.epoch;
            self.starts
                .try_send(Request::Start {
                    epoch,
                    request: wire,
                })
                .map_err(|_| ChatGptPlanError::SessionUnavailable)?;
            state.active = Some(Active {
                id,
                output: Some(output),
            });
            Ok(events)
        })
    }

    fn cancel_all(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            let mut receipts = self.control.receipts.subscribe();
            let epoch = {
                let mut state = self.control.state.lock();
                if state.closed {
                    return;
                }
                if !state.draining {
                    state.draining = true;
                    if let Some(active) = state.active.as_mut() {
                        active.output.take();
                    }
                    self.control.drains.send_replace(Some(state.epoch));
                }
                state.epoch
            };
            wait_for_drain(&mut receipts, epoch).await;
        })
    }
}

async fn run(
    pipe: impl AsyncRead + AsyncWrite + Unpin,
    mut queued: mpsc::Receiver<Request>,
    control: Arc<Control>,
) {
    let (mut reader, mut writer) = tokio::io::split(pipe);
    let mut drains = control.drains.subscribe();
    let outbound = async {
        let mut sent = None;
        loop {
            let drain = *drains.borrow_and_update();
            if let Some(epoch) = drain.filter(|epoch| Some(*epoch) != sent) {
                // Draining closes admission. A start still in the one-slot
                // queue belongs to this epoch and must never reach the owner.
                let _ = queued.try_recv();
                let mut receipts = control.receipts.subscribe();
                write(&mut writer, &Request::Drain { epoch }).await?;
                timeout(DRAIN_TIMEOUT, wait_for_drain(&mut receipts, epoch)).await?;
                sent = Some(epoch);
            }
            tokio::select! {
                biased;
                changed = drains.changed() => changed?,
                command = queued.recv() => {
                    let Some(Request::Start { epoch, request }) = command else {
                        return Ok(());
                    };
                    let allowed = {
                        let state = control.state.lock();
                        !state.closed
                            && !state.draining
                            && state.epoch == epoch
                            && state.active.as_ref().is_some_and(|active| active.id == request.id)
                    };
                    if allowed {
                        write(&mut writer, &Request::Start { epoch, request }).await?;
                    }
                }
            }
        }
    };
    let inbound = async {
        while let Some(reply) = read_frame::<Reply>(&mut reader, RESPONSE_BYTES).await? {
            control.apply(reply)?;
        }
        Ok(())
    };
    // Dropping the other direction is safe only here, when both pipe halves
    // will be closed and no partial frame can be interpreted by a later call.
    let _: Result<()> = tokio::select! {
        result = outbound => result,
        result = inbound => result,
    };
    let mut state = control.state.lock();
    state.closed = true;
    state.active.take();
    control.receipts.send_replace(Receipt::Closed);
}

impl Control {
    fn apply(&self, reply: Reply) -> Result<()> {
        let (epoch, id, event, terminal) = match reply {
            Reply::Ready => anyhow::bail!("unexpected private plan authentication receipt"),
            Reply::Drained { epoch } => {
                let mut state = self.state.lock();
                ensure!(
                    state.draining && state.epoch == epoch,
                    "unexpected private plan cancellation receipt"
                );
                state.epoch = epoch
                    .checked_add(1)
                    .context("private plan epoch overflow")?;
                state.draining = false;
                state.active.take();
                self.receipts.send_replace(Receipt::Drained(epoch));
                return Ok(());
            }
            Reply::Event { epoch, id, event } => {
                let terminal = event.is_terminal();
                let event = event.into_event().map_err(anyhow::Error::from)?;
                (epoch, id, Ok(event), terminal)
            }
            Reply::Failed { epoch, id, failure } => (epoch, id, Err(failure.into_error()), true),
        };
        let mut state = self.state.lock();
        ensure!(state.epoch == epoch, "unexpected private plan reply epoch");
        let draining = state.draining;
        let active = state
            .active
            .as_mut()
            .filter(|active| active.id == id)
            .context("unexpected private plan reply")?;
        if draining {
            return Ok(());
        }
        if let Some(output) = active.output.as_ref() {
            if !terminal && output.capacity() == 1 {
                let _ = output.try_send(Err(ChatGptPlanError::OutputTooLarge.into()));
                active.output.take();
                return Ok(());
            }
            match output.try_send(event) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    active.output.take();
                }
                Err(mpsc::error::TrySendError::Full(_)) => {
                    anyhow::bail!("private plan output queue is full")
                }
            }
        }
        if terminal {
            active.output.take();
        }
        Ok(())
    }
}

async fn write(writer: &mut (impl AsyncWrite + Unpin), request: &Request) -> Result<()> {
    timeout(WRITE_TIMEOUT, write_frame(writer, request, REQUEST_BYTES)).await??;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::frames::Event;
    use super::*;

    #[test]
    fn a_full_output_queue_preserves_the_plan_for_the_next_epoch() {
        let id = Uuid::new_v4();
        let (output, mut events) = mpsc::channel(STREAM_CAPACITY + 1);
        let control = Control {
            state: Mutex::new(State {
                active: Some(Active {
                    id,
                    output: Some(output),
                }),
                ..Default::default()
            }),
            drains: watch::channel(None).0,
            receipts: watch::channel(Receipt::Waiting).0,
        };
        for _ in 0..=STREAM_CAPACITY {
            control
                .apply(Reply::Event {
                    epoch: 0,
                    id,
                    event: Event::from_event(LlmEvent::TextDelta("fixture".into())).unwrap(),
                })
                .unwrap();
        }
        for _ in 0..STREAM_CAPACITY {
            assert_eq!(
                events.try_recv().unwrap(),
                Ok(LlmEvent::TextDelta("fixture".into()))
            );
        }
        assert_eq!(
            events.try_recv().unwrap(),
            Err(ChatGptPlanError::OutputTooLarge.into())
        );
        assert!(matches!(
            events.try_recv(),
            Err(mpsc::error::TryRecvError::Disconnected)
        ));

        control.state.lock().draining = true;
        control.apply(Reply::Drained { epoch: 0 }).unwrap();
        let mut state = control.state.lock();
        assert!(!state.closed);
        assert_eq!(state.epoch, 1);
        let next_id = Uuid::new_v4();
        let (output, mut next) = mpsc::channel(STREAM_CAPACITY + 1);
        state.active = Some(Active {
            id: next_id,
            output: Some(output),
        });
        drop(state);
        control
            .apply(Reply::Event {
                epoch: 1,
                id: next_id,
                event: Event::from_event(LlmEvent::Completed).unwrap(),
            })
            .unwrap();
        assert_eq!(next.try_recv().unwrap(), Ok(LlmEvent::Completed));
    }
}
