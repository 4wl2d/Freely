//! Shared CLI invocation and output bounds. Platform modules retain ownership of
//! the child until completion, even when the reader or a caller cancels.

use super::{stream::MAX_LINE_BYTES, workspace::RunWorkspace, GrokBuildRuntime};
use crate::{jobs::RequestOutput, GrokBuildError, LlmError};
use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::AsyncBufReadExt;
#[cfg(not(target_os = "macos"))]
use tokio::io::BufReader;
#[cfg(not(target_os = "macos"))]
use tokio::process::Command;

#[cfg(unix)]
pub(super) const TERMINATE_GRACE: Duration = Duration::from_secs(2);

impl GrokBuildRuntime {
    pub fn sanitized_environment(
        home: &Path,
        auth_file: &Path,
        inherited: &HashMap<String, String>,
    ) -> HashMap<String, String> {
        let mut result = HashMap::new();
        for key in [
            "HOME",
            "USER",
            "LOGNAME",
            "TMPDIR",
            "LANG",
            "LC_ALL",
            "USERPROFILE",
            "SystemRoot",
        ] {
            if let Some(val) = inherited.get(key) {
                result.insert(key.to_string(), val.clone());
            }
        }
        #[cfg(not(target_os = "windows"))]
        result.insert(
            "PATH".to_string(),
            "/usr/bin:/bin:/usr/sbin:/sbin".to_string(),
        );
        result.insert("GROK_HOME".to_string(), home.display().to_string());
        result.insert(
            "GROK_AUTH_PATH".to_string(),
            auth_file.display().to_string(),
        );
        result.insert("GROK_MEMORY".to_string(), "0".to_string());
        result.insert("GROK_DISABLE_AUTOUPDATER".to_string(), "1".to_string());
        result.insert("GROK_STORAGE_MODE".to_string(), "local".to_string());
        result.insert("GROK_TELEMETRY_ENABLED".to_string(), "off".to_string());
        result.insert("GROK_EXTERNAL_OTEL".to_string(), "0".to_string());
        result.insert("GROK_MANAGED_MCPS_ENABLED".to_string(), "0".to_string());
        for vendor in ["CURSOR", "CLAUDE", "CODEX"] {
            for surface in ["SKILLS", "RULES", "AGENTS", "MCPS", "HOOKS", "SESSIONS"] {
                result.insert(format!("GROK_{vendor}_{surface}_ENABLED"), "0".to_string());
            }
        }
        result
    }

    pub async fn run_process<F>(
        &self,
        args: &[String],
        timeout: Duration,
        mut on_line: F,
    ) -> Result<i32, GrokBuildError>
    where
        F: FnMut(&[u8]) -> Result<(), GrokBuildError>,
    {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or(GrokBuildError::TimedOut)?;
        self.run_with_cancellation(args, deadline, None, |line| {
            on_line(line).map_err(Into::into)
        })
        .await
        .map_err(process_error)
    }

    pub(super) async fn run_with_cancellation<F>(
        &self,
        args: &[String],
        deadline: Instant,
        output: Option<&RequestOutput>,
        on_line: F,
    ) -> Result<i32, LlmError>
    where
        F: FnMut(&[u8]) -> Result<(), LlmError>,
    {
        let mut dir = self.create_temp_workspace()?;
        self.run_in_workspace(&mut dir, args, deadline, output, on_line)
            .await
    }

    pub(super) async fn run_in_workspace<F>(
        &self,
        workspace: &mut RunWorkspace,
        args: &[String],
        deadline: Instant,
        output: Option<&RequestOutput>,
        on_line: F,
    ) -> Result<i32, LlmError>
    where
        F: FnMut(&[u8]) -> Result<(), LlmError>,
    {
        if let Some(output) = output {
            output.check_cancelled()?;
        }
        if Instant::now() >= deadline {
            return Err(GrokBuildError::TimedOut.into());
        }
        let inherited = std::env::vars_os()
            .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
            .collect();
        let env =
            Self::sanitized_environment(&workspace.path.join("home"), &self.auth_file, &inherited);
        #[cfg(target_os = "macos")]
        let (mut command, grant) = self.prepare_mac_command(workspace)?;
        #[cfg(not(target_os = "macos"))]
        let mut command = {
            let mut command = Command::new(&self.executable);
            command
                .current_dir(workspace.path.join("work"))
                .stdin(Stdio::null());
            command
        };
        command
            .args(args)
            .env_clear()
            .envs(env)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        #[cfg(target_os = "windows")]
        super::windows::prepare_command(&mut command);

        #[cfg(target_os = "macos")]
        {
            self.run_mac_command(command, grant, workspace, deadline, output, on_line)
                .await
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.run_command(command, deadline, output, on_line).await
        }
    }

