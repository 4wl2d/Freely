//! Adopt the host-owned ChatGPT Plan channel and bind it to this meeting.

use anyhow::{Context, Result};
use freely_desktop::chatgpt_plan::relay::{read_ready, PlanProxy};
use freely_llm::{macos_plan_admission::PlanParent, LlmProviding};
use freely_mac_host::plan_owner::Scope;
use freely_storage::{DesktopSettings, DesktopSettingsStore};
use std::ffi::OsStr;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream as InheritedStream;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::UnixStream;

const READY_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) struct PlanEndpoint {
    parent: PlanParent,
    stream: InheritedStream,
}

impl PlanEndpoint {
    pub(super) fn adopt(value: &OsStr) -> Result<Self> {
        let fd = value
            .to_str()
            .and_then(|value| value.parse::<RawFd>().ok())
            .filter(|fd| *fd > libc::STDERR_FILENO)
            .context("Invalid inherited ChatGPT Plan descriptor")?;
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        anyhow::ensure!(
            flags >= 0 && flags & libc::FD_CLOEXEC == 0,
            "Invalid inherited ChatGPT Plan descriptor"
        );
        // The host transfers this descriptor to the Session. Adopt it once,
        // before starting the runtime or any other helper.
        let inherited = unsafe { OwnedFd::from_raw_fd(fd) };
        let (parent, stream) =
            PlanParent::authenticate(inherited).context("Could not authenticate the Plan host")?;
        Ok(Self { parent, stream })
    }

    pub(super) async fn connect(
        self,
        scope: Scope,
        store: &DesktopSettingsStore,
        settings: &DesktopSettings,
        revision: Option<[u8; 32]>,
    ) -> Result<Arc<dyn LlmProviding>> {
        require_scope(&scope, settings, revision)?;
        self.parent
            .check_current()
            .context("Could not verify the Plan host")?;
        self.stream.set_nonblocking(true)?;
        let mut stream = UnixStream::from_std(self.stream)?;
        anyhow::ensure!(
            tokio::time::timeout(READY_TIMEOUT, read_ready(&mut stream))
                .await
                .context("The ChatGPT Plan relay did not become ready")??,
            "The ChatGPT Plan relay closed before it was ready"
        );
        self.parent
            .check_current()
            .context("Could not verify the Plan host")?;
        let (current, revision) = store.read_with_revision()?;
        require_scope(&scope, &current, revision)?;
        Ok(Arc::new(PlanProxy::start(stream)))
    }
}

fn require_scope(
    scope: &Scope,
    settings: &DesktopSettings,
    revision: Option<[u8; 32]>,
) -> Result<()> {
    anyhow::ensure!(
        scope.matches_settings(settings, revision),
        "Meeting settings changed. Review the sources and start again."
    );
    Ok(())
}
