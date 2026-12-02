use freely_app::{AudioCaptureBackend, SystemAudioSelection};
use freely_audio::{AudioCaptureError, AudioIngress};
use freely_platform_win::wasapi_capture::{WasapiCaptureStream, WinAudioDevice};
use freely_platform_win::wasapi_loopback::{
    all_system_excluding_self, native::enumerate_processes, resolve_process_tree_root,
    ParentProcessExclusion, WasapiLoopbackError,
};
use std::collections::HashSet;
use std::ffi::OsString;
use std::future::Future;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio::task::{spawn_blocking, JoinError};
use windows::core::{Error, BOOL, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{E_ACCESSDENIED, HWND, LPARAM, TRUE};
use windows::Win32::Media::Audio::{
    eCapture, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED, STGM_READ,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindow, GetWindowTextLengthW, GetWindowThreadProcessId, IsWindowVisible,
    GW_OWNER,
};

type CaptureResult = Result<(), AudioCaptureError>;

#[derive(Default)]
pub(super) struct NativeCapture {
    microphone: Mutex<Option<WasapiCaptureStream>>,
    system: Mutex<Option<WasapiCaptureStream>>,
    system_authority: SystemCaptureAuthority,
}

#[derive(Default)]
enum SystemCaptureAuthority {
    #[default]
    Direct,
    MicrophoneOnly,
    Application(Option<String>),
    ExcludingParent(ParentProcessExclusion),
}

impl NativeCapture {
    pub(super) fn microphone_only() -> Self {
        Self {
            system_authority: SystemCaptureAuthority::MicrophoneOnly,
            ..Self::default()
        }
    }

    pub(super) fn selected_application_only(application_path: Option<String>) -> Self {
        Self {
            system_authority: SystemCaptureAuthority::Application(application_path),
            ..Self::default()
        }
    }

    pub(super) fn all_system_excluding_parent(parent: ParentProcessExclusion) -> Self {
        Self {
            system_authority: SystemCaptureAuthority::ExcludingParent(parent),
            ..Self::default()
        }
    }

    fn validate_system_selection(&self, selection: &SystemAudioSelection) -> CaptureResult {
        match (&self.system_authority, selection) {
            (SystemCaptureAuthority::Direct, _)
            | (SystemCaptureAuthority::ExcludingParent(_), SystemAudioSelection::AllSystemAudio) => {
                Ok(())
            }
            (
                SystemCaptureAuthority::Application(Some(expected)),
                SystemAudioSelection::Application { bundle_id },
            ) if expected == bundle_id => {
                let selected = selected_executable_name(Path::new(bundle_id))?;
                let current =
                    std::env::current_exe().map_err(|_| AudioCaptureError::NoApplication)?;
                let own = selected_executable_name(&current)?;
                if selected.eq_ignore_ascii_case(own) {
                    return Err(AudioCaptureError::NoApplication);
                }
                Ok(())
            }
            _ => Err(AudioCaptureError::NoApplication),
        }
    }
}

impl AudioCaptureBackend for NativeCapture {
    fn start_microphone(
        &self,
        device_uid: Option<String>,
        ingress: Arc<AudioIngress>,
    ) -> Pin<Box<dyn Future<Output = CaptureResult> + Send + '_>> {
        Box::pin(start_stream(&self.microphone, move || {
            WasapiCaptureStream::start_microphone(device_uid.as_deref(), ingress)
        }))
    }

    fn stop_microphone(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(stop_stream(&self.microphone))
    }

    fn start_system(
        &self,
        selection: SystemAudioSelection,
        ingress: Arc<AudioIngress>,
    ) -> Pin<Box<dyn Future<Output = CaptureResult> + Send + '_>> {
        if let Err(error) = self.validate_system_selection(&selection) {
            return Box::pin(std::future::ready(Err(error)));
        }
        if let SystemCaptureAuthority::ExcludingParent(parent) = &self.system_authority {
            let parent = parent.clone();
            return Box::pin(start_stream(&self.system, move || {
                WasapiCaptureStream::start_all_system_excluding_parent(parent, ingress)
            }));
        }
        Box::pin(start_stream(&self.system, move || {
            let own_pid = std::process::id();
            match selection {
                SystemAudioSelection::AllSystemAudio => {
                    WasapiCaptureStream::start_process_loopback(
                        all_system_excluding_self(own_pid),
                        ingress,
                    )
                }
                SystemAudioSelection::Application { bundle_id } => {
                    // The shared settings field carries the selected Windows executable path.
                    let selected = Path::new(&bundle_id);
                    let name = selected_executable_name(selected)?;
                    let processes = enumerate_processes().map_err(loopback_error)?;
                    let config = resolve_process_tree_root(&processes, name, own_pid)
                        .map_err(loopback_error)?;
                    // Keep a handle to the selected process across validation and the
                    // native adapter acquiring its own monitored process handle.
                    let (_process, image) = process_image(config.target_pid)?;
                    if !image.as_os_str().eq_ignore_ascii_case(selected.as_os_str()) {
                        return Err(AudioCaptureError::NoApplication);
                    }
                    WasapiCaptureStream::start_process_loopback(config, ingress)
                }
            }
        }))
    }

    fn stop_system(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(stop_stream(&self.system))
    }
}

fn selected_executable_name(path: &Path) -> Result<&str, AudioCaptureError> {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|_| path.is_absolute())
        .ok_or(AudioCaptureError::NoApplication)
}

