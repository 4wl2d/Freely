//! The process group must receive its last signal before reaping the leader
//! releases the group ID. On cancellation the group guard drops before the child.

use super::TERMINATE_GRACE;
use crate::{GrokBuildError, LlmError};
use std::time::{Duration, Instant};

const PROCESS_POLL_INTERVAL: Duration = Duration::from_millis(5);
const FORCE_EXIT_CONFIRMATION: Duration = Duration::from_millis(250);
pub(super) struct MacGrokChild(pub(super) Option<std::process::Child>);

impl MacGrokChild {
    pub(super) fn id(&self) -> Option<u32> {
        self.0.as_ref().map(std::process::Child::id)
    }

    pub(super) fn stdout(&mut self) -> Result<tokio::process::ChildStdout, GrokBuildError> {
        let pipe = self
            .0
            .as_mut()
            .and_then(|child| child.stdout.take())
            .ok_or(GrokBuildError::InvalidResponse)?;
        tokio::process::ChildStdout::from_std(pipe).map_err(|_| GrokBuildError::InvalidResponse)
    }

    async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        let child = self.0.as_mut().expect("the Grok child is owned until drop");
        loop {
            if let Some(status) = try_wait_macos_child(child)? {
                return Ok(status);
            }
            tokio::time::sleep(PROCESS_POLL_INTERVAL).await;
        }
    }
}

impl Drop for MacGrokChild {
    fn drop(&mut self) {
        let Some(mut child) = self.0.take() else {
            return;
        };
        if matches!(try_wait_macos_child(&mut child), Ok(None)) {
            // The group guard signals first. Retain the direct child handle
            // through reaping even when the request future is aborted.
            let _ = child.kill();
            tokio::task::spawn_blocking(move || {
                let _ = child.wait();
            });
        }
    }
}

fn try_wait_macos_child(
    child: &mut std::process::Child,
) -> std::io::Result<Option<std::process::ExitStatus>> {
    loop {
        match child.try_wait() {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            result => return result,
        }
    }
}

pub(super) struct UnixProcessGroup(pub(super) Option<libc::pid_t>);

impl UnixProcessGroup {
    fn signal(&self, signal: libc::c_int) {
        if let Some(id) = self.0 {
            // Spawn assigned this child a fresh process group before it executed.
            unsafe { libc::kill(-id, signal) };
        }
    }

    pub(super) async fn wait_for_leader(&self) -> Result<(), LlmError> {
        let pid = self.0.ok_or(GrokBuildError::InvalidResponse)?;
        while !macos_child_exited(pid).map_err(|_| GrokBuildError::InvalidResponse)? {
            tokio::time::sleep(PROCESS_POLL_INTERVAL).await;
        }
        Ok(())
    }

    pub(super) async fn finish(
        &mut self,
        child: &mut MacGrokChild,
        request: Result<(), LlmError>,
        deadline: Instant,
    ) -> (Result<i32, LlmError>, bool) {
        let Some(pid) = self.0 else {
            return (
                request.and(Err(GrokBuildError::InvalidResponse.into())),
                false,
            );
        };
        let cleanup_deadline = if request.is_err() {
            let stop_deadline = Instant::now() + TERMINATE_GRACE;
            if macos_child_exited(pid).is_ok_and(|exited| !exited) {
                self.signal(libc::SIGTERM);
                // Leave time to reap and confirm the group after a forced exit.
                let term_deadline = stop_deadline - FORCE_EXIT_CONFIRMATION;
                let _ = tokio::time::timeout_at(term_deadline.into(), self.wait_for_leader()).await;
            }
            stop_deadline
        } else {
            deadline.min(Instant::now() + TERMINATE_GRACE)
        };
        // The unreaped leader reserves this process-group ID for the final signal.
        if macos_child_exited(pid).is_err() {
            self.0 = None;
            return (
                request.and(Err(GrokBuildError::InvalidResponse.into())),
                false,
            );
        }
        self.signal(libc::SIGKILL);
        self.0 = None;
        let retire = async {
            let status = child
                .wait()
                .await
                .map_err(|_| GrokBuildError::InvalidResponse)?;
            loop {
                // After reaping, probe only. A reused group can delay cleanup but
                // cannot make a surviving member of our original group disappear.
                if unsafe { libc::kill(-pid, 0) } == -1 {
                    match std::io::Error::last_os_error().raw_os_error() {
                        Some(libc::ESRCH) => return Ok(status.code().unwrap_or(1)),
                        Some(libc::EPERM) => {}
                        _ => return Err(GrokBuildError::InvalidResponse.into()),
                    }
                }
                tokio::time::sleep(PROCESS_POLL_INTERVAL).await;
            }
        };
        let retirement = tokio::time::timeout_at(cleanup_deadline.into(), retire)
            .await
            .unwrap_or_else(|_| Err(GrokBuildError::TimedOut.into()));
        let group_retired = retirement.is_ok();
        (request.and(retirement), group_retired)
    }
}

fn macos_child_exited(pid: libc::pid_t) -> std::io::Result<bool> {
    // waitid reports exit without releasing the leader PID. WNOHANG lets the
    // request deadline and the cancellation path interrupt the wait.
    let mut status: libc::siginfo_t = unsafe { std::mem::zeroed() };
    loop {
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut status,
                libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
            )
        };
        if result == 0 {
            return Ok(unsafe { status.si_pid() } == pid);
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

impl Drop for UnixProcessGroup {
    fn drop(&mut self) {
        self.signal(libc::SIGKILL);
    }
}
