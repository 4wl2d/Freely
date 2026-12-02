//! Profile owner that creates a GPUI panel only while it needs one.

use super::close_trace;
use super::display_share::RecoveryAction;
use super::display_share_control::{
    private_panel_listener, random_nonce, Command, ControlFailure, ControlRequest,
    DisplayShareControl, HiddenIdleStatus, Reply, Status, MAX_REPLY_BYTES,
};
use super::display_share_owner::{recovery_hotkeys, report_reply, without_owner};
use super::panel_host::{accept_child, child_arguments, connect_host, expect_frame, pipe_name};
use super::panel_host::{HELLO, READY};
use super::panel_process::PanelProcess;
use anyhow::{ensure, Context, Result};
use freely_storage::{
    DesktopSettingsStore, DisplayShareMode, DisplayShareState, DisplayShareStore, PreferencesError,
};
use std::ffi::OsString;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::windows::named_pipe::{NamedPipeClient, NamedPipeServer};
use tokio::runtime::Builder;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{interval, sleep, timeout};
use windows::Win32::Foundation::ERROR_PIPE_NOT_CONNECTED;
use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;

pub(super) const RESIDENT_FLAG: &str = "--resident-panel";
pub(super) const RETIRED_EXIT_CODE: u8 = 44;
const BOOTSTRAP_TIMEOUT: Duration = Duration::from_secs(25);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(3);
const TRANSPORT_TIMEOUT: Duration = Duration::from_secs(35);
const BOOT: [u8; 5] = *b"FPB\x01B";
const RUN: [u8; 5] = *b"FPB\x01G";
const RECONNECT: [u8; 5] = *b"FPB\x01C";
const RETIREMENT: [u8; 5] = *b"FPB\x01T";
const RETIREMENT_ACK: [u8; 5] = *b"FPB\x01A";
const RECONNECT_DELAY: Duration = Duration::from_millis(100);

pub(super) struct PanelStartup {
    pub state: DisplayShareState,
    pub shortcuts_available: bool,
    pub requests: mpsc::Receiver<ControlRequest>,
    pub ready: oneshot::Sender<()>,
    pub permit: oneshot::Receiver<()>,
    pub owner_connected: Arc<AtomicBool>,
}

struct ResidentPanel {
    process: Arc<PanelProcess>,
    relay: Option<Relay>,
}

struct Relay {
    control: mpsc::Sender<ControlRequest>,
    task: JoinHandle<Result<()>>,
    retirement: oneshot::Receiver<HiddenIdleStatus>,
    receipt_task: JoinHandle<Result<()>>,
}

struct PreparedPanel {
    process: Arc<PanelProcess>,
    pipe: NamedPipeServer,
    retirement_pipe: NamedPipeServer,
    name: String,
}

struct RetiredPanel {
    proof: Option<HiddenIdleStatus>,
}

enum RelayStart {
    Authorize,
    Ready,
    Reconnect,
}