async fn start_stream(
    slot: &Mutex<Option<WasapiCaptureStream>>,
    open: impl FnOnce() -> Result<WasapiCaptureStream, AudioCaptureError> + Send + 'static,
) -> CaptureResult {
    let mut slot = slot.lock().await;
    if slot.is_some() {
        return Err(AudioCaptureError::Configuration(
            "This Windows audio source is already running.".into(),
        ));
    }
    *slot = Some(spawn_blocking(open).await.map_err(blocking_error)??);
    Ok(())
}

async fn stop_stream(slot: &Mutex<Option<WasapiCaptureStream>>) {
    let mut slot = slot.lock().await;
    if let Some(stream) = slot.take() {
        // Preserve the source owner until the native capture thread has stopped.
        let _ = spawn_blocking(move || stream.stop()).await;
    }
}

fn blocking_error(error: JoinError) -> AudioCaptureError {
    AudioCaptureError::Configuration(format!("Windows audio task failed: {error}"))
}

fn loopback_error(error: WasapiLoopbackError) -> AudioCaptureError {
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WinAudioApplication {
    pub id: String,
    pub name: String,
}

pub(super) async fn list_applications() -> Result<Vec<WinAudioApplication>, AudioCaptureError> {
    spawn_blocking(enumerate_applications)
        .await
        .map_err(blocking_error)?
}

fn enumerate_applications() -> Result<Vec<WinAudioApplication>, AudioCaptureError> {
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
    let mut names = HashSet::new();
    let mut applications = Vec::new();
    for candidate in processes
        .iter()
        .filter(|process| visible.contains(&process.pid))
    {
        if !names.insert(candidate.exe_name.to_ascii_lowercase()) {
            continue;
        }
        let Ok(root) = resolve_process_tree_root(&processes, &candidate.exe_name, own_pid) else {
            continue;
        };
        let Ok((_process, image)) = process_image(root.target_pid) else {
            continue;
        };
        if image
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case(&candidate.exe_name))
        {
            if let Ok(id) = image.into_os_string().into_string() {
                applications.push(WinAudioApplication {
                    id,
                    name: candidate.exe_name.clone(),
                });
            }
        }
    }
    applications.sort_by(|left, right| left.name.cmp(&right.name));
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

fn process_image(pid: u32) -> Result<(OwnedHandle, PathBuf), AudioCaptureError> {
    unsafe {
        let raw = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
            .map_err(|_| AudioCaptureError::NoApplication)?;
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

pub(super) async fn list_microphones() -> Result<Vec<WinAudioDevice>, AudioCaptureError> {
    spawn_blocking(enumerate_microphones)
        .await
        .map_err(blocking_error)?
        .map_err(|error| discovery_error("microphone discovery", error))
}

fn enumerate_microphones() -> windows::core::Result<Vec<WinAudioDevice>> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let _apartment = ComApartment;
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let endpoints = enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
        let mut microphones = Vec::new();
        for index in 0..endpoints.GetCount()? {
            let Ok(device) = endpoints.Item(index) else {
                continue;
            };
            let Ok(device_id) = device.GetId() else {
                continue;
            };
            let Some(id) = take_task_string(device_id) else {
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

struct ComApartment;

impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn microphone_only_session_rejects_either_system_audio_scope() {
        let capture = NativeCapture::microphone_only();
        for selection in [
            SystemAudioSelection::Application {
                bundle_id: r"C:\Test\video-meeting-fixture.exe".into(),
            },
            SystemAudioSelection::AllSystemAudio,
        ] {
            assert_eq!(
                capture.validate_system_selection(&selection),
                Err(AudioCaptureError::NoApplication)
            );
        }
    }

    #[test]
    fn session_capture_cannot_widen_or_replace_selected_application() {
        let application_path = r"C:\Test\video-meeting-fixture.exe";
        let expected = SystemAudioSelection::Application {
            bundle_id: application_path.to_owned(),
        };
        let capture = NativeCapture::selected_application_only(Some(application_path.to_owned()));
        assert!(capture.validate_system_selection(&expected).is_ok());
        assert_eq!(
            capture.validate_system_selection(&SystemAudioSelection::Application {
                bundle_id: r"C:\Other\video-meeting-fixture.exe".to_owned(),
            }),
            Err(AudioCaptureError::NoApplication)
        );
        assert_eq!(
            capture.validate_system_selection(&SystemAudioSelection::AllSystemAudio),
            Err(AudioCaptureError::NoApplication)
        );
        assert!(NativeCapture::default()
            .validate_system_selection(&SystemAudioSelection::AllSystemAudio)
            .is_ok());
    }

    #[tokio::test]
    async fn invalid_owned_application_fails_when_system_capture_starts() {
        let own_image = std::env::current_exe()
            .unwrap()
            .into_os_string()
            .into_string()
            .unwrap();
        for (configured, requested) in [
            (Some(own_image.clone()), own_image),
            (Some("meeting.exe".to_owned()), "meeting.exe".to_owned()),
            (None, r"C:\Apps\meeting.exe".to_owned()),
        ] {
            let capture = NativeCapture::selected_application_only(configured);
            let result = capture
                .start_system(
                    SystemAudioSelection::Application {
                        bundle_id: requested,
                    },
                    Arc::new(AudioIngress::default()),
                )
                .await;
            assert_eq!(result, Err(AudioCaptureError::NoApplication));
        }
    }
}
