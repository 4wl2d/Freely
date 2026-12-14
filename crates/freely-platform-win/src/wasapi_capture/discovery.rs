//! Device and process discovery for the Windows audio picker and capture
//! worker. All functions run on a blocking thread. Selection is always by full
//! image path, even when applications share the same executable name.

use super::microphone_endpoint::endpoint_id;
use super::native::ComApartment;
use super::WinAudioDevice;
use crate::wasapi_loopback::{
    native::enumerate_processes, resolve_process_tree_root_for_image, LoopbackActivationConfig,
    WasapiLoopbackError,
};
use freely_audio::AudioCaptureError;
use std::collections::HashSet;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use windows::core::{Error, BOOL, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{E_ACCESSDENIED, HWND, LPARAM, TRUE};
use windows::Win32::Media::Audio::{
    eCapture, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL, STGM_READ};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_ACCESS_RIGHTS, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindow, GetWindowTextLengthW, GetWindowThreadProcessId, IsWindowVisible,
    GW_OWNER,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WinAudioApplication {
    pub id: String,
    pub name: String,
}

fn selected_executable_name(path: &Path) -> Result<&str, AudioCaptureError> {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|_| path.is_absolute())
        .ok_or(AudioCaptureError::NoApplication)
}

/// Isolated sessions may only request an absolute path outside Freely's own image.
pub fn validate_application_path(path: &Path) -> Result<(), AudioCaptureError> {
    let selected = selected_executable_name(path)?;
    let current = std::env::current_exe().map_err(|_| AudioCaptureError::NoApplication)?;
    if selected.eq_ignore_ascii_case(selected_executable_name(&current)?) {
        return Err(AudioCaptureError::NoApplication);
    }
    Ok(())
}

pub(super) fn pin_application(
    selected: &Path,
) -> Result<(LoopbackActivationConfig, OwnedHandle), AudioCaptureError> {
    let processes = enumerate_processes().map_err(loopback_error)?;
    resolve_process_tree_root_for_image(&processes, selected, std::process::id(), |pid| {
        process_image(pid).ok()
    })
    .map_err(loopback_error)
}

pub(super) fn loopback_error(error: WasapiLoopbackError) -> AudioCaptureError {
    match error {
        WasapiLoopbackError::TargetNotRunning(_) | WasapiLoopbackError::InvalidScope => {
            AudioCaptureError::NoApplication
        }
        WasapiLoopbackError::HResult(code) if code == E_ACCESSDENIED.0 as u32 => {
            AudioCaptureError::Denied
        }
        other => AudioCaptureError::Configuration(other.to_string()),
    }
}

pub fn enumerate_applications() -> Result<Vec<WinAudioApplication>, AudioCaptureError> {
    let mut visible = HashSet::<u32>::new();
    // EnumWindows invokes collect_visible_process synchronously while the set is alive.
    unsafe {
        EnumWindows(
            Some(collect_visible_process),
            LPARAM(&mut visible as *mut HashSet<u32> as isize),
        )
        .map_err(|error| discovery_error("application discovery", error))?;
    }
    let processes = enumerate_processes().map_err(loopback_error)?;
    let own_pid = std::process::id();
    let mut paths = HashSet::new();
    let mut applications = Vec::new();
    for candidate in processes
        .iter()
        .filter(|process| visible.contains(&process.pid))
    {
        let Ok((_process, image)) = process_image(candidate.pid) else {
            continue;
        };
        let Ok(name) = selected_executable_name(&image) else {
            continue;
        };
        if !name.eq_ignore_ascii_case(&candidate.exe_name) {
            continue;
        }
        let Ok(id) = image.into_os_string().into_string() else {
            continue;
        };
        if paths.insert(id.to_ascii_lowercase())
            && resolve_process_tree_root_for_image(&processes, Path::new(&id), own_pid, |pid| {
                process_image(pid).ok()
            })
            .is_ok()
        {
            applications.push(WinAudioApplication {
                id,
                name: candidate.exe_name.clone(),
            });
        }
    }
    applications.sort_by(|left, right| left.name.cmp(&right.name).then(left.id.cmp(&right.id)));
    Ok(applications)
}

