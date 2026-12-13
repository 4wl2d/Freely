use std::collections::HashSet;
use std::path::{Path, PathBuf};
use thiserror::Error;

/// Windows WASAPI Process Loopback activation mode matching Windows 10 20348+ / Windows 11.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum ProcessLoopbackMode {
    /// `PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE` — captures selected meeting app
    /// and all of its Chromium/Electron audio child processes.
    IncludeTargetProcessTree,
    /// `PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE` — captures all system audio
    /// while excluding Freely's own process tree.
    ExcludeTargetProcessTree,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct LoopbackActivationConfig {
    pub target_pid: u32,
    pub mode: ProcessLoopbackMode,
    #[serde(skip)]
    pub(crate) expected_image: Option<ExpectedProcessImage>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ExpectedProcessImage {
    FileName(String),
    FullPath(PathBuf),
}

impl ExpectedProcessImage {
    pub(crate) fn matches(&self, image: &Path) -> bool {
        match self {
            Self::FileName(expected) => image
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case(expected)),
            Self::FullPath(expected) => {
                image.as_os_str().eq_ignore_ascii_case(expected.as_os_str())
            }
        }
    }
}

impl LoopbackActivationConfig {
    #[cfg(any(target_os = "windows", test))]
    fn is_valid_for(&self, own_pid: u32) -> bool {
        self.target_pid != 0
            && match self.mode {
                ProcessLoopbackMode::IncludeTargetProcessTree => {
                    self.target_pid != own_pid && self.expected_image.is_some()
                }
                ProcessLoopbackMode::ExcludeTargetProcessTree => {
                    self.target_pid == own_pid && self.expected_image.is_none()
                }
            }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct WinProcessInfo {
    pub pid: u32,
    pub parent_pid: u32,
    pub exe_name: String,
}

#[derive(Debug, Error)]
pub enum WasapiLoopbackError {
    #[error("selected application '{0}' is not running; refusing silent fallback to all-system loopback")]
    TargetNotRunning(String),
    #[error("more than one process tree matches the selected application")]
    AmbiguousTarget,
    #[error("WASAPI activation failed: HRESULT 0x{0:08x}")]
    HResult(u32),
    #[error("the selected process loopback scope is invalid")]
    InvalidScope,
    #[error("Windows did not finish activating the selected process loopback")]
    ActivationTimedOut,
    #[error("Process loopback was stopped during startup")]
    ActivationCancelled,
    #[error("WASAPI loopback is only available on Windows")]
    UnsupportedPlatform,
}

/// Resolves the root PID for `target_exe` (e.g. `chrome.exe`, `Zoom.exe`, `ms-teams.exe`)
/// so `PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE` captures its entire audio helper tree.
///
/// A missing or ambiguous selection cannot open a capture scope.
pub fn resolve_process_tree_root(
    processes: &[WinProcessInfo],
    target_exe: &str,
    own_pid: u32,
) -> Result<LoopbackActivationConfig, WasapiLoopbackError> {
    let needle = target_exe.trim();
    let own_image_selected = processes
        .iter()
        .any(|process| process.pid == own_pid && process.exe_name.eq_ignore_ascii_case(needle));
    if needle.is_empty() || own_image_selected {
        return Err(WasapiLoopbackError::TargetNotRunning(needle.to_string()));
    }

    let matching = processes
        .iter()
        .filter(|p| p.pid != 0 && p.pid != own_pid && p.exe_name.eq_ignore_ascii_case(needle))
        .map(|p| (p, ()))
        .collect();

    let (root, ()) = unique_tree_root(matching, needle)?;
    Ok(LoopbackActivationConfig {
        target_pid: root.pid,
        mode: ProcessLoopbackMode::IncludeTargetProcessTree,
        expected_image: Some(ExpectedProcessImage::FileName(root.exe_name.clone())),
    })
}

/// Verifies the full image path before counting the roots of a selected application.
/// The caller retains the returned process handle until the capture worker pins the target.
pub fn resolve_process_tree_root_for_image<T>(
    processes: &[WinProcessInfo],
    selected: &Path,
    own_pid: u32,
    mut open_image: impl FnMut(u32) -> Option<(T, PathBuf)>,
) -> Result<(LoopbackActivationConfig, T), WasapiLoopbackError> {
    let name = selected
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|_| selected.is_absolute())
        .ok_or(WasapiLoopbackError::InvalidScope)?;
    let expected = ExpectedProcessImage::FullPath(selected.to_path_buf());
    let mut matching = Vec::new();
    for process in processes
        .iter()
        .filter(|process| process.pid != 0 && process.exe_name.eq_ignore_ascii_case(name))
    {
        let (handle, image) = open_image(process.pid).ok_or(WasapiLoopbackError::InvalidScope)?;
        if !image
            .file_name()
            .is_some_and(|actual| actual.eq_ignore_ascii_case(name))
        {
            return Err(WasapiLoopbackError::InvalidScope);
        }
        if expected.matches(&image) {
            if process.pid == own_pid {
                return Err(WasapiLoopbackError::InvalidScope);
            }
            matching.push((process, handle));
        }
    }
    let (root, handle) = unique_tree_root(matching, name)?;
    Ok((
        LoopbackActivationConfig {
            target_pid: root.pid,
            mode: ProcessLoopbackMode::IncludeTargetProcessTree,
            expected_image: Some(expected),
        },
        handle,
    ))
}

fn unique_tree_root<'a, T>(
    matching: Vec<(&'a WinProcessInfo, T)>,
    label: &str,
) -> Result<(&'a WinProcessInfo, T), WasapiLoopbackError> {
    // An audio helper usually has a same-image parent within the selected application tree.
    let matching_pids: HashSet<u32> = matching.iter().map(|(process, _)| process.pid).collect();
    let mut roots = matching
        .into_iter()
        .filter(|(process, _)| !matching_pids.contains(&process.parent_pid));
    let root = roots
        .next()
        .ok_or_else(|| WasapiLoopbackError::TargetNotRunning(label.to_string()))?;
    if roots.next().is_some() {
        return Err(WasapiLoopbackError::AmbiguousTarget);
    }
    Ok(root)
}

pub fn all_system_excluding_self(own_pid: u32) -> LoopbackActivationConfig {
    LoopbackActivationConfig {
        target_pid: own_pid,
        mode: ProcessLoopbackMode::ExcludeTargetProcessTree,
        expected_image: None,
    }
}

#[cfg(any(target_os = "windows", test))]
#[derive(Clone, Copy, PartialEq, Eq)]
struct ProcessIdentity {
    pid: u32,
    created: u64,
}

#[cfg(any(target_os = "windows", test))]
impl ProcessIdentity {
    fn is_authenticated_parent(
        self,
        authenticated_pid: u32,
        observed_parent_pid: Option<u32>,
        child: Self,
    ) -> bool {
        self.pid != 0
            && self.pid != child.pid
            && self.pid == authenticated_pid
            && observed_parent_pid == Some(self.pid)
            && self.created != 0
            && self.created < child.created
    }
}

#[cfg(any(target_os = "windows", test))]
fn wait_for_activation(
    completed: std::sync::mpsc::Receiver<()>,
    admitted: impl Fn() -> bool,
) -> Result<(), WasapiLoopbackError> {
    use std::sync::mpsc::RecvTimeoutError;
    use std::time::{Duration, Instant};

    // COM keeps the completion handler alive. Stop waiting when the source
    // closes instead of making End wait longer than its two-second deadline.
    let deadline = Instant::now() + Duration::from_secs(5);
    while admitted() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(WasapiLoopbackError::ActivationTimedOut);
        }
        match completed.recv_timeout(remaining.min(Duration::from_millis(20))) {
            Ok(()) if admitted() => return Ok(()),
            Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    Err(WasapiLoopbackError::ActivationCancelled)
}

#[cfg(target_os = "windows")]
pub use native::ParentProcessExclusion;

#[cfg(target_os = "windows")]
pub mod native {
    use super::*;
    use std::mem::ManuallyDrop;
    use std::os::windows::io::{AsRawHandle, OwnedHandle};
    use std::sync::mpsc::{sync_channel, SyncSender};
    use std::sync::Arc;
    use windows::core::{implement, Interface, Ref};
    use windows::Win32::Foundation::{CloseHandle, E_UNEXPECTED, FILETIME, HANDLE, WAIT_TIMEOUT};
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
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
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
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
                .map_err(|e| WasapiLoopbackError::HResult(e.code().0 as u32))?;
            let mut entry = PROCESSENTRY32W {
                dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            let mut list = Vec::new();
            if Process32FirstW(snap, &mut entry).is_ok() {
                loop {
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
                    if Process32NextW(snap, &mut entry).is_err() {
                        break;
                    }
                }
            }
            let _ = CloseHandle(snap);
            Ok(list)
        }
    }

