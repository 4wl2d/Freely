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
    pub(crate) expected_image: Option<String>,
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

    let matching: Vec<&WinProcessInfo> = processes
        .iter()
        .filter(|p| p.pid != 0 && p.pid != own_pid && p.exe_name.eq_ignore_ascii_case(needle))
        .collect();

    // An audio helper usually has a same-image parent within the selected application tree.
    let matching_pids: std::collections::HashSet<u32> = matching.iter().map(|p| p.pid).collect();
    let mut roots = matching
        .iter()
        .filter(|p| !matching_pids.contains(&p.parent_pid));
    let root = roots
        .next()
        .ok_or_else(|| WasapiLoopbackError::TargetNotRunning(needle.to_string()))?;
    if roots.next().is_some() {
        return Err(WasapiLoopbackError::AmbiguousTarget);
    }
    Ok(LoopbackActivationConfig {
        target_pid: root.pid,
        mode: ProcessLoopbackMode::IncludeTargetProcessTree,
        expected_image: Some(root.exe_name.clone()),
    })
}

pub fn all_system_excluding_self(own_pid: u32) -> LoopbackActivationConfig {
    LoopbackActivationConfig {
        target_pid: own_pid,
        mode: ProcessLoopbackMode::ExcludeTargetProcessTree,
        expected_image: None,
    }
}

#[cfg(target_os = "windows")]
pub mod native {
    use super::*;
    use std::mem::ManuallyDrop;
    use std::sync::mpsc::{sync_channel, SyncSender};
    use std::time::Duration;
    use windows::core::{implement, Interface, Ref};
    use windows::Win32::Foundation::{CloseHandle, E_UNEXPECTED};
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
    use windows::Win32::System::Variant::VT_BLOB;

    #[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
    struct ActivationCompleted {
        notify: SyncSender<()>,
        // The OS holds the completion handler until it finishes activation, including on timeout.
        _params: Box<AUDIOCLIENT_ACTIVATION_PARAMS>,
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
    ) -> Result<IAudioClient, WasapiLoopbackError> {
        if !cfg.is_valid_for(std::process::id()) {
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
        }
        .into();
        let operation = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&activation),
            &callback,
        )
        .map_err(hresult)?;
        completed
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| WasapiLoopbackError::ActivationTimedOut)?;
        let mut status = E_UNEXPECTED;
        let mut interface = None;
        operation
            .GetActivateResult(&mut status, &mut interface)
            .map_err(hresult)?;
        status.ok().map_err(hresult)?;
        interface
            .ok_or(WasapiLoopbackError::HResult(E_UNEXPECTED.0 as u32))?
            .cast()
            .map_err(hresult)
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
        assert_eq!(cfg.expected_image.as_deref(), Some("chrome.exe"));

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
}
