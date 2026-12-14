//! Keep the CLI suspended until it belongs to a kill-on-close Windows job.

use crate::GrokBuildError;
use std::{
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use tokio::process::{Child, Command};
use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::HANDLE,
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD,
                THREADENTRY32,
            },
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
                SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            },
            Threading::{
                GetProcessIdOfThread, OpenThread, ResumeThread, CREATE_NO_WINDOW, CREATE_SUSPENDED,
                THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME,
            },
        },
    },
};

pub(super) fn prepare_command(command: &mut Command) {
    // Install job ownership before any child code can execute.
    command.creation_flags((CREATE_NO_WINDOW | CREATE_SUSPENDED).0);
}

pub(super) fn attach_and_start(child: &Child) -> Result<OwnedHandle, GrokBuildError> {
    attach_job(child).map_err(|_| GrokBuildError::RequestFailed)
}

fn attach_job(child: &Child) -> windows::core::Result<OwnedHandle> {
    let raw = child
        .raw_handle()
        .ok_or_else(windows::core::Error::from_thread)?;
    let pid = child.id().ok_or_else(windows::core::Error::from_thread)?;
    let job = own(unsafe { CreateJobObjectW(None, PCWSTR::null())? });
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    unsafe {
        SetInformationJobObject(
            handle(&job),
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )?;
        AssignProcessToJobObject(handle(&job), HANDLE(raw))?;
    }
    let threads = own(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)? });
    let mut entry = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    unsafe { Thread32First(handle(&threads), &mut entry)? };
    while entry.th32OwnerProcessID != pid {
        unsafe { Thread32Next(handle(&threads), &mut entry)? };
    }
    let thread = own(unsafe {
        OpenThread(
            THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION,
            false,
            entry.th32ThreadID,
        )?
    });
    if unsafe { GetProcessIdOfThread(handle(&thread)) } != pid
        || unsafe { ResumeThread(handle(&thread)) } != 1
    {
        return Err(windows::core::Error::from_thread());
    }
    Ok(job)
}

fn own(value: HANDLE) -> OwnedHandle {
    // All callers transfer a valid handle returned by Win32.
    unsafe { OwnedHandle::from_raw_handle(value.0) }
}

fn handle(value: &OwnedHandle) -> HANDLE {
    HANDLE(value.as_raw_handle())
}
