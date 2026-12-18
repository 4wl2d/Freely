//! Start and supervise exactly one GPUI process tree. Only adoption enables
//! its command relay. Keep an uncertain Show alive until the Job is reaped.
use super::{
    transport::{
        dispatch, exchange, receive_retirement, retirement_pipe_name, BOOT, RECONNECT, RUN,
    },
    Retirement, BOOTSTRAP_TIMEOUT, COMMAND_TIMEOUT, RECONNECT_DELAY,
};
use crate::windows_app::{
    close_trace,
    display_share_control::{Command, ControlFailure, ControlRequest, Reply},
    panel_host::{accept_child, expect_frame, pipe_name, HELLO, READY},
    panel_process::PanelProcess,
    private_pipe::{private_panel_listener, random_nonce},
};
use anyhow::{Context, Result};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::windows::named_pipe::NamedPipeServer;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};
use windows::Win32::Foundation::ERROR_PIPE_NOT_CONNECTED;

const TRANSPORT_TIMEOUT: Duration = Duration::from_secs(35);

pub(super) struct ResidentPanel {
    pub(super) process: Arc<PanelProcess>,
    relay: Option<Relay>,
}

struct Relay {
    control: mpsc::Sender<ControlRequest>,
    task: JoinHandle<Result<()>>,
    retirement: oneshot::Receiver<Retirement>,
    receipt_task: JoinHandle<Result<()>>,
}

struct PreparedPanel {
    process: Arc<PanelProcess>,
    pipe: NamedPipeServer,
    retirement_pipe: NamedPipeServer,
    name: String,
}

enum RelayStart {
    Authorize,
    Ready,
    Reconnect,
}

impl PreparedPanel {
    async fn start(
        executable: &Path,
        shortcuts_available: bool,
        capture_privacy: bool,
    ) -> Result<Self> {
        let nonce = random_nonce()?;
        let name = pipe_name(&nonce);
        let mut pipe = private_panel_listener(&name)?;
        let retirement_pipe = private_panel_listener(&retirement_pipe_name(&name))?;
        close_trace::mark("owner-private-endpoint-created");
        let process = Arc::new(PanelProcess::start_resident(
            executable,
            &nonce,
            std::process::id(),
        )?);
        close_trace::mark("owner-panel-started");
        // The panel stays guarded and non-interactive until RUN is received.
        let boot = timeout(BOOTSTRAP_TIMEOUT, async {
            accept_child(&mut pipe, &process).await?;
            close_trace::mark("owner-panel-authenticated");
            expect_frame(&mut pipe, HELLO).await?;
            close_trace::mark("owner-panel-hello-received");
            pipe.write_all(&BOOT).await?;
            pipe.write_u8(u8::from(shortcuts_available)).await?;
            pipe.write_u8(u8::from(capture_privacy)).await?;
            close_trace::mark("owner-boot-sent");
            expect_frame(&mut pipe, READY).await?;
            close_trace::mark("owner-panel-ready-received");
            Ok::<_, anyhow::Error>(())
        })
        .await;
        if boot.is_err() {
            close_trace::mark("owner-bootstrap-timed-out");
        }
        let boot = boot
            .context("resident Windows panel bootstrap timed out")
            .and_then(|result| result);
        if let Err(error) = boot {
            close_trace::mark("owner-bootstrap-failed");
            if let Ok(code) = process.wait_for_exit(Duration::ZERO) {
                close_trace::panel_exit("owner-bootstrap", code);
            }
            process
                .stop_failed_bootstrap()
                .with_context(|| format!("{error:#}"))?;
            return Err(error);
        }
        Ok(Self {
            process,
            pipe,
            retirement_pipe,
            name,
        })
    }

    fn adopt(self, start: RelayStart) -> ResidentPanel {
        let (control, requests) = mpsc::channel(1);
        let (proof, retirement) = oneshot::channel();
        let child = Arc::clone(&self.process);
        let mut retirement_pipe = self.retirement_pipe;
        let receipt_task = tokio::spawn(async move {
            accept_child(&mut retirement_pipe, &child).await?;
            timeout(
                COMMAND_TIMEOUT,
                receive_retirement(&mut retirement_pipe, child.pid(), proof),
            )
            .await?
        });
        let task = tokio::spawn(serve_owner(
            self.pipe,
            self.name,
            Arc::clone(&self.process),
            requests,
            start,
        ));
        ResidentPanel {
            process: self.process,
            relay: Some(Relay {
                control,
                task,
                retirement,
                receipt_task,
            }),
        }
    }

    fn cancel(self) -> ResidentPanel {
        // No Show was dispatched, so a cold panel was still guarded.
        // Retain the Job until the owner observes its exact exit.
        drop(self.pipe);
        let _ = self.process.stop_failed_bootstrap();
        ResidentPanel {
            process: self.process,
            relay: None,
        }
    }
}

impl ResidentPanel {
    pub(super) async fn start(executable: &Path, shortcuts_available: bool) -> Result<Self> {
        Ok(PreparedPanel::start(executable, shortcuts_available, false)
            .await?
            .adopt(RelayStart::Authorize))
    }

    pub(super) fn provisional(&self) -> bool {
        self.relay.is_none()
    }

    pub(super) fn take_retirement(&mut self) -> Option<Retirement> {
        self.relay.as_mut()?.retirement.try_recv().ok()
    }

