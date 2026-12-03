use crate::GrokBuildError;
use std::{
    mem::size_of,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
};
use tokio::process::{Child, Command};
use windows::{
    core::{PCWSTR, PWSTR},
    Win32::{
        Foundation::{LocalFree, HANDLE, HLOCAL},
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                SDDL_REVISION_1,
            },
            GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
            TOKEN_USER,
        },
        Storage::FileSystem::CreateDirectoryW,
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
                GetCurrentProcess, GetProcessIdOfThread, OpenProcessToken, OpenThread,
                ResumeThread, CREATE_NO_WINDOW, CREATE_SUSPENDED, THREAD_QUERY_LIMITED_INFORMATION,
                THREAD_SUSPEND_RESUME,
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

pub(super) fn create_private_dir(dir: &Path) -> Result<(), GrokBuildError> {
    create_user_only_directory(dir).map_err(|_| GrokBuildError::RequestFailed)
}

fn create_user_only_directory(dir: &Path) -> windows::core::Result<()> {
    let sid = current_user_sid()?;
    // Protected DACL. Only the current user has access and descendants inherit it.
    let descriptor = format!("D:P(A;OICI;FA;;;{sid})");
    let descriptor: Vec<u16> = descriptor.encode_utf16().chain(Some(0)).collect();
    let mut decoded = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(descriptor.as_ptr()),
            SDDL_REVISION_1,
            &mut decoded,
            None,
        )?;
    }
    let _owned_descriptor = LocalAllocation(HLOCAL(decoded.0));
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: decoded.0,
        ..Default::default()
    };
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe { CreateDirectoryW(PCWSTR(wide.as_ptr()), Some(&attributes)) }
}

fn current_user_sid() -> windows::core::Result<String> {
    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)? };
    let token = own(token);
    let mut required = 0;
    let _ = unsafe { GetTokenInformation(handle(&token), TokenUser, None, 0, &mut required) };
    if required < size_of::<TOKEN_USER>() as u32 {
        return Err(windows::core::Error::from_thread());
    }
    let mut buffer = vec![0usize; (required as usize).div_ceil(size_of::<usize>())];
    unsafe {
        GetTokenInformation(
            handle(&token),
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            required,
            &mut required,
        )?;
    }
    let user = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
    let mut sid = PWSTR::null();
    unsafe { ConvertSidToStringSidW(user.User.Sid, &mut sid)? };
    let _owned_sid = LocalAllocation(HLOCAL(sid.0.cast()));
    unsafe { sid.to_string() }.map_err(|_| windows::core::Error::from_thread())
}

fn own(value: HANDLE) -> OwnedHandle {
    // All callers transfer a valid handle returned by Win32.
    unsafe { OwnedHandle::from_raw_handle(value.0) }
}

fn handle(value: &OwnedHandle) -> HANDLE {
    HANDLE(value.as_raw_handle())
}

struct LocalAllocation(HLOCAL);

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        unsafe { LocalFree(Some(self.0)) };
    }
}
