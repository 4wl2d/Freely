//! Child side of the resident protocol. The GPUI thread installs its reveal
//! guard before sending READY. RUN grants the first activation.
use super::{
    transport::{
        retirement_pipe_name, send_retirement, serve_panel_commands, BOOT, RECONNECT, RUN,
    },
    BOOTSTRAP_TIMEOUT, COMMAND_TIMEOUT, RECONNECT_DELAY,
};
use crate::windows_app::{
    close_trace,
    display_share_control::ControlRequest,
    panel_host::{child_arguments, connect_host, expect_frame, pipe_name, HELLO, READY},
    window,
};
use anyhow::{ensure, Context, Result};
use freely_storage::{DesktopSettingsStore, DisplayShareState};
use std::ffi::OsString;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::NamedPipeClient;
use tokio::runtime::Builder;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{sleep, timeout};

pub(in crate::windows_app) struct PanelStartup {
    pub state: DisplayShareState,
    pub shortcuts_available: bool,
    pub capture_privacy: bool,
    pub requests: mpsc::Receiver<ControlRequest>,
    pub ready: oneshot::Sender<()>,
    pub permit: oneshot::Receiver<()>,
    pub owner_connected: Arc<AtomicBool>,
}

pub(in crate::windows_app) fn run_child(args: impl Iterator<Item = OsString>) -> Result<bool> {
    close_trace::start_for_resident_smoke(close_trace::Role::Panel);
    let (nonce, parent_pid) = child_arguments(args)?;
    close_trace::mark("panel-bootstrap-arguments-valid");
    let name = pipe_name(&nonce);
    let retirement_name = retirement_pipe_name(&name);
    let runtime = Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?;
    let (pipe, shortcuts_available, capture_privacy) = runtime.block_on(async {
        timeout(BOOTSTRAP_TIMEOUT, async {
            let mut pipe = connect_host(&name, parent_pid).await?;
            close_trace::mark("panel-owner-authenticated");
            pipe.write_all(&HELLO).await?;
            expect_frame(&mut pipe, BOOT).await?;
            let shortcuts = pipe.read_u8().await?;
            ensure!(shortcuts <= 1, "invalid recovery shortcut state");
            let privacy = pipe.read_u8().await?;
            ensure!(privacy <= 1, "invalid capture privacy state");
            close_trace::mark("panel-boot-received");
            Ok::<_, anyhow::Error>((pipe, shortcuts == 1, privacy == 1))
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
    let proof = window::run_resident_panel(
        directory,
        PanelStartup {
            state,
            shortcuts_available,
            capture_privacy,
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
            serve_panel_commands(&mut pipe, &commands, freely_desktop::clock::now_ns).await;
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
