//! The desktop host grants execution only after a durable receipt identifies
//! the exact process group and workspace. Keep the grant socket alive until the
//! child has authenticated its peer. A launch error must still retire the group.

mod child;
pub(super) mod receipts;
use self::child::{MacGrokChild, UnixProcessGroup};
use self::receipts::{MacGrokReceipt, MacGrokWorkspace};
use super::process::{read_bounded_output, TERMINATE_GRACE};
use super::{workspace::RunWorkspace, GrokBuildRuntime, MacGrokLaunchGate};
use crate::{jobs::RequestOutput, GrokBuildError, LlmError};
use parking_lot::Mutex;
use std::{
    ffi::OsString,
    io::{self, Read},
    os::{
        fd::{AsRawFd, OwnedFd, RawFd},
        unix::net::UnixStream,
        unix::process::CommandExt,
    },
    path::PathBuf,
    process::Stdio,
    sync::Arc,
    time::Instant,
};
use tokio::{io::BufReader, process::Command};
use uuid::Uuid;

pub const MAC_GROK_EXEC_GATE: &str = "--owned-grok-exec";

pub fn run_mac_grok_exec_gate(
    mut args: impl Iterator<Item = OsString>,
    verify_role: impl FnOnce(RawFd) -> io::Result<()>,
) -> io::Result<()> {
    let cookie = args
        .next()
        .and_then(|arg| Uuid::parse_str(arg.to_str()?).ok())
        .filter(|cookie| !cookie.is_nil())
        .ok_or_else(invalid_mac_grok_grant)?;
    let role_fd = args
        .next()
        .and_then(|value| value.to_str()?.parse::<RawFd>().ok())
        .filter(|fd| *fd > libc::STDERR_FILENO)
        .ok_or_else(invalid_mac_grok_grant)?;
    let executable = args
        .next()
        .map(PathBuf::from)
        .ok_or_else(invalid_mac_grok_grant)?;
    let installed = GrokBuildRuntime::desktop_executable()
        .map_err(|_| io::Error::new(io::ErrorKind::NotFound, "Grok Build is unavailable"))?;
    let group = unsafe { libc::getpgrp() };
    if executable != installed || group != unsafe { libc::getpid() } {
        return Err(invalid_mac_grok_grant());
    }
    let mut peer_uid = 0;
    let mut peer_gid = 0;
    if unsafe { libc::getpeereid(libc::STDIN_FILENO, &mut peer_uid, &mut peer_gid) } != 0
        || peer_uid != unsafe { libc::geteuid() }
    {
        return Err(invalid_mac_grok_grant());
    }
    let parent = unsafe { libc::getppid() };
    let mut peer: libc::pid_t = 0;
    let mut peer_size = std::mem::size_of_val(&peer) as libc::socklen_t;
    if parent <= 1
        || unsafe {
            libc::getsockopt(
                libc::STDIN_FILENO,
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                std::ptr::from_mut(&mut peer).cast(),
                &mut peer_size,
            )
        } != 0
        || peer_size as usize != std::mem::size_of_val(&peer)
        || peer != parent
    {
        return Err(invalid_mac_grok_grant());
    }
    let timeout = libc::timeval {
        tv_sec: TERMINATE_GRACE.as_secs() as libc::time_t,
        tv_usec: 0,
    };
    // A gate with no receipt must eventually exit even if another native
    // spawn briefly inherited the parent endpoint while it was being opened.
    if unsafe {
        libc::setsockopt(
            libc::STDIN_FILENO,
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            std::ptr::from_ref(&timeout).cast(),
            std::mem::size_of_val(&timeout) as libc::socklen_t,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    read_mac_grok_grant(io::stdin().lock(), cookie)?;
    let role_flags = unsafe { libc::fcntl(role_fd, libc::F_GETFD) };
    if role_flags == -1
        || unsafe { libc::fcntl(role_fd, libc::F_SETFD, role_flags | libc::FD_CLOEXEC) } == -1
    {
        return Err(io::Error::last_os_error());
    }
    verify_role(role_fd)?;
    let directory = freely_storage::DesktopSettingsStore::default_directory()
        .map_err(|_| invalid_mac_grok_grant())?;
    MacGrokWorkspace::verify_working_directory(&directory, cookie, &std::env::current_dir()?)?;
    MacGrokReceipt::verify(&directory, group, cookie)?;
    if unsafe { libc::getppid() } != parent {
        return Err(invalid_mac_grok_grant());
    }
    // Replace the control socket on fd 0 before executing the vendor CLI.
    Err(std::process::Command::new(executable)
        .args(args)
        .stdin(Stdio::null())
        .exec())
}

fn read_mac_grok_grant(mut input: impl Read, expected: Uuid) -> io::Result<()> {
    let mut received = [0; 16];
    input.read_exact(&mut received)?;
    if &received != expected.as_bytes() {
        return Err(invalid_mac_grok_grant());
    }
    Ok(())
}

fn invalid_mac_grok_grant() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "Invalid Grok launch grant")
}