unsafe extern "system" fn collect_visible_process(window: HWND, state: LPARAM) -> BOOL {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    if pid != 0
        && pid != std::process::id()
        && unsafe { IsWindowVisible(window).as_bool() }
        && unsafe { GetWindowTextLengthW(window) } > 0
        && unsafe { GetWindow(window, GW_OWNER) }.is_err()
    {
        let visible = unsafe { &mut *(state.0 as *mut HashSet<u32>) };
        visible.insert(pid);
    }
    TRUE
}

/// Return the same Win32 image path used by the picker. Holding the process
/// handle prevents the selected PID from being reused during validation.
pub fn process_image(pid: u32) -> Result<(OwnedHandle, PathBuf), AudioCaptureError> {
    open_image(pid, PROCESS_QUERY_LIMITED_INFORMATION)
}

pub(super) fn open_target(
    config: &LoopbackActivationConfig,
) -> Result<OwnedHandle, AudioCaptureError> {
    let expected = config
        .expected_image
        .as_ref()
        .ok_or(AudioCaptureError::NoApplication)?;
    let (handle, image) = open_image(
        config.target_pid,
        PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
    )?;
    if !expected.matches(&image) {
        return Err(AudioCaptureError::NoApplication);
    }
    Ok(handle)
}

fn open_image(
    pid: u32,
    rights: PROCESS_ACCESS_RIGHTS,
) -> Result<(OwnedHandle, PathBuf), AudioCaptureError> {
    unsafe {
        let raw = OpenProcess(rights, false, pid).map_err(|_| AudioCaptureError::NoApplication)?;
        let process = OwnedHandle::from_raw_handle(raw.0);
        let mut buffer = vec![0; 32_768];
        let mut length = buffer.len() as u32;
        QueryFullProcessImageNameW(
            raw,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        )
        .map_err(|_| AudioCaptureError::NoApplication)?;
        let image = PathBuf::from(OsString::from_wide(&buffer[..length as usize]));
        Ok((process, image))
    }
}

pub fn enumerate_microphones() -> Result<Vec<WinAudioDevice>, AudioCaptureError> {
    microphone_devices().map_err(|error| discovery_error("microphone discovery", error))
}

fn microphone_devices() -> windows::core::Result<Vec<WinAudioDevice>> {
    let _apartment = ComApartment::initialize()?;
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let endpoints = enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
        let mut microphones = Vec::new();
        for index in 0..endpoints.GetCount()? {
            let Ok(device) = endpoints.Item(index) else {
                continue;
            };
            let Some(id) = endpoint_id(&device)
                .ok()
                .and_then(|id| String::from_utf16(&id).ok())
                .filter(|id| !id.is_empty())
            else {
                continue;
            };
            let name = friendly_name(&device).unwrap_or_else(|| id.clone());
            microphones.push(WinAudioDevice { id, name });
        }
        microphones.sort_by(|left, right| left.name.cmp(&right.name).then(left.id.cmp(&right.id)));
        Ok(microphones)
    }
}

unsafe fn friendly_name(device: &IMMDevice) -> Option<String> {
    let store = unsafe { device.OpenPropertyStore(STGM_READ) }.ok()?;
    let mut value = unsafe { store.GetValue(&PKEY_Device_FriendlyName) }.ok()?;
    let text = unsafe { PropVariantToStringAlloc(&value) };
    let _ = unsafe { PropVariantClear(&mut value) };
    unsafe { take_task_string(text.ok()?) }
}

unsafe fn take_task_string(value: PWSTR) -> Option<String> {
    if value.is_null() {
        return None;
    }
    let text = unsafe { value.to_string() }.ok();
    unsafe { CoTaskMemFree(Some(value.0.cast())) };
    text.filter(|text| !text.is_empty())
}

fn discovery_error(operation: &str, error: Error) -> AudioCaptureError {
    if error.code() == E_ACCESSDENIED {
        AudioCaptureError::Denied
    } else {
        AudioCaptureError::Configuration(format!(
            "Windows {operation} failed: 0x{:08x}",
            error.code().0 as u32
        ))
    }
}
