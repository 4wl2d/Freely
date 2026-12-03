//! Starts a native Desktop panel under a non-inherited, kill-on-close Job.

use anyhow::{bail, ensure, Context, Result};
use freely_desktop::scene_trace::{benchmark_directory, BENCHMARK_SCENE_DIR_ENV};
use std::ffi::OsStr;
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicAccountingInformation,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
    TerminateJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::SystemInformation::{
    GetSystemWindowsDirectoryW, IMAGE_FILE_MACHINE, IMAGE_FILE_MACHINE_AMD64,
    IMAGE_FILE_MACHINE_ARM64, IMAGE_FILE_MACHINE_UNKNOWN,
};
use windows::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, IsWow64Process2, ResumeThread, TerminateProcess,
    WaitForSingleObject, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION,
    STARTUPINFOW,
};

pub(super) const HOSTED_SMOKE_CHILD_FLAG: &str = "--internal-hosted-smoke-panel";
pub(super) const RESIDENT_CHILD_FLAG: &str = "--internal-resident-panel";
pub(super) const SESSION_CHILD_FLAG: &str = "--internal-session-child";

pub(super) struct PanelProcess {
    job: OwnedHandle,
    process: OwnedHandle,
    pid: u32,
}

impl PanelProcess {
    pub(super) fn start(executable: &Path) -> Result<Self> {
        Self::start_with_arguments(executable, None, None)
    }

    pub(super) fn start_hosted_smoke(
        executable: &Path,
        nonce: &str,
        parent_pid: u32,
    ) -> Result<Self> {
        Self::start_private(executable, HOSTED_SMOKE_CHILD_FLAG, nonce, parent_pid, None)
    }

    pub(super) fn start_resident(executable: &Path, nonce: &str, parent_pid: u32) -> Result<Self> {
        Self::start_private(executable, RESIDENT_CHILD_FLAG, nonce, parent_pid, None)
    }

    pub(super) fn start_session(executable: &Path, nonce: &str) -> Result<Self> {
        let environment = session_environment()?;
        Self::start_private(
            executable,
            SESSION_CHILD_FLAG,
            nonce,
            std::process::id(),
            Some(&environment),
        )
    }

    fn start_private(
        executable: &Path,
        flag: &str,
        nonce: &str,
        parent_pid: u32,
        environment: Option<&[u16]>,
    ) -> Result<Self> {
        ensure!(
            super::display_share_control::valid_nonce(nonce.as_bytes()),
            "invalid private panel channel"
        );
        let arguments = format!("{flag} {nonce} {parent_pid}");
        Self::start_with_arguments(executable, Some(&arguments), environment)
    }