impl PreparedPanel {
    async fn start(executable: &Path, shortcuts_available: bool) -> Result<Self> {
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
    fn finished(&self) -> Option<u32> {
        // Keep the lease and Job if either kernel query fails or a descendant
        // remains. The owner must not stop or replace work it cannot classify.
        let code = self.process.wait_for_exit(Duration::ZERO).ok()?;
        self.process.job_empty().ok()?.then_some(code)
    }

    async fn command(&self, command: Command, deadline_ns: Option<u64>) -> Reply {
        let Some(relay) = self.relay.as_ref().filter(|_| self.process.is_alive()) else {
            return Err(ControlFailure::Unavailable);
        };
        let Some(deadline_ns) = command_deadline(deadline_ns) else {
            return Err(ControlFailure::Unavailable);
        };
        let (reply, wait) = oneshot::channel();
        match relay.control.try_send(ControlRequest {
            command,
            reply,
            deadline_ns: Some(deadline_ns),
        }) {
            Ok(()) => match timeout(COMMAND_TIMEOUT, wait).await {
                Ok(Ok(reply)) => reply,
                _ => Err(ControlFailure::Unavailable),
            },
            Err(mpsc::error::TrySendError::Full(_)) => Err(ControlFailure::Busy),
            Err(mpsc::error::TrySendError::Closed(_)) => Err(ControlFailure::Unavailable),
        }
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
        self.receipt_task.abort();
    }
}

fn retirement_pipe_name(panel_pipe: &str) -> String {
    format!("{panel_pipe}.retirement")
}

async fn receive_retirement(
    pipe: &mut (impl AsyncRead + AsyncWrite + Unpin),
    panel_pid: u32,
    saved: oneshot::Sender<HiddenIdleStatus>,
) -> Result<()> {
    expect_frame(pipe, RETIREMENT).await?;
    let length = usize::from(pipe.read_u16_le().await?);
    ensure!(
        (1..=MAX_REPLY_BYTES).contains(&length),
        "invalid resident retirement receipt size"
    );
    let mut bytes = [0; MAX_REPLY_BYTES];
    pipe.read_exact(&mut bytes[..length]).await?;
    let proof: HiddenIdleStatus = serde_json::from_slice(&bytes[..length])?;
    ensure!(
        proof.owner_pid == panel_pid
            && proof.hide_generation > 0
            && proof.verified_at_ns.is_some_and(|timestamp| timestamp > 0),
        "invalid resident retirement receipt"
    );
    saved
        .send(proof)
        .map_err(|_| anyhow::anyhow!("resident owner stopped before saving retirement"))?;
    pipe.write_all(&RETIREMENT_ACK).await?;
    Ok(())
}

async fn send_retirement(
    pipe: &mut (impl AsyncRead + AsyncWrite + Unpin),
    proof: HiddenIdleStatus,
) -> Result<()> {
    let bytes = serde_json::to_vec(&proof)?;
    ensure!(
        bytes.len() <= MAX_REPLY_BYTES,
        "resident retirement receipt is too large"
    );
    pipe.write_all(&RETIREMENT).await?;
    pipe.write_u16_le(bytes.len() as u16).await?;
    pipe.write_all(&bytes).await?;
    expect_frame(pipe, RETIREMENT_ACK).await
}

fn command_deadline(published: Option<u64>) -> Option<u64> {
    let (deadline, now) = published.zip(freely_desktop::scene_trace::clock_ns())?;
    (deadline > now).then(|| deadline.min(now.saturating_add(COMMAND_TIMEOUT.as_nanos() as u64)))
}

async fn exchange(
    pipe: &mut (impl AsyncRead + AsyncWrite + Unpin),
    command: Command,
    deadline: u64,
) -> Result<Reply> {
    pipe.write_all(&command.frame()).await?;
    pipe.write_u64_le(deadline).await?;
    let length = usize::from(pipe.read_u16_le().await?);
    ensure!(
        (1..=MAX_REPLY_BYTES).contains(&length),
        "invalid panel reply"
    );
    let mut bytes = [0; MAX_REPLY_BYTES];
    pipe.read_exact(&mut bytes[..length]).await?;
    Ok(serde_json::from_slice(&bytes[..length])?)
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Startup {
    Ordinary,
    ExplicitOwner,
    Show,
}

pub(super) fn launch() -> Result<()> {
    open_owner(Startup::Ordinary)
}

pub(super) fn run_owner(extra: Option<OsString>) -> Result<()> {
    ensure!(extra.is_none(), "--resident-panel takes no arguments");
    open_owner(Startup::ExplicitOwner)
}

fn open_owner(startup: Startup) -> Result<()> {
    close_trace::start_for_resident_smoke(close_trace::Role::Owner);
    let directory = DesktopSettingsStore::default_directory()?;
    let owner = match DisplayShareStore::open(&directory) {
        Ok(owner) => owner,
        Err(PreferencesError::SettingsInUse) if startup == Startup::Ordinary => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    run(&directory, owner, startup)
}

pub(super) fn show_after_unlock(directory: &Path, owner: DisplayShareStore) -> Result<()> {
    if owner.mode() != DisplayShareMode::AwaitingShow {
        return report_reply(Err(ControlFailure::Rejected));
    }
    close_trace::start_for_resident_smoke(close_trace::Role::Owner);
    run(directory, owner, Startup::Show)
}

fn run(directory: &Path, owner: DisplayShareStore, startup: Startup) -> Result<()> {
    close_trace::mark("owner-profile-lease-acquired");
    super::session::grok_workspace::reclaim(directory, None);
    let executable = std::env::current_exe()?.canonicalize()?;
    let _image = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .open(&executable)?;
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let (mut control, mut requests) =
        DisplayShareControl::bind(directory, owner, runtime.handle())?;
    close_trace::mark("owner-public-endpoint-bound");
    let (hotkeys, keys) = recovery_hotkeys();
    runtime.block_on(async {
        let mut keys = keys;
        let mut requests_open = true;
        let mut retired = None;
        let mut observed_status = [false; 2];
        let shortcuts_available = || hotkeys.as_ref().is_some_and(|hotkeys| hotkeys.is_active());
        let mut panel = None;
        let mut canceled_startup_show = None;
        if startup == Startup::Show {
            let reply = wait_for_panel_start(
                show_cold_panel(&mut panel, &executable, shortcuts_available(), None),
                &mut requests,
                &mut requests_open,
            )
            .await;
            if let Err(failure) = reply {
                match &panel {
                    None => return report_reply(Err(failure)),
                    Some(panel) if panel.relay.is_none() => canceled_startup_show = Some(failure),
                    Some(_) => {
                        // The Show may already be visible. Keep its owner and Job alive.
                        if let Err(error) = report_reply(Err(failure)) {
                            eprintln!("{error:#}");
                        }
                    }
                }
            }
        } else if control.store().mode() == DisplayShareMode::Inactive {
            let prepared = wait_for_panel_start(
                PreparedPanel::start(&executable, shortcuts_available()),
                &mut requests,
                &mut requests_open,
            )
            .await
            .inspect_err(|error| {
                if startup == Startup::Ordinary {
                    // The guarded panel never received RUN and the inactive lease is still held.
                    super::show_startup_error(error);
                }
            })?;
            panel = Some(prepared.adopt(RelayStart::Authorize));
        }
        let mut reap = interval(Duration::from_millis(100));
        loop {
            ensure!(
                requests_open || keys.is_some() || panel.is_some(),
                "resident owner has no recovery channel"
            );
            let request = tokio::select! {
                request = requests.recv(), if requests_open => {
                    // Losing the endpoint must never stop a live child.
                    requests_open = request.is_some();
                    request
                }
                action = async {
                    match keys.as_mut() {
                        Some(keys) => keys.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if action.is_none() {
                        keys = None;
                    }
                    if let Some(action) = action {
                        let command = match action {
                            RecoveryAction::Unlock => Command::Unlock,
                            RecoveryAction::Show => Command::Show,
                        };
                        let cold_show = command == Command::Show && panel.is_none()
                            && control.store().mode() == DisplayShareMode::AwaitingShow;
                        let operation = apply_command(&mut control, &mut panel, &executable,
                            shortcuts_available(), &mut retired, command, None);
                        if cold_show {
                            let _ = wait_for_panel_start(operation, &mut requests, &mut requests_open).await;
                        } else {
                            let _ = operation.await;
                        }
                    }
                    None
                }
                _ = reap.tick(), if panel.is_some() => {
                    if let Some(code) = panel.as_ref().and_then(ResidentPanel::finished) {
                        close_trace::panel_exit("owner-reaped", code);
                        let mut exited = panel.take().context("resident panel disappeared")?;
                        super::session::grok_workspace::reclaim(directory, Some(exited.process.process_handle()));
                        control.store_mut().reload()?;
                        close_trace::mark("owner-profile-reloaded");
                        if exited.relay.is_none() {
                            ensure!(control.store().mode() == DisplayShareMode::AwaitingShow,
                                "the provisional panel changed display-sharing mode");
                            if let Some(failure) = canceled_startup_show.take() {
                                return report_reply(Err(failure));
                            }
                        } else if code == u32::from(RETIRED_EXIT_CODE) {
                            ensure!(control.store().mode() == DisplayShareMode::Active,
                                "the panel retired without an active display-sharing lock");
                            // The exact panel exited and its Job was empty before we kept proof.
                            retired = Some(RetiredPanel {
                                proof: exited.relay.as_mut().and_then(|relay| relay.retirement.try_recv().ok()),
                            });
                        } else {
                            ensure!(code == 0, "the resident panel exited with status {code}");
                            return Ok(());
                        }
                    }
                    None
                }
            };
            if let Some(request) = request.filter(ControlRequest::pending) {
                let reply = apply_command(
                    &mut control,
                    &mut panel,
                    &executable,
                    shortcuts_available(),
                    &mut retired,
                    request.command,
                    Some(&request),
                )
                .await;
                if request.command == Command::Status {
                    let returned = reply.is_ok();
                    if !std::mem::replace(&mut observed_status[returned as usize], true) {
                        close_trace::mark(if returned {
                            "owner-status-returned"
                        } else {
                            "owner-status-failed"
                        });
                    }
                }
                let _ = request.reply.send(reply);
            }
        }
    })
}

async fn wait_for_panel_start<T>(
    start: impl std::future::Future<Output = T>,
    requests: &mut mpsc::Receiver<ControlRequest>,
    requests_open: &mut bool,
) -> T {
    tokio::pin!(start);
    loop {
        tokio::select! {
            biased;
            result = &mut start => return result,
            request = requests.recv(), if *requests_open => {
                if let Some(request) = request {
                    let _ = request.reply.send(Err(ControlFailure::Busy));
                } else {
                    *requests_open = false;
                }
            }
        }
    }
}

async fn apply_command(
    control: &mut DisplayShareControl,
    panel: &mut Option<ResidentPanel>,
    executable: &Path,
    shortcuts_available: bool,
    retired: &mut Option<RetiredPanel>,
    command: Command,
    request: Option<&ControlRequest>,
) -> Reply {
    if command == Command::Show && panel.is_none() {
        if control.store().mode() != DisplayShareMode::AwaitingShow {
            return Err(ControlFailure::Rejected);
        }
        *retired = None;
        return show_cold_panel(panel, executable, shortcuts_available, request).await;
    }
    if let Some(panel) = panel {
        if request.is_some_and(|request| !request.pending()) {
            return Err(ControlFailure::Rejected);
        }
        let deadline = match request {
            Some(request) => request.deadline_ns,
            None => command.deadline(),
        };
        let reply = panel.command(command, deadline).await;
        if command != Command::HiddenIdleStatus {
            return reply;
        }
        let mut status = match reply {
            // The exact panel can be exiting while its Job is still live.
            Err(ControlFailure::Unavailable) => return Err(ControlFailure::Busy),
            reply => reply?,
        };
        let proof = status
            .hidden_idle
            .as_mut()
            .filter(|proof| proof.owner_pid == panel.process.pid())
            .ok_or(ControlFailure::Unavailable)?;
        proof.owner_pid = std::process::id();
        // The audit must wait for the exact child and its Job to finish.
        status.ready = false;
        return Ok(status);
    }
    if command == Command::HiddenIdleStatus
        && control.store().mode() == DisplayShareMode::AwaitingShow
    {
        return Err(ControlFailure::Busy);
    }
    if let Some(retired) = retired.as_ref().filter(|_| {
        control.store().mode() == DisplayShareMode::Active
            && matches!(command, Command::Status | Command::HiddenIdleStatus)
    }) {
        return retired.status(command);
    }
    let reply = without_owner(command, control.store_mut());
    if command == Command::Unlock && reply.is_ok() {
        *retired = None;
    }
    reply
}

impl RetiredPanel {
    fn status(&self, command: Command) -> Reply {
        let hidden_idle = if command == Command::HiddenIdleStatus {
            let mut proof = self.proof.ok_or(ControlFailure::Unavailable)?;
            proof.owner_pid = std::process::id();
            Some(proof)
        } else {
            None
        };
        Ok(Status {
            active: true,
            ready: true,
            mode: DisplayShareMode::Active,
            reason: None,
            visible_windows: 0,
            hidden_idle,
        })
    }
}

async fn show_cold_panel(
    panel: &mut Option<ResidentPanel>,
    executable: &Path,
    shortcuts_available: bool,
    request: Option<&ControlRequest>,
) -> Reply {
    let mut prepared = PreparedPanel::start(executable, shortcuts_available)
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

pub(super) fn run_child(args: impl Iterator<Item = OsString>) -> Result<bool> {
    close_trace::start_for_resident_smoke(close_trace::Role::Panel);
    let (nonce, parent_pid) = child_arguments(args)?;
    close_trace::mark("panel-bootstrap-arguments-valid");
    let name = pipe_name(&nonce);
    let retirement_name = retirement_pipe_name(&name);
    let runtime = Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?;
    let (pipe, shortcuts_available) = runtime.block_on(async {
        timeout(BOOTSTRAP_TIMEOUT, async {
            let mut pipe = connect_host(&name, parent_pid).await?;
            close_trace::mark("panel-owner-authenticated");
            pipe.write_all(&HELLO).await?;
            expect_frame(&mut pipe, BOOT).await?;
            let shortcuts = pipe.read_u8().await?;
            ensure!(shortcuts <= 1, "invalid recovery shortcut state");
            close_trace::mark("panel-boot-received");
            Ok::<_, anyhow::Error>((pipe, shortcuts == 1))
        })
        .await
        .context("waiting for the resident Windows owner")?
    })?;
    let directory = DesktopSettingsStore::default_directory()?;
    let state = DisplayShareState::load(&directory)?;
    close_trace::mark("panel-profile-state-loaded");
    let (commands, requests) = mpsc::channel(1);
    let (ready, wait_ready) = oneshot::channel();
    let (allow_run, permit) = oneshot::channel();
    let owner_connected = Arc::new(AtomicBool::new(false));
    let link = Arc::clone(&owner_connected);
    let _relay = runtime.spawn(serve_panel(
        pipe, name, parent_pid, commands, wait_ready, allow_run, link,
    ));
    let proof = super::run_resident_panel(
        &directory,
        PanelStartup {
            state,
            shortcuts_available,
            requests,
            ready,
            permit,
            owner_connected,
        },
    )?;
    let Some(proof) = proof else {
        return Ok(false);
    };
    let delivered = runtime.block_on(async {
        timeout(COMMAND_TIMEOUT, async {
            let mut pipe = connect_host(&retirement_name, parent_pid).await?;
            send_retirement(&mut pipe, proof).await
        })
        .await
    });
    if !matches!(delivered, Ok(Ok(()))) {
        close_trace::mark("panel-retirement-proof-unavailable");
    }
    Ok(true)
}

async fn serve_panel(
    mut pipe: NamedPipeClient,
    name: String,
    parent_pid: u32,
    commands: mpsc::Sender<ControlRequest>,
    ready: oneshot::Receiver<()>,
    allow_run: oneshot::Sender<()>,
    owner_connected: Arc<AtomicBool>,
) -> Result<()> {
    ready.await?;
    pipe.write_all(&READY).await?;
    close_trace::mark("panel-ready-sent");
    expect_frame(&mut pipe, RUN).await?;
    close_trace::mark("panel-run-received");
    owner_connected.store(true, Ordering::Release);
    allow_run
        .send(())
        .map_err(|_| anyhow::anyhow!("the resident panel has already closed"))?;
    loop {
        let result =
            serve_panel_commands(&mut pipe, &commands, freely_desktop::scene_trace::clock_ns).await;
        owner_connected.store(false, Ordering::Release);
        if result.is_ok() {
            return Ok(());
        }
        drop(pipe);
        let Some(recovered) = reconnect_panel(&name, parent_pid, &commands).await else {
            return Ok(());
        };
        pipe = recovered;
        owner_connected.store(true, Ordering::Release);
    }
}

async fn reconnect_panel(
    name: &str,
    parent_pid: u32,
    commands: &mpsc::Sender<ControlRequest>,
) -> Option<NamedPipeClient> {
    loop {
        let result = tokio::select! {
            _ = commands.closed() => return None,
            result = timeout(BOOTSTRAP_TIMEOUT, async {
                let mut pipe = connect_host(name, parent_pid).await?;
                pipe.write_all(&RECONNECT).await?;
                expect_frame(&mut pipe, RUN).await?;
                Ok::<_, anyhow::Error>(pipe)
            }) => result,
        };
        if let Ok(Ok(pipe)) = result {
            return Some(pipe);
        }
        sleep(RECONNECT_DELAY).await;
    }
}

async fn serve_panel_commands(
    pipe: &mut (impl AsyncRead + AsyncWrite + Unpin),
    commands: &mpsc::Sender<ControlRequest>,
    clock_ns: fn() -> Option<u64>,
) -> Result<()> {
    loop {
        let mut frame = [0; 5];
        tokio::select! {
            _ = commands.closed() => return Ok(()),
            result = pipe.read_exact(&mut frame) => result?,
        };
        let command = Command::from_frame(frame)?;
        let deadline_ns = pipe.read_u64_le().await?;
        let mut unexpected = [0];
        let reply = tokio::select! {
            _ = pipe.read(&mut unexpected) => anyhow::bail!("private resident owner link closed"),
            reply = foreground_reply(commands, command, deadline_ns, clock_ns()) => reply,
        };
        let bytes = serde_json::to_vec(&reply)?;
        ensure!(
            bytes.len() <= MAX_REPLY_BYTES,
            "resident panel response is too large"
        );
        pipe.write_u16_le(bytes.len() as u16).await?;
        pipe.write_all(&bytes).await?;
    }
}

async fn foreground_reply(
    commands: &mpsc::Sender<ControlRequest>,
    command: Command,
    deadline_ns: u64,
    now: Option<u64>,
) -> Reply {
    let Some(now) = now.filter(|now| *now < deadline_ns) else {
        return Err(ControlFailure::Unavailable);
    };
    let (reply, response) = oneshot::channel();
    match commands.try_send(ControlRequest {
        command,
        reply,
        deadline_ns: Some(deadline_ns),
    }) {
        Ok(()) => match timeout(Duration::from_nanos(deadline_ns - now), response).await {
            Ok(Ok(reply)) => reply,
            _ => Err(ControlFailure::Unavailable),
        },
        Err(mpsc::error::TrySendError::Full(_)) => Err(ControlFailure::Busy),
        Err(mpsc::error::TrySendError::Closed(_)) => Err(ControlFailure::Unavailable),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    #[tokio::test]
    async fn resident_audit_waits_between_unlock_and_show() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = DisplayShareStore::open(directory.path()).unwrap();
        assert!(store.begin().unwrap());
        let (mut control, _requests) =
            DisplayShareControl::bind(directory.path(), store, &tokio::runtime::Handle::current())
                .unwrap();
        let executable = std::env::current_exe().unwrap();
        let mut panel = None;
        let mut retired = None;
        let status = apply_command(
            &mut control,
            &mut panel,
            &executable,
            false,
            &mut retired,
            Command::HiddenIdleStatus,
            None,
        )
        .await;
        assert_eq!(status, Err(ControlFailure::Unavailable));

        retired = Some(RetiredPanel {
            proof: Some(HiddenIdleStatus {
                owner_pid: 123,
                capture_end_tick: Some(7_000),
                hide_generation: 1,
                verified_at_ns: Some(8_000_000_000),
            }),
        });
        let unlocked = apply_command(
            &mut control,
            &mut panel,
            &executable,
            false,
            &mut retired,
            Command::Unlock,
            None,
        )
        .await
        .unwrap();
        assert_eq!(unlocked.mode, DisplayShareMode::AwaitingShow);
        assert!(retired.is_none());
        let status = apply_command(
            &mut control,
            &mut panel,
            &executable,
            false,
            &mut retired,
            Command::HiddenIdleStatus,
            None,
        )
        .await;
        assert_eq!(status, Err(ControlFailure::Busy));
    }

    #[tokio::test]
    async fn hotkey_show_returns_busy_while_its_cold_panel_is_starting() {
        let (request, mut requests) = mpsc::channel(1);
        let (finish_show, show_result) = oneshot::channel::<Result<(), ControlFailure>>();
        let mut requests_open = true;
        let show = wait_for_panel_start(
            async { show_result.await.unwrap() },
            &mut requests,
            &mut requests_open,
        );
        let observer = async {
            let (reply, status) = oneshot::channel();
            let sent = request
                .send(ControlRequest {
                    command: Command::HiddenIdleStatus,
                    reply,
                    deadline_ns: None,
                })
                .await;
            assert!(sent.is_ok());
            assert_eq!(status.await.unwrap(), Err(ControlFailure::Busy));
            finish_show.send(Err(ControlFailure::Rejected)).unwrap();
        };
        let (result, ()) = timeout(COMMAND_TIMEOUT, async { tokio::join!(show, observer) })
            .await
            .unwrap();
        assert_eq!(result, Err(ControlFailure::Rejected));
    }

    #[tokio::test]
    async fn panel_waits_for_owner_to_store_the_original_retirement_proof() {
        let (mut owner, mut panel) = duplex(512);
        let (saved, mut proof_in_owner) = oneshot::channel();
        let original = HiddenIdleStatus {
            owner_pid: 123,
            capture_end_tick: Some(7_000),
            hide_generation: 2,
            verified_at_ns: Some(8_000_000_000),
        };
        let receive = receive_retirement(&mut owner, original.owner_pid, saved);
        let retire = async {
            send_retirement(&mut panel, original).await.unwrap();
            assert_eq!(proof_in_owner.try_recv().unwrap(), original);
        };
        let (received, ()) = tokio::join!(receive, retire);
        received.unwrap();
    }

    #[tokio::test]
    async fn owner_does_not_acknowledge_missing_native_timestamp_or_wrong_panel() {
        let original = HiddenIdleStatus {
            owner_pid: 123,
            capture_end_tick: None,
            hide_generation: 1,
            verified_at_ns: Some(5_000),
        };
        for proof in [
            HiddenIdleStatus {
                verified_at_ns: None,
                ..original
            },
            HiddenIdleStatus {
                owner_pid: 321,
                ..original
            },
        ] {
            let (mut owner, mut panel) = duplex(512);
            let (saved, proof_in_owner) = oneshot::channel();
            let receive =
                async move { receive_retirement(&mut owner, original.owner_pid, saved).await };
            let (received, sent) = tokio::join!(receive, send_retirement(&mut panel, proof));
            assert!(received.is_err());
            assert!(sent.is_err());
            assert!(proof_in_owner.await.is_err());
        }
    }

    #[test]
    fn retired_status_preserves_a_missing_capture_end_and_withholds_missing_proof() {
        let original = HiddenIdleStatus {
            owner_pid: 123,
            capture_end_tick: None,
            hide_generation: 1,
            verified_at_ns: Some(5_000),
        };
        let retired = RetiredPanel {
            proof: Some(original),
        };
        let status = retired.status(Command::HiddenIdleStatus).unwrap();
        assert_eq!(
            status.hidden_idle,
            Some(HiddenIdleStatus {
                owner_pid: std::process::id(),
                ..original
            })
        );
        assert_eq!(retired.status(Command::Status).unwrap().hidden_idle, None);
        assert_eq!(
            RetiredPanel { proof: None }.status(Command::HiddenIdleStatus),
            Err(ControlFailure::Unavailable)
        );
    }

    #[tokio::test]
    async fn a_delayed_window_does_not_block_the_next_framed_command() {
        const NOW: u64 = 10_000;
        let (mut host, mut panel) = duplex(1024);
        let (commands, mut window) = mpsc::channel(1);
        let panel = serve_panel_commands(&mut panel, &commands, || Some(NOW));
        let host = async {
            let first = exchange(&mut host, Command::Show, NOW + 1).await.unwrap();
            assert_eq!(first, Err(ControlFailure::Unavailable));
            let next = exchange(&mut host, Command::Status, NOW + 1_000_000_000)
                .await
                .unwrap();
            assert_eq!(next, Err(ControlFailure::Rejected));
            drop(host);
        };
        let window = async {
            let delayed = window.recv().await.unwrap();
            assert_eq!(delayed.command, Command::Show);
            let next = window.recv().await.unwrap();
            assert!(delayed.reply.is_closed());
            assert_eq!(next.command, Command::Status);
            next.reply.send(Err(ControlFailure::Rejected)).unwrap();
        };
        let _ = tokio::join!(panel, host, window);
    }
}
