//! Win32 process identity and activation for a verified loopback scope.

use super::*;
use std::mem::ManuallyDrop;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::Arc;
use windows::core::{implement, Interface, Ref, HRESULT};
use windows::Win32::Foundation::{
    ERROR_NO_MORE_FILES, E_UNEXPECTED, FILETIME, HANDLE, WAIT_TIMEOUT,
};
use windows::Win32::Media::Audio::{
    ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
    IAudioClient, AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
    AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
};
use windows::Win32::System::Com::{
    IAgileObject, IAgileObject_Impl,
    StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0},
    BLOB,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessId, GetProcessTimes, WaitForSingleObject,
};
use windows::Win32::System::Variant::VT_BLOB;

/// A process tree rooted in the exact, authenticated process that started
/// this worker. The handle must include query and synchronize rights.
#[derive(Clone)]
pub struct ParentProcessExclusion {
    handle: Arc<OwnedHandle>,
    identity: ProcessIdentity,
}

impl ParentProcessExclusion {
    /// Use the retained handle from the caller's authenticated connection.
    /// The live handle must match both that peer and this process's parent.
    pub fn from_authenticated_parent(
        handle: OwnedHandle,
        authenticated_pid: u32,
    ) -> Result<Self, WasapiLoopbackError> {
        let identity = process_identity(HANDLE(handle.as_raw_handle()))?;
        let child = process_identity(unsafe { GetCurrentProcess() })?;
        let expected_parent = enumerate_processes()?
            .into_iter()
            .find(|process| process.pid == child.pid)
            .map(|process| process.parent_pid);
        if !identity.is_authenticated_parent(authenticated_pid, expected_parent, child) {
            return Err(WasapiLoopbackError::InvalidScope);
        }
        let parent = Self {
            handle: Arc::new(handle),
            identity,
        };
        parent.check_identity()?;
        Ok(parent)
    }

    pub(crate) fn handle(&self) -> &OwnedHandle {
        &self.handle
    }

    pub(crate) fn activation_config(&self) -> LoopbackActivationConfig {
        LoopbackActivationConfig {
            target_pid: self.identity.pid,
            mode: ProcessLoopbackMode::ExcludeTargetProcessTree,
            expected_image: None,
        }
    }

    fn check_identity(&self) -> Result<(), WasapiLoopbackError> {
        let handle = HANDLE(self.handle.as_raw_handle());
        if process_identity(handle)? != self.identity
            || unsafe { WaitForSingleObject(handle, 0) } != WAIT_TIMEOUT
        {
            return Err(WasapiLoopbackError::InvalidScope);
        }
        Ok(())
    }
}

fn process_identity(handle: HANDLE) -> Result<ProcessIdentity, WasapiLoopbackError> {
    let pid = unsafe { GetProcessId(handle) };
    if pid == 0 {
        return Err(WasapiLoopbackError::InvalidScope);
    }
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) }
        .map_err(hresult)?;
    let created = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    Ok(ProcessIdentity { pid, created })
}

#[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct ActivationCompleted {
    notify: SyncSender<()>,
    // The OS holds the completion handler until it finishes activation, including on timeout.
    _params: Box<AUDIOCLIENT_ACTIVATION_PARAMS>,
    _parent: Option<ParentProcessExclusion>,
}

impl IAgileObject_Impl for ActivationCompleted_Impl {}

impl IActivateAudioInterfaceCompletionHandler_Impl for ActivationCompleted_Impl {
    fn ActivateCompleted(
        &self,
        _operation: Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        let _ = self.notify.try_send(());
        Ok(())
    }
}

/// Call from a COM-initialized MTA thread. The process-loopback virtual endpoint
/// keeps the OS capture scope tied to the explicit PID and mode.
pub(crate) unsafe fn activate_process_loopback(
    cfg: &LoopbackActivationConfig,
    parent: Option<&ParentProcessExclusion>,
    admitted: impl Fn() -> bool,
) -> Result<IAudioClient, WasapiLoopbackError> {
    if !admitted() {
        return Err(WasapiLoopbackError::ActivationCancelled);
    }
    if let Some(parent) = parent {
        if *cfg != parent.activation_config() {
            return Err(WasapiLoopbackError::InvalidScope);
        }
        parent.check_identity()?;
    } else if !cfg.is_valid_for(std::process::id()) {
        return Err(WasapiLoopbackError::InvalidScope);
    }
    let mut params = Box::new(build_activation_params(cfg));
    let activation = PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                        pBlobData: std::ptr::from_mut(params.as_mut()).cast(),
                    },
                },
                ..Default::default()
            }),
        },
    };
    let (notify, completed) = sync_channel(1);
    let callback: IActivateAudioInterfaceCompletionHandler = ActivationCompleted {
        notify,
        _params: params,
        _parent: parent.cloned(),
    }
    .into();
    let operation = ActivateAudioInterfaceAsync(
        VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
        &IAudioClient::IID,
        Some(&activation),
        &callback,
    )
    .map_err(hresult)?;
    wait_for_activation(completed, admitted)?;
    let mut status = E_UNEXPECTED;
    let mut interface = None;
    operation
        .GetActivateResult(&mut status, &mut interface)
        .map_err(hresult)?;
    status.ok().map_err(hresult)?;
    let client = interface
        .ok_or(WasapiLoopbackError::HResult(E_UNEXPECTED.0 as u32))?
        .cast()
        .map_err(hresult)?;
    if let Some(parent) = parent {
        parent.check_identity()?;
    }
    Ok(client)
}

fn hresult(error: windows::core::Error) -> WasapiLoopbackError {
    WasapiLoopbackError::HResult(error.code().0 as u32)
}

pub fn enumerate_processes() -> Result<Vec<WinProcessInfo>, WasapiLoopbackError> {
    // A partial snapshot could turn two matching applications into a
    // seemingly unambiguous choice. Only the normal end marker is success.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.map_err(hresult)?;
    let _owner = unsafe { OwnedHandle::from_raw_handle(snapshot.0) };
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut list = Vec::new();
    let mut next = unsafe { Process32FirstW(snapshot, &mut entry) };
    loop {
        match next {
            Ok(()) => {}
            Err(error) if error.code() == HRESULT::from_win32(ERROR_NO_MORE_FILES.0) => {
                return Ok(list)
            }
            Err(error) => return Err(hresult(error)),
        }
        let len = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExeFile.len());
        let exe_name = String::from_utf16_lossy(&entry.szExeFile[..len]);
        list.push(WinProcessInfo {
            pid: entry.th32ProcessID,
            parent_pid: entry.th32ParentProcessID,
            exe_name,
        });
        next = unsafe { Process32NextW(snapshot, &mut entry) };
    }
}

pub fn build_activation_params(cfg: &LoopbackActivationConfig) -> AUDIOCLIENT_ACTIVATION_PARAMS {
    let mode = match cfg.mode {
        ProcessLoopbackMode::IncludeTargetProcessTree => {
            PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE
        }
        ProcessLoopbackMode::ExcludeTargetProcessTree => {
            PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE
        }
    };
    AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: cfg.target_pid,
                ProcessLoopbackMode: mode,
            },
        },
    }
}