    fn start_with_arguments(
        executable: &Path,
        arguments: Option<&str>,
        environment: Option<&[u16]>,
    ) -> Result<Self> {
        let job = owned(unsafe { CreateJobObjectW(None, PCWSTR::null()) }?);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        unsafe {
            SetInformationJobObject(
                handle(&job),
                JobObjectExtendedLimitInformation,
                std::ptr::addr_of!(limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        }?;
        let application = wide(executable.as_os_str());
        let mut argv0 = std::ffi::OsString::from("\"");
        argv0.push(executable);
        argv0.push("\"");
        if let Some(arguments) = arguments {
            argv0.push(" ");
            argv0.push(arguments);
        }
        let mut command = wide(&argv0);
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut info = PROCESS_INFORMATION::default();
        let mut flags = CREATE_SUSPENDED;
        if environment.is_some() {
            flags |= CREATE_UNICODE_ENVIRONMENT;
        }
        // The process starts suspended and inherits no handles. A supplied UTF-16
        // environment block stays live through the CreateProcessW call.
        unsafe {
            CreateProcessW(
                PCWSTR(application.as_ptr()),
                Some(PWSTR(command.as_mut_ptr())),
                None,
                None,
                false,
                flags,
                environment.map(|block| block.as_ptr().cast()),
                PCWSTR::null(),
                &startup,
                &mut info,
            )
        }?;
        let process = owned(info.hProcess);
        let thread = owned(info.hThread);
        if let Err(error) = unsafe { AssignProcessToJobObject(handle(&job), handle(&process)) } {
            // Assignment failed. Terminate only the suspended process created here.
            unsafe { TerminateProcess(handle(&process), 1) }
                .context("terminate the uncontained suspended panel process")?;
            unsafe { WaitForSingleObject(handle(&process), 1_000) };
            return Err(error)
                .context("contain the suspended Freely process before it can launch children");
        }
        let mut emulated = IMAGE_FILE_MACHINE::default();
        let mut native = IMAGE_FILE_MACHINE::default();
        unsafe { IsWow64Process2(handle(&process), &mut emulated, Some(&mut native)) }?;
        let expected = match std::env::consts::ARCH {
            "x86_64" => IMAGE_FILE_MACHINE_AMD64,
            "aarch64" => IMAGE_FILE_MACHINE_ARM64,
            _ => bail!("this audit requires native Windows x64 or ARM64"),
        };
        ensure!(
            emulated == IMAGE_FILE_MACHINE_UNKNOWN && native == expected,
            "the installed process must run on its native Windows architecture"
        );
        ensure!(
            unsafe { ResumeThread(handle(&thread)) } == 1,
            "resume the native Freely window after assigning its Job"
        );
        Ok(Self {
            job,
            process,
            pid: info.dwProcessId,
        })
    }

    pub(super) fn pid(&self) -> u32 {
        self.pid
    }

    pub(super) fn job_handle(&self) -> HANDLE {
        handle(&self.job)
    }

    pub(super) fn process_handle(&self) -> HANDLE {
        handle(&self.process)
    }

    pub(super) fn is_alive(&self) -> bool {
        unsafe { WaitForSingleObject(self.process_handle(), 0) == WAIT_TIMEOUT }
    }

    pub(super) fn wait_for_success(&self, timeout: std::time::Duration) -> Result<()> {
        let code = self.wait_for_exit(timeout)?;
        ensure!(
            code == 0,
            "the hosted Windows panel exited with status {code}"
        );
        Ok(())
    }

    pub(super) fn wait_for_exit(&self, timeout: std::time::Duration) -> Result<u32> {
        let timeout_ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
        ensure!(
            unsafe { WaitForSingleObject(self.process_handle(), timeout_ms) } == WAIT_OBJECT_0,
            "the hosted Windows panel did not exit before its retirement deadline"
        );
        let mut code = u32::MAX;
        unsafe { GetExitCodeProcess(self.process_handle(), &mut code) }?;
        Ok(code)
    }

    pub(super) fn job_empty(&self) -> Result<bool> {
        let mut accounting = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        unsafe {
            QueryInformationJobObject(
                Some(self.job_handle()),
                JobObjectBasicAccountingInformation,
                std::ptr::addr_of_mut!(accounting).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                None,
            )
        }?;
        Ok(accounting.ActiveProcesses == 0)
    }

    pub(super) fn terminate_job(&self) -> Result<()> {
        // The child may have exited while its descendants are still active.
        unsafe { TerminateJobObject(self.job_handle(), 1) }?;
        Ok(())
    }

    pub(super) fn stop_failed_bootstrap(&self) -> Result<()> {
        if self.is_alive() {
            // Only this launch's process tree is held by the private Job.
            self.terminate_job()?;
        }
        ensure!(
            unsafe { WaitForSingleObject(self.process_handle(), 2_000) } == WAIT_OBJECT_0,
            "the failed hosted Windows panel could not be retired"
        );
        Ok(())
    }
}

fn session_environment() -> Result<Vec<u16>> {
    let mut root = vec![0_u16; 32_768];
    // The installed child needs SystemRoot for Windows activation. Use the OS
    // directory directly so provider keys or loader overrides aren't inherited.
    let length = unsafe { GetSystemWindowsDirectoryW(Some(&mut root)) } as usize;
    ensure!(
        length > 0 && length < root.len(),
        "could not resolve the Windows system directory"
    );
    Ok(session_environment_block(
        &root[..length],
        benchmark_directory(),
    ))
}

fn session_environment_block(root: &[u16], benchmark: Option<&Path>) -> Vec<u16> {
    let mut block = Vec::new();
    // Keep the explicit Win32 environment block sorted by variable name.
    if let Some(path) = benchmark {
        block.extend(BENCHMARK_SCENE_DIR_ENV.encode_utf16());
        block.push(u16::from(b'='));
        block.extend(wide(path.as_os_str()));
    }
    block.extend("SystemRoot=".encode_utf16());
    block.extend_from_slice(root);
    block.extend([0, 0]);
    block
}

fn wide(value: &OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    value.encode_wide().chain([0]).collect()
}

pub(super) fn owned(handle: HANDLE) -> OwnedHandle {
    // Every caller has received a new, non-pseudo Win32 handle.
    unsafe { OwnedHandle::from_raw_handle(handle.0) }
}

pub(super) fn handle(owned: &OwnedHandle) -> HANDLE {
    HANDLE(owned.as_raw_handle())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    const ROLE: &str = "FREELY_TEST_SESSION_JOB_ROLE";
    const FIXTURE: &str = "windows_app::panel_process::tests::terminates_job_after_leader_exits";

    #[test]
    fn session_environment_copies_only_the_optional_benchmark_directory() {
        let root = r"C:\Windows".encode_utf16().collect::<Vec<_>>();
        assert_eq!(
            session_environment_block(&root, None),
            "SystemRoot=C:\\Windows\0\0"
                .encode_utf16()
                .collect::<Vec<_>>()
        );
        assert_eq!(
            session_environment_block(&root, Some(Path::new(r"C:\Тест = trace"))),
            "FREELY_BENCHMARK_SCENE_DIR=C:\\Тест = trace\0SystemRoot=C:\\Windows\0\0"
                .encode_utf16()
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn terminates_job_after_leader_exits() {
        match std::env::var(ROLE).as_deref() {
            Ok("leader") => {
                let _worker = Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", FIXTURE])
                    .env(ROLE, "worker")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap();
                // Exit while the worker still belongs to the retained Job.
                std::process::exit(0);
            }
            Ok("worker") => {
                std::thread::sleep(Duration::from_secs(20));
                return;
            }
            _ => {}
        }

        let executable = std::env::current_exe().unwrap().canonicalize().unwrap();
        let mut environment: Vec<u16> = format!("{ROLE}=leader").encode_utf16().collect();
        environment.push(0);
        environment.extend(session_environment().unwrap());
        let args = format!("--exact {FIXTURE}");
        let process =
            PanelProcess::start_with_arguments(&executable, Some(&args), Some(&environment))
                .unwrap();
        assert_eq!(process.wait_for_exit(Duration::from_secs(10)).unwrap(), 0);
        assert!(!process.is_alive());
        assert!(!process.job_empty().unwrap());

        process.terminate_job().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !process.job_empty().unwrap() {
            assert!(Instant::now() < deadline, "the worker remained in the Job");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(process.wait_for_exit(Duration::ZERO).unwrap(), 0);
    }
}
