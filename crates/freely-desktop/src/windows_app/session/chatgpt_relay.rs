//! Private plan inference channel. The panel owns the authenticated provider
//! and its durable renewal work; the meeting only sends text and control.

mod client;
mod frames;
mod owner;
#[cfg(test)]
mod tests;

use super::process::SessionProcess;
use crate::windows_app::display_share_control::{
    private_panel_listener, random_nonce, valid_nonce,
};
use crate::windows_app::panel_host::connect_host_process;
use anyhow::{ensure, Result};
use freely_desktop::chatgpt_plan::DesktopChatGptSession;
use std::time::Duration;
use tokio::net::windows::named_pipe::NamedPipeServer;
use tokio::time::timeout;
use windows::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION;

pub(super) use client::PlanProxy;
pub(super) use owner::PlanAdmission;

const PIPE_PREFIX: &str = r"\\.\pipe\Freely.Desktop.Plan.";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) struct PlanListener {
    nonce: String,
    pipe: NamedPipeServer,
}

impl PlanListener {
    pub(super) fn bind() -> Result<Self> {
        let nonce = random_nonce()?;
        let pipe = private_panel_listener(&format!("{PIPE_PREFIX}{nonce}"))?;
        Ok(Self { nonce, pipe })
    }

    pub(super) fn nonce(&self) -> &str {
        &self.nonce
    }

    /// The caller sends this listener's nonce through the already authenticated
    /// meeting control channel and retains the exact meeting process and Job.
    pub(super) async fn serve(
        mut self,
        process: &SessionProcess,
        admission: &PlanAdmission,
        provider: &DesktopChatGptSession,
    ) -> Result<()> {
        tokio::select! {
            biased;
            _ = admission.wait_closed() => return Ok(()),
            connected = timeout(CONNECT_TIMEOUT, process.authenticate(&mut self.pipe)) => {
                connected??;
            }
        }
        owner::serve(self.pipe, admission, provider).await
    }
}

/// Call only with the nonce carried by the authenticated meeting-start command.
pub(super) async fn connect(nonce: &str, panel_pid: u32) -> Result<PlanProxy> {
    ensure!(valid_nonce(nonce.as_bytes()), "invalid private plan relay");
    let name = format!("{PIPE_PREFIX}{nonce}");
    let (pipe, _panel) = timeout(
        CONNECT_TIMEOUT,
        connect_host_process(&name, panel_pid, PROCESS_QUERY_LIMITED_INFORMATION),
    )
    .await??;
    Ok(PlanProxy::start(pipe))
}
