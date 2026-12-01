//! Starts a native Desktop panel under a non-inherited, kill-on-close Job.

use anyhow::{bail, ensure, Context, Result};
use std::ffi::OsStr;
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::SystemInformation::{
    IMAGE_FILE_MACHINE, IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64,
    IMAGE_FILE_MACHINE_UNKNOWN,
};
use windows::Win32::System::Threading::{
    CreateProcessW, IsWow64Process2, ResumeThread, TerminateProcess, WaitForSingleObject,
    CREATE_SUSPENDED, PROCESS_INFORMATION, STARTUPINFOW,
};

pub(super) struct PanelProcess {
    job: OwnedHandle,
    process: OwnedHandle,
    pid: u32,
}

impl PanelProcess {
    pub(super) fn start(executable: &Path) -> Result<Self> {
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