    pub fn build_activation_params(
        cfg: &LoopbackActivationConfig,
    ) -> AUDIOCLIENT_ACTIVATION_PARAMS {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ending_capture_cancels_pending_activation_before_the_owner_deadline() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::mpsc::sync_channel;
        use std::sync::Arc;
        use std::time::Duration;

        let (complete, pending) = sync_channel(1);
        let admitted = Arc::new(AtomicBool::new(true));
        let capture = Arc::clone(&admitted);
        let (waiting, started) = sync_channel(1);
        let (done, result) = sync_channel(1);
        let worker = std::thread::spawn(move || {
            done.send(wait_for_activation(pending, || {
                let open = capture.load(Ordering::Acquire);
                let _ = waiting.try_send(());
                open
            }))
            .unwrap();
        });
        started.recv_timeout(Duration::from_secs(1)).unwrap();
        admitted.store(false, Ordering::Release);
        let outcome = result.recv_timeout(Duration::from_secs(1));
        let late_callback = complete.try_send(());
        worker.join().unwrap();
        assert!(matches!(
            outcome,
            Ok(Err(WasapiLoopbackError::ActivationCancelled))
        ));
        assert!(late_callback.is_err());
    }

    #[test]
    fn revoked_audio_cannot_consume_an_already_buffered_activation() {
        for still_admitted in [true, false] {
            let (complete, pending) = std::sync::mpsc::sync_channel(1);
            complete.send(()).unwrap();
            let admitted = std::cell::Cell::new(true);
            let result = wait_for_activation(pending, || admitted.replace(still_admitted));
            assert_eq!(result.is_ok(), still_admitted);
        }
    }