    pub(super) fn finished(&self) -> Option<u32> {
        // Keep the lease and Job if either kernel query fails or a descendant
        // remains. The owner must not stop or replace work it cannot classify.
        let code = self.process.wait_for_exit(Duration::ZERO).ok()?;
        self.process.job_empty().ok()?.then_some(code)
    }
    pub(super) async fn command(&self, command: Command, deadline_ns: Option<u64>) -> Reply {
        let Some(relay) = self.relay.as_ref().filter(|_| self.process.is_alive()) else {
            return Err(ControlFailure::Unavailable);
        };
        let Some(deadline_ns) = command_deadline(deadline_ns) else {
            return Err(ControlFailure::Unavailable);
        };
        dispatch(
            &relay.control,
            command,
            deadline_ns,
            freely_desktop::clock::now_ns(),
        )
        .await
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
        self.receipt_task.abort();
    }
}

fn command_deadline(published: Option<u64>) -> Option<u64> {
    let (deadline, now) = published.zip(freely_desktop::clock::now_ns())?;
    (deadline > now).then(|| deadline.min(now.saturating_add(COMMAND_TIMEOUT.as_nanos() as u64)))
}

async fn serve_owner(
    mut pipe: NamedPipeServer,
    name: String,
    child: Arc<PanelProcess>,
    mut requests: mpsc::Receiver<ControlRequest>,
    start: RelayStart,
) -> Result<()> {
    let mut reconnect = matches!(start, RelayStart::Reconnect);
    if matches!(start, RelayStart::Authorize) {
        // Authorize interaction only after the owner adopts the panel.
        pipe.write_all(&RUN).await?;
        close_trace::mark("owner-run-sent");
    }
    while child.is_alive() && !requests.is_closed() {
        if reconnect {
            if pipe
                .disconnect()
                .is_err_and(|error| error.raw_os_error() != Some(ERROR_PIPE_NOT_CONNECTED.0 as i32))
            {
                drop(pipe);
                pipe = open_recovery_pipe(&name, &child).await?;
            }
            let accepted = timeout(BOOTSTRAP_TIMEOUT, async {
                accept_child(&mut pipe, &child).await?;
                expect_frame(&mut pipe, RECONNECT).await?;
                pipe.write_all(&RUN).await?;
                Ok::<_, anyhow::Error>(())
            })
            .await;
            if !matches!(accepted, Ok(Ok(()))) {
                sleep(RECONNECT_DELAY).await;
                continue;
            }
        }
        match relay_requests(&mut pipe, &mut requests).await {
            Ok(()) => return Ok(()),
            Err(_) => reconnect = true,
        }
    }
    Ok(())
}

async fn open_recovery_pipe(name: &str, child: &PanelProcess) -> Result<NamedPipeServer> {
    while child.is_alive() {
        if let Ok(pipe) = private_panel_listener(name) {
            return Ok(pipe);
        }
        sleep(RECONNECT_DELAY).await;
    }
    anyhow::bail!("the resident panel exited during recovery")
}

async fn relay_requests(
    pipe: &mut (impl AsyncRead + AsyncWrite + Unpin),
    requests: &mut mpsc::Receiver<ControlRequest>,
) -> Result<()> {
    loop {
        let mut unexpected = [0];
        let request = tokio::select! {
            request = requests.recv() => request,
            // At idle any byte (including EOF) means this connection can no
            // longer be trusted. Active exchanges always drain their reply.
            _ = pipe.read(&mut unexpected) => anyhow::bail!("private resident panel link closed"),
        };
        let Some(request) = request else {
            return Ok(());
        };
        if request.pending() {
            if let Some(deadline) = request.deadline_ns {
                let reply = timeout(TRANSPORT_TIMEOUT, exchange(pipe, request.command, deadline))
                    .await
                    .context("private resident panel command timed out")??;
                let _ = request.reply.send(reply);
            }
        }
    }
}

pub(super) async fn show_cold_panel(
    panel: &mut Option<ResidentPanel>,
    executable: &Path,
    shortcuts_available: bool,
    capture_privacy: bool,
    request: Option<&ControlRequest>,
) -> Reply {
    let mut prepared = PreparedPanel::start(executable, shortcuts_available, capture_privacy)
        .await
        .map_err(|_| ControlFailure::Unavailable)?;
    if request.is_some_and(|request| !request.pending()) {
        *panel = Some(prepared.cancel());
        return Err(ControlFailure::Rejected);
    }
    let authorized = timeout(COMMAND_TIMEOUT, prepared.pipe.write_all(&RUN)).await;
    if !matches!(authorized, Ok(Ok(()))) {
        *panel = Some(prepared.cancel());
        return Err(ControlFailure::Unavailable);
    }
    let published = match request {
        Some(request) if request.pending() => request.deadline_ns,
        Some(_) => None,
        None => Command::Show.deadline(),
    };
    let Some(deadline) = command_deadline(published) else {
        *panel = Some(prepared.cancel());
        return Err(ControlFailure::Rejected);
    };
    // Once the Show write starts, do not kill the panel on an uncertain
    // result. A transport reset discards any partial or late reply.
    match timeout(
        COMMAND_TIMEOUT,
        exchange(&mut prepared.pipe, Command::Show, deadline),
    )
    .await
    {
        Ok(Ok(reply)) => {
            *panel = Some(prepared.adopt(RelayStart::Ready));
            reply
        }
        _ => {
            *panel = Some(prepared.adopt(RelayStart::Reconnect));
            Err(ControlFailure::Unavailable)
        }
    }
}
