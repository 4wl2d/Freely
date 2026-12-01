//! Starts a native Desktop panel under a non-inherited, kill-on-close Job.

use anyhow::{bail, ensure, Context, Result};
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
    IMAGE_FILE_MACHINE, IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64,
    IMAGE_FILE_MACHINE_UNKNOWN,
};
use windows::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, IsWow64Process2, ResumeThread, TerminateProcess,
    WaitForSingleObject, CREATE_SUSPENDED, PROCESS_INFORMATION, STARTUPINFOW,
};

pub(super) const HOSTED_SMOKE_CHILD_FLAG: &str = "--internal-hosted-smoke-panel";
pub(super) const RESIDENT_CHILD_FLAG: &str = "--internal-resident-panel";

pub(super) struct PanelProcess {
    job: OwnedHandle,
    process: OwnedHandle,
    pid: u32,
}

impl PanelProcess {
    pub(super) fn start(executable: &Path) -> Result<Self> {
        Self::start_with_arguments(executable, None)
    }

    pub(super) fn start_hosted_smoke(
        executable: &Path,
        nonce: &str,
        parent_pid: u32,
    ) -> Result<Self> {
        Self::start_private(executable, HOSTED_SMOKE_CHILD_FLAG, nonce, parent_pid)
    }

    pub(super) fn start_resident(executable: &Path, nonce: &str, parent_pid: u32) -> Result<Self> {
        Self::start_private(executable, RESIDENT_CHILD_FLAG, nonce, parent_pid)
    }

    fn start_private(executable: &Path, flag: &str, nonce: &str, parent_pid: u32) -> Result<Self> {
        ensure!(
            super::display_share_control::valid_nonce(nonce.as_bytes()),
            "invalid private panel channel"
        );
        let arguments = format!("{flag} {nonce} {parent_pid}");
        Self::start_with_arguments(executable, Some(&arguments))
    }

    fn start_with_arguments(executable: &Path, arguments: Option<&str>) -> Result<Self> {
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
        // The real application starts suspended and inherits no handles.
        unsafe {
            CreateProcessW(
                PCWSTR(application.as_ptr()),
                Some(PWSTR(command.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_SUSPENDED,
                None,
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

    pub(super) fn stop_failed_bootstrap(&self) -> Result<()> {
        if self.is_alive() {
            // Only this launch's process tree is held by the private Job.
            unsafe { TerminateJobObject(self.job_handle(), 1) }?;
        }
        ensure!(
            unsafe { WaitForSingleObject(self.process_handle(), 2_000) } == WAIT_OBJECT_0,
            "the failed hosted Windows panel could not be retired"
        );
        Ok(())
    }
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