    #[test]
    fn picks_chromium_browser_root_and_refuses_silent_widening() {
        let mut procs = vec![
            WinProcessInfo {
                pid: 100,
                parent_pid: 1,
                exe_name: "explorer.exe".into(),
            },
            WinProcessInfo {
                pid: 200,
                parent_pid: 100,
                exe_name: "chrome.exe".into(),
            },
            WinProcessInfo {
                pid: 201,
                parent_pid: 200,
                exe_name: "chrome.exe".into(),
            },
            WinProcessInfo {
                pid: 202,
                parent_pid: 200,
                exe_name: "chrome.exe".into(),
            },
            WinProcessInfo {
                pid: 999,
                parent_pid: 100,
                exe_name: "freely.exe".into(),
            },
        ];
        let cfg = resolve_process_tree_root(&procs, "chrome.exe", 999).unwrap();
        assert_eq!(cfg.target_pid, 200);
        assert_eq!(cfg.mode, ProcessLoopbackMode::IncludeTargetProcessTree);
        assert_eq!(
            cfg.expected_image,
            Some(ExpectedProcessImage::FileName("chrome.exe".into()))
        );

        let err = resolve_process_tree_root(&procs, "Zoom.exe", 999).unwrap_err();
        assert!(matches!(err, WasapiLoopbackError::TargetNotRunning(_)));

        procs.push(WinProcessInfo {
            pid: 400,
            parent_pid: 100,
            exe_name: "chrome.exe".into(),
        });
        let err = resolve_process_tree_root(&procs, "chrome.exe", 999).unwrap_err();
        assert!(matches!(err, WasapiLoopbackError::AmbiguousTarget));
    }

    #[test]
    fn explicit_system_audio_scope_excludes_only_freely() {
        let mut config = all_system_excluding_self(999);
        assert!(config.is_valid_for(999));
        assert!(!config.is_valid_for(200));

        config.mode = ProcessLoopbackMode::IncludeTargetProcessTree;
        assert!(!config.is_valid_for(999));
        assert!(!config.is_valid_for(200));
    }

