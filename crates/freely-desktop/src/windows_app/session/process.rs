use super::super::display_share_control::{private_panel_listener, random_nonce};
use super::super::panel_host::{accept_child, child_arguments, connect_host_process};
use super::super::panel_process::PanelProcess;
pub(in crate::windows_app) use super::super::panel_process::SESSION_CHILD_FLAG as CHILD_FLAG;
use anyhow::{Context, Result};
use std::ffi::OsString;
use std::fs::File;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::OwnedHandle;
use std::time::Duration;
use tokio::net::windows::named_pipe::{NamedPipeClient, NamedPipeServer};
use tokio::time::{sleep, timeout};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;
use windows::Win32::System::Threading::{PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE};

const PIPE_PREFIX: &str = r"\\.\pipe\Freely.Desktop.Session.";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const RETIRE_POLL: Duration = Duration::from_millis(10);

/// Its non-inherited Job kills the child and any remaining workers on drop.
pub(super) struct SessionProcess {
    process: PanelProcess,
    _image: File,
}

impl SessionProcess {
    pub(super) fn pid(&self) -> u32 {
        self.process.pid()
    }

    pub(super) fn process_handle(&self) -> HANDLE {
        self.process.process_handle()
    }

    pub(super) async fn authenticate(&self, pipe: &mut NamedPipeServer) -> Result<()> {
        accept_child(pipe, &self.process)
            .await
            .context("authenticating the private Windows session process")
    }

    pub(super) async fn wait_for_retirement(&self) -> Result<u32> {
        while self.process.is_alive() {
            sleep(RETIRE_POLL).await;
        }
        let code = self.process.wait_for_exit(Duration::ZERO)?;
        while !self.process.job_empty()? {
            sleep(RETIRE_POLL).await;
        }
        Ok(code)
    }

    pub(super) fn request_termination(&self) -> Result<()> {
        self.process
            .terminate_job()
            .context("terminating the owned Windows session and its workers")
    }
}

pub(super) fn start() -> Result<(NamedPipeServer, SessionProcess)> {
    let executable = std::env::current_exe()?.canonicalize()?;
    let image = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .open(&executable)
        .context("pinning the installed Windows session executable")?;
    let nonce = random_nonce()?;
    let pipe = private_panel_listener(&pipe_name(&nonce))?;
    let process = PanelProcess::start_session(&executable, &nonce)?;
    Ok((
        pipe,
        SessionProcess {
            process,
            _image: image,
        },
    ))
}

pub(super) async fn connect_child(
    args: impl Iterator<Item = OsString>,
) -> Result<(NamedPipeClient, OwnedHandle, u32)> {
    let (nonce, owner_pid) = child_arguments(args).context("invalid Windows session bootstrap")?;
    let (pipe, owner) = timeout(
        CONNECT_TIMEOUT,
        connect_host_process(
            &pipe_name(&nonce),
            owner_pid,
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
        ),
    )
    .await
    .context("waiting for the Windows session owner")??;
    Ok((pipe, owner, owner_pid))
}

fn pipe_name(nonce: &str) -> String {
    format!("{PIPE_PREFIX}{nonce}")
}