    #[cfg(not(target_os = "macos"))]
    async fn run_command<F>(
        &self,
        mut command: Command,
        deadline: Instant,
        output: Option<&RequestOutput>,
        on_line: F,
    ) -> Result<i32, LlmError>
    where
        F: FnMut(&[u8]) -> Result<(), LlmError>,
    {
        let mut child = command.spawn().map_err(|_| GrokBuildError::NotInstalled)?;
        #[cfg(unix)]
        let mut process_group = UnixProcessGroup(child.id().map(|pid| pid as libc::pid_t));
        #[cfg(target_os = "windows")]
        let job = match super::windows::attach_and_start(&child) {
            Ok(job) => job,
            Err(error) => {
                let _ = child.kill().await;
                return Err(error.into());
            }
        };
        let stdout = child.stdout.take().ok_or(GrokBuildError::InvalidResponse)?;

        let run = async {
            read_bounded_output(BufReader::new(stdout), on_line).await?;
            let status = child
                .wait()
                .await
                .map_err(|_| GrokBuildError::InvalidResponse)?;
            Ok(status.code().unwrap_or(1))
        };
        let result = self.await_command(deadline, output, run).await;
        #[cfg(unix)]
        if result.is_err() {
            process_group.terminate(&mut child).await;
        } else {
            // The leader has already been reaped. Do not address its PID again.
            process_group.0 = None;
        }
        #[cfg(target_os = "windows")]
        drop(job);
        #[cfg(not(unix))]
        if result.is_err() {
            let _ = child.kill().await;
        }
        result
    }

    pub(super) async fn await_command<T>(
        &self,
        deadline: Instant,
        output: Option<&RequestOutput>,
        run: impl std::future::Future<Output = Result<T, LlmError>>,
    ) -> Result<T, LlmError> {
        tokio::select! {
            biased;
            _ = self.wait_for_cancellation(output) => Err(LlmError::Cancelled),
            result = tokio::time::timeout_at(deadline.into(), run) => {
                result.unwrap_or_else(|_| Err(GrokBuildError::TimedOut.into()))
            }
        }
    }

    pub(super) async fn wait_for_cancellation(&self, output: Option<&RequestOutput>) {
        #[cfg(target_os = "macos")]
        if let Some(retirement) = &self.retirement {
            tokio::select! {
                _ = retirement.cancelled() => (),
                _ = wait_for_request_cancellation(output) => (),
            }
            return;
        }
        wait_for_request_cancellation(output).await;
    }
}

pub(super) fn process_error(error: LlmError) -> GrokBuildError {
    match error {
        LlmError::GrokBuild(error) => error,
        _ => GrokBuildError::RequestFailed,
    }
}

async fn wait_for_request_cancellation(output: Option<&RequestOutput>) {
    match output {
        Some(output) => output.cancelled().await,
        None => std::future::pending().await,
    }
}

pub(super) async fn read_bounded_output(
    mut reader: impl tokio::io::AsyncBufRead + Unpin,
    mut on_line: impl FnMut(&[u8]) -> Result<(), LlmError>,
) -> Result<(), LlmError> {
    const MAX_OUTPUT: usize = 4 * MAX_LINE_BYTES;
    let mut line = Vec::new();
    let mut total = 0;
    loop {
        let available = reader
            .fill_buf()
            .await
            .map_err(|_| GrokBuildError::InvalidResponse)?;
        if available.is_empty() {
            if !line.is_empty() {
                on_line(&line)?;
            }
            return Ok(());
        }
        let end = available.iter().position(|byte| *byte == b'\n');
        let bytes = end.unwrap_or(available.len());
        let consumed = bytes + usize::from(end.is_some());
        total += consumed;
        if total > MAX_OUTPUT || line.len() + bytes > MAX_LINE_BYTES {
            return Err(GrokBuildError::OutputTooLarge.into());
        }
        line.extend_from_slice(&available[..bytes]);
        reader.consume(consumed);
        if end.is_some() {
            while line.last() == Some(&b'\r') {
                line.pop();
            }
            if !line.is_empty() {
                on_line(&line)?;
                line.clear();
            }
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
use non_mac_unix::UnixProcessGroup;

#[cfg(all(unix, not(target_os = "macos")))]
mod non_mac_unix {
    use super::TERMINATE_GRACE;

    pub(super) struct UnixProcessGroup(pub(super) Option<libc::pid_t>);

    #[cfg(unix)]
    impl UnixProcessGroup {
        fn signal(&self, signal: libc::c_int) {
            if let Some(id) = self.0 {
                // Spawn assigned this child a fresh process group before it executed.
                unsafe { libc::kill(-id, signal) };
            }
        }

        pub(super) async fn terminate(&mut self, child: &mut tokio::process::Child) {
            let Some(pid) = self.0 else {
                let _ = child.kill().await;
                return;
            };
            self.signal(libc::SIGTERM);
            // Observe the leader's exit without reaping it. Its process-group ID stays
            // reserved until any remaining group members have been killed.
            let mut exit = tokio::task::spawn_blocking(move || observe_unix_exit(pid));
            let grace = tokio::time::timeout(TERMINATE_GRACE, &mut exit).await;
            self.signal(libc::SIGKILL);
            if grace.is_err() {
                let _ = exit.await;
            }
            self.0 = None;
            let _ = child.wait().await;
        }
    }
    fn observe_unix_exit(pid: libc::pid_t) {
        let mut status = std::mem::MaybeUninit::uninit();
        loop {
            let result = unsafe {
                libc::waitid(
                    libc::P_PID,
                    pid as libc::id_t,
                    status.as_mut_ptr(),
                    libc::WEXITED | libc::WNOWAIT,
                )
            };
            if result == 0
                || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
            {
                return;
            }
        }
    }

    #[cfg(unix)]
    impl Drop for UnixProcessGroup {
        fn drop(&mut self) {
            self.signal(libc::SIGKILL);
        }
    }
}