/// Tracks native process groups without changing cancellation results for callers.
#[derive(Clone)]
pub struct GrokMacRetirement {
    state: Arc<Mutex<GrokMacRetirementState>>,
    cancelled: tokio::sync::watch::Sender<bool>,
}

#[derive(Default)]
struct GrokMacRetirementState {
    pending: usize,
    sealed: Option<bool>,
}

impl Default for GrokMacRetirement {
    fn default() -> Self {
        Self {
            state: Arc::default(),
            cancelled: tokio::sync::watch::channel(false).0,
        }
    }
}

impl GrokMacRetirement {
    /// Stop a pending preparation while its caller still awaits retirement.
    pub fn cancel_preparation(&self) {
        self.cancelled.send_replace(true);
    }

    /// Close native launch admission and report whether every admitted group retired.
    /// Once sealed, the terminal outcome stays fixed even if a late task finishes.
    pub fn seal(&self) -> bool {
        let mut state = self.state.lock();
        let confirmed = state.pending == 0;
        *state.sealed.get_or_insert(confirmed)
    }

    fn admit(&self) -> Result<(), LlmError> {
        let mut state = self.state.lock();
        if state.sealed.is_some() || *self.cancelled.borrow() {
            return Err(LlmError::Cancelled);
        }
        state.pending += 1;
        Ok(())
    }

    fn retired(&self) {
        self.state.lock().pending -= 1;
    }

    pub(super) async fn cancelled(&self) {
        let mut receiver = self.cancelled.subscribe();
        let _ = receiver.wait_for(|cancelled| *cancelled).await;
    }
}

pub(super) struct LaunchGrant<'a> {
    gate: &'a MacGrokLaunchGate,
    writer: UnixStream,
    cookie: Uuid,
}