    fn meeting_process(pid: u32, parent_pid: u32) -> WinProcessInfo {
        WinProcessInfo {
            pid,
            parent_pid,
            exe_name: "meeting.exe".into(),
        }
    }

    fn meeting_image(directory: &str) -> PathBuf {
        let base = if cfg!(windows) { r"C:\" } else { "/" };
        Path::new(base).join(directory).join("meeting.exe")
    }

    #[test]
    fn exact_path_resolves_the_root_when_other_directories_share_the_executable_name() {
        let processes = [
            meeting_process(200, 100),
            meeting_process(201, 200),
            meeting_process(300, 100),
            meeting_process(301, 300),
        ];
        let selected = meeting_image("authorized");
        let other = meeting_image("unrelated");
        assert!(matches!(
            resolve_process_tree_root(&processes, "meeting.exe", 999),
            Err(WasapiLoopbackError::AmbiguousTarget)
        ));
        let (config, handle) =
            resolve_process_tree_root_for_image(&processes, &selected, 999, |pid| {
                Some((pid, if pid < 300 { &selected } else { &other }.clone()))
            })
            .unwrap();
        assert_eq!(config.target_pid, 200);
        assert_eq!(handle, 200);
        assert_eq!(config.mode, ProcessLoopbackMode::IncludeTargetProcessTree);
        let expected = config.expected_image.unwrap();
        assert!(expected.matches(&selected));
        assert!(!expected.matches(&other));
    }

    #[test]
    fn multiple_roots_of_the_exact_image_remain_ambiguous() {
        let processes = [
            meeting_process(200, 100),
            meeting_process(300, 100),
            meeting_process(301, 300),
        ];
        let selected = meeting_image("authorized");
        let other = meeting_image("unrelated");
        // Process 301 belongs to the selected image even though its same-name parent does not.
        let error = resolve_process_tree_root_for_image(&processes, &selected, 999, |pid| {
            Some((pid, if pid == 300 { &other } else { &selected }.clone()))
        })
        .unwrap_err();
        assert!(matches!(error, WasapiLoopbackError::AmbiguousTarget));
    }

    #[test]
    fn own_process_with_an_unrelated_path_does_not_block_the_selected_application() {
        let processes = [meeting_process(200, 100), meeting_process(300, 100)];
        let selected = meeting_image("authorized");
        let own = meeting_image("freely");
        let open = |pid| Some((pid, if pid == 300 { &own } else { &selected }.clone()));
        let (config, _) = resolve_process_tree_root_for_image(&processes, &selected, 300, open)
            .expect("an unrelated path should not affect the selected application");
        assert_eq!(config.target_pid, 200);
        assert!(matches!(
            resolve_process_tree_root_for_image(&processes, &own, 300, open),
            Err(WasapiLoopbackError::InvalidScope)
        ));
    }

    #[test]
    fn unreadable_identity_cannot_disambiguate_an_application() {
        let processes = [meeting_process(200, 100), meeting_process(300, 100)];
        let selected = meeting_image("authorized");
        let error = resolve_process_tree_root_for_image(&processes, &selected, 999, |pid| {
            (pid == 200).then(|| (pid, selected.clone()))
        })
        .unwrap_err();
        assert!(matches!(error, WasapiLoopbackError::InvalidScope));
    }

    #[test]
    fn exclusion_parent_must_be_the_authenticated_older_direct_parent() {
        let parent = ProcessIdentity {
            pid: 42,
            created: 10,
        };
        let child = ProcessIdentity {
            pid: 60,
            created: 20,
        };
        assert!(parent.is_authenticated_parent(42, Some(42), child));
        assert!(!parent.is_authenticated_parent(41, Some(42), child));
        assert!(!parent.is_authenticated_parent(42, Some(41), child));
        assert!(!parent.is_authenticated_parent(42, None, child));
        assert!(!child.is_authenticated_parent(60, Some(60), child));
        for created in [0, 20, 21] {
            let former_or_reused_parent = ProcessIdentity { created, ..parent };
            assert!(!former_or_reused_parent.is_authenticated_parent(42, Some(42), child));
        }
    }
}
