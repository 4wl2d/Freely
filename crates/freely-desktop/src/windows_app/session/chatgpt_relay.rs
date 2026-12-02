//! Private plan inference channel. The panel owns the authenticated provider
//! and its durable renewal work; the meeting only sends text and control.

mod client;
mod frames;
mod owner;
#[cfg(test)]
mod tests;

use super::process::SessionProcess;
use super::wire::{read_frame, write_frame};
use crate::windows_app::display_share_control::{
    private_panel_listener, random_nonce, valid_nonce,
};
use crate::windows_app::panel_host::connect_host_process;
use anyhow::{ensure, Result};
use frames::{Reply, RESPONSE_BYTES};
use freely_desktop::chatgpt_plan::DesktopChatGptSession;
use freely_llm::LlmProviding;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::windows::named_pipe::NamedPipeServer;
use tokio::task::JoinHandle;
use tokio::time::{timeout, timeout_at, Instant};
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
    async fn authenticate(mut self, process: &SessionProcess) -> Result<NamedPipeServer> {
        timeout(CONNECT_TIMEOUT, process.authenticate(&mut self.pipe)).await??;
        timeout(
            WRITE_TIMEOUT,
            write_frame(&mut self.pipe, &Reply::Ready, RESPONSE_BYTES),
        )
        .await??;
        Ok(self.pipe)
    }
}

/// This task is owned by the panel runtime, outside the meeting Job. The
/// supervisor observes its inference drain separately from durable auth work.
pub(super) struct PlanOwner {
    provider: Arc<DesktopChatGptSession>,
    admission: Arc<PlanAdmission>,
    task: Option<JoinHandle<Result<()>>>,
}

impl PlanOwner {
    pub(super) fn new(provider: DesktopChatGptSession) -> Self {
        Self {
            provider: Arc::new(provider),
            admission: Arc::default(),
            task: None,
        }
    }

    pub(super) fn admission(&self) -> Arc<PlanAdmission> {
        Arc::clone(&self.admission)
    }

    pub(super) async fn prepare(
        &mut self,
        listener: PlanListener,
        process: &SessionProcess,
    ) -> Result<()> {
        ensure!(self.task.is_none(), "private plan relay already prepared");
        let pipe = listener.authenticate(process).await?;
        let provider = Arc::clone(&self.provider);
        let admission = self.admission();
        self.task = Some(tokio::spawn(async move {
            owner::serve(pipe, &admission, provider.as_ref()).await
        }));
        Ok(())
    }

    pub(super) fn begin(&self) -> Result<bool> {
        ensure!(self.task.is_some(), "private plan relay not prepared");
        self.admission.authorize()
    }

    pub(super) async fn retire(&mut self, deadline: Instant) -> Result<bool> {
        self.admission.close();
        let Some(task) = self.task.take() else {
            return Ok(true);
        };
        // Always drain inference, including if the relay failed before its own
        // cancellation path. Durable account work stays on its existing lease.
        confirm_plan_retirement(task, self.provider.cancel_all(), deadline).await
    }
}

async fn confirm_plan_retirement(
    task: JoinHandle<Result<()>>,
    drain: impl Future<Output = ()> + Send,
    deadline: Instant,
) -> Result<bool> {
    let retirement = async {
        let (_, joined) = tokio::join!(drain, task);
        joined?
    };
    tokio::pin!(retirement);
    match timeout_at(deadline, retirement.as_mut()).await {
        Ok(result) => {
            result?;
            Ok(Instant::now() <= deadline)
        }
        Err(_) => {
            // Keep polling the same join. One branch may already have finished
            // and cannot be awaited twice while its peer is still draining.
            retirement.await?;
            Ok(false)
        }
    }
}

impl Drop for PlanOwner {
    fn drop(&mut self) {
        // The independent owner task drains even if its supervisor is dropped
        // while connecting, ending or waiting for an exact Job receipt.
        self.admission.close();
    }
}

/// Call only with the nonce carried by the authenticated meeting-start command.
pub(super) async fn connect(nonce: &str, panel_pid: u32) -> Result<PlanProxy> {
    ensure!(valid_nonce(nonce.as_bytes()), "invalid private plan relay");
    let name = format!("{PIPE_PREFIX}{nonce}");
    let (mut pipe, _panel) = timeout(
        CONNECT_TIMEOUT,
        connect_host_process(&name, panel_pid, PROCESS_QUERY_LIMITED_INFORMATION),
    )
    .await??;
    ensure!(
        matches!(
            timeout(CONNECT_TIMEOUT, read_frame(&mut pipe, RESPONSE_BYTES)).await??,
            Some(Reply::Ready)
        ),
        "the private plan relay did not authenticate"
    );
    Ok(PlanProxy::start(pipe))
}

#[cfg(test)]
mod retirement_tests {
    use super::*;
    use std::future::ready;
    use tokio::sync::oneshot;

    const TEST_TIMEOUT: Duration = Duration::from_secs(3);

    #[tokio::test]
    async fn a_late_end_waits_for_the_exact_relay() {
        timeout(TEST_TIMEOUT, async {
            let (release, blocked) = oneshot::channel();
            let task = tokio::spawn(async move {
                blocked.await.unwrap();
                Ok(())
            });
            let retirement =
                confirm_plan_retirement(task, ready(()), Instant::now() - Duration::from_millis(1));
            tokio::pin!(retirement);
            tokio::select! {
                biased;
                _ = &mut retirement => panic!("the relay has not retired"),
                _ = ready(()) => {}
            }
            release.send(()).unwrap();
            assert!(!retirement.await.unwrap());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_late_provider_drain_does_not_poll_a_completed_relay_twice() {
        timeout(TEST_TIMEOUT, async {
            let (release, blocked) = oneshot::channel();
            let task = tokio::spawn(async { Ok(()) });
            while !task.is_finished() {
                tokio::task::yield_now().await;
            }
            let retirement = confirm_plan_retirement(
                task,
                async move { blocked.await.unwrap() },
                Instant::now() - Duration::from_millis(1),
            );
            tokio::pin!(retirement);
            tokio::select! {
                biased;
                _ = &mut retirement => panic!("provider inference has not drained"),
                _ = ready(()) => {}
            }
            release.send(()).unwrap();
            assert!(!retirement.await.unwrap());
        })
        .await
        .unwrap();
    }
}