impl GrokBuildRuntime {
    pub(super) fn prepare_mac_command(
        &self,
        workspace: &RunWorkspace,
    ) -> Result<(Command, Option<LaunchGrant<'_>>), GrokBuildError> {
        let Some(gate) = &self.launch_gate else {
            let mut command = Command::new(&self.executable);
            command
                .current_dir(workspace.path.join("work"))
                .stdin(Stdio::null());
            return Ok((command, None));
        };
        let (grant, stdin) = UnixStream::pair().map_err(|_| GrokBuildError::RequestFailed)?;
        let cookie = workspace
            .ownership
            .as_ref()
            .ok_or(GrokBuildError::RequestFailed)?
            .id;
        let work_fd = workspace
            .work_directory
            .as_ref()
            .ok_or(GrokBuildError::RequestFailed)?
            .as_raw_fd();
        let role_fd = gate.role.as_raw_fd();
        let mut command = Command::new(&gate.helper);
        command
            .arg(MAC_GROK_EXEC_GATE)
            .arg(cookie.simple().to_string())
            .arg(role_fd.to_string())
            .arg(&self.executable)
            .stdin(Stdio::from(OwnedFd::from(stdin)));
        // Both handles stay open through spawn. Only the exact role lease
        // crosses this exec, and the gate restores CLOEXEC on it.
        unsafe {
            command.as_std_mut().pre_exec(move || {
                if libc::fchdir(work_fd) != 0 {
                    return Err(io::Error::last_os_error());
                }
                let flags = libc::fcntl(role_fd, libc::F_GETFD);
                if flags == -1
                    || libc::fcntl(role_fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) == -1
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }

        Ok((
            command,
            Some(LaunchGrant {
                gate,
                writer: grant,
                cookie,
            }),
        ))
    }

    pub(super) async fn run_mac_command<F>(
        &self,
        mut command: Command,
        mut grant: Option<LaunchGrant<'_>>,
        workspace: &mut RunWorkspace,
        deadline: Instant,
        output: Option<&RequestOutput>,
        on_line: F,
    ) -> Result<i32, LlmError>
    where
        F: FnMut(&[u8]) -> Result<(), LlmError>,
    {
        let mut child = {
            // Keep launch separate from async pipe registration so a launch
            // failure cannot leave the staged request behind.
            if let Some(retirement) = &self.retirement {
                retirement.admit()?;
            }
            let child = match command.as_std_mut().spawn() {
                Ok(child) => child,
                Err(_) => {
                    if let Some(retirement) = &self.retirement {
                        retirement.retired();
                    }
                    return Err(GrokBuildError::NotInstalled.into());
                }
            };
            workspace.removal_allowed = false;
            MacGrokChild(Some(child))
        };
        let mut process_group = UnixProcessGroup(child.id().map(|pid| pid as libc::pid_t));
        let mut receipt = None;
        let launch = if let Some(LaunchGrant {
            gate,
            writer,
            cookie,
        }) = &mut grant
        {
            // The gate can execute the CLI only after this exact group is
            // recorded. Dropping the socket before granting leaves it inert.
            process_group
                .0
                .ok_or(GrokBuildError::InvalidResponse)
                .and_then(|group| {
                    MacGrokReceipt::record(&gate.profile, group, *cookie)
                        .and_then(|record| {
                            receipt = Some(record);
                            std::io::Write::write_all(writer, cookie.as_bytes())
                        })
                        .map_err(|_| GrokBuildError::RequestFailed)
                })
        } else {
            Ok(())
        };
        // Keep the connected peer until the gate can authenticate it. A failed
        // authorization instead closes the socket without admitting execution.
        if launch.is_err() {
            drop(grant.take());
        }

        let run = async {
            launch?;
            let stdout = child.stdout()?;
            read_bounded_output(BufReader::new(stdout), on_line).await?;
            process_group.wait_for_leader().await
        };
        let result = self.await_command(deadline, output, run).await;
        let (result, group_retired) = process_group.finish(&mut child, result, deadline).await;
        workspace.removal_allowed = group_retired;
        if group_retired {
            if let Some(receipt) = receipt {
                let _ = receipt.forget();
            }
            if let Some(retirement) = &self.retirement {
                retirement.retired();
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, time::Duration};

    #[test]
    fn mac_launch_gate_rejects_closed_and_mismatched_grants() {
        let cookie = Uuid::new_v4();
        assert!(read_mac_grok_grant(cookie.as_bytes().as_slice(), cookie).is_ok());
        assert_eq!(
            read_mac_grok_grant(&cookie.as_bytes()[..15], cookie)
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert_eq!(
            read_mac_grok_grant(&[0; 16][..], cookie)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn session_stop_requires_proof_for_each_admitted_group() {
        let retirement = GrokMacRetirement::default();
        let request = retirement.clone();
        retirement.admit().unwrap();
        request.admit().unwrap();
        request.retired();

        assert!(!retirement.seal());
        assert!(matches!(request.admit(), Err(LlmError::Cancelled)));
        request.retired();
        assert!(!retirement.seal());

        let clean = GrokMacRetirement::default();
        clean.admit().unwrap();
        clean.retired();
        assert!(clean.seal());
        assert!(matches!(clean.admit(), Err(LlmError::Cancelled)));
    }

    #[tokio::test]
    async fn cancelling_preparation_retires_the_catalog_group() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let executable = root.path().join("grok");
        fs::write(
            &executable,
            "#!/bin/sh\nprintf 'ready\\n'\nexec /bin/sleep 10\n",
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();

        let retirement = GrokMacRetirement::default();
        let runtime = GrokBuildRuntime::new(
            executable,
            root.path().join("auth.json"),
            root.path().join("runs"),
        )
        .with_mac_retirement(retirement.clone());
        let result = runtime
            .run_with_cancellation(
                &["models".into()],
                Instant::now() + Duration::from_secs(5),
                None,
                |line| {
                    assert_eq!(line, b"ready");
                    retirement.cancel_preparation();
                    Ok(())
                },
            )
            .await;

        assert!(matches!(result, Err(LlmError::Cancelled)));
        assert!(matches!(retirement.admit(), Err(LlmError::Cancelled)));
        assert!(retirement.seal());
        assert_eq!(fs::read_dir(&runtime.temporary_root).unwrap().count(), 0);
    }
}
