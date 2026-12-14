use super::memory::{WorkerMemory, BYTES_PER_MIB};
use super::options::OrtMode;
use super::WorkerEngine;
use ::windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use ::windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use ::windows::Win32::System::SystemInformation::{
    IMAGE_FILE_MACHINE, IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64,
    IMAGE_FILE_MACHINE_UNKNOWN,
};
use ::windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessInformation, IsWow64Process2, OpenProcess, ProcessMachineTypeInfo,
    WaitForSingleObject, PROCESS_MACHINE_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE,
};
use anyhow::{ensure, Context, Result};
use freely_desktop::local_speech::ResolvedLocalSpeech;
use freely_storage::{DesktopLocalSpeechModel, DesktopSettingsStore};
use serde::Serialize;
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

#[derive(Clone, Copy, Serialize)]
pub(super) struct ProcessMemorySnapshot {
    pub resident_bytes: u64,
    pub resident_mib: f64,
    pub private_usage_bytes: u64,
}

fn process_memory(handle: HANDLE) -> Result<ProcessMemorySnapshot> {
    let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    let mut counters = PROCESS_MEMORY_COUNTERS_EX {
        cb: size,
        ..Default::default()
    };
    // The extended Win32 struct starts with PROCESS_MEMORY_COUNTERS; cb selects the full layout.
    unsafe { GetProcessMemoryInfo(handle, std::ptr::addr_of_mut!(counters).cast(), size) }
        .context("read Windows process working set and private commit")?;
    Ok(ProcessMemorySnapshot {
        resident_bytes: counters.WorkingSetSize as u64,
        resident_mib: counters.WorkingSetSize as f64 / BYTES_PER_MIB,
        private_usage_bytes: counters.PrivateUsage as u64,
    })
}

pub(super) fn current_process_memory() -> Result<ProcessMemorySnapshot> {
    // GetCurrentProcess returns a borrowed pseudo-handle.
    process_memory(unsafe { GetCurrentProcess() })
}

#[derive(Serialize)]
pub(super) struct NativeArchitecture {
    process_machine: u16,
    native_machine: u16,
}

fn require_native_process(handle: HANDLE) -> Result<NativeArchitecture> {
    let mut wow64_machine = IMAGE_FILE_MACHINE::default();
    let mut native_machine = IMAGE_FILE_MACHINE::default();
    let mut process = PROCESS_MACHINE_INFORMATION::default();
    // The Win32 functions write only the initialized caller-owned arguments.
    unsafe {
        IsWow64Process2(handle, &mut wow64_machine, Some(&mut native_machine))
            .context("read native Windows architecture")?;
        GetProcessInformation(
            handle,
            ProcessMachineTypeInfo,
            std::ptr::addr_of_mut!(process).cast(),
            size_of::<PROCESS_MACHINE_INFORMATION>() as u32,
        )
        .context("read Windows process architecture")?;
    }
    let expected = match std::env::consts::ARCH {
        "x86_64" => IMAGE_FILE_MACHINE_AMD64,
        "aarch64" => IMAGE_FILE_MACHINE_ARM64,
        _ => anyhow::bail!("Windows speech replay supports only x64 and ARM64 builds"),
    };
    ensure!(
        wow64_machine == IMAGE_FILE_MACHINE_UNKNOWN
            && process.ProcessMachine == expected
            && native_machine == expected,
        "Windows speech replay requires a native {} process and operating system",
        std::env::consts::ARCH
    );
    Ok(NativeArchitecture {
        process_machine: process.ProcessMachine.0,
        native_machine: native_machine.0,
    })
}

#[derive(Default)]
pub(super) struct WorkerMonitor(Option<(u32, OwnedHandle)>);

impl WorkerMonitor {
    pub(super) fn attach(&mut self, pid: u32) -> Result<NativeArchitecture> {
        // Restricted handle permits querying and waiting, never terminating or writing the worker.
        let raw = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                false,
                pid,
            )
        }
        .context("open the Windows speech worker process handle")?;
        let handle = unsafe { OwnedHandle::from_raw_handle(raw.0) };
        let architecture = require_native_process(raw)?;
        ensure!(
            unsafe { WaitForSingleObject(raw, 0) } == WAIT_TIMEOUT,
            "the Windows speech worker exited before replay"
        );
        self.0 = Some((pid, handle));
        Ok(architecture)
    }

    pub(super) fn sample(&mut self, pid: u32) -> Option<WorkerMemory> {
        if self.0.as_ref().is_none_or(|(attached, _)| *attached != pid) {
            self.attach(pid).ok()?;
        }
        let (_, handle) = self.0.as_ref()?;
        let handle = HANDLE(handle.as_raw_handle());
        if unsafe { WaitForSingleObject(handle, 0) } != WAIT_TIMEOUT {
            return None;
        }
        let memory = process_memory(handle).ok()?;
        Some(WorkerMemory {
            rss_bytes: memory.resident_bytes,
            private_usage_bytes: memory.private_usage_bytes,
        })
    }

    pub(super) fn exited(&self, pid: u32) -> bool {
        self.0.as_ref().is_some_and(|(attached, handle)| {
            *attached == pid
                && unsafe { WaitForSingleObject(HANDLE(handle.as_raw_handle()), 0) }
                    == WAIT_OBJECT_0
        })
    }
}

#[derive(Serialize)]
pub(super) struct ModelIdentity {
    id: String,
    revision: String,
}

pub(super) fn prepare_engine(
    model_root: Option<PathBuf>,
    mode: OrtMode,
) -> Result<(WorkerEngine, NativeArchitecture, Vec<ModelIdentity>)> {
    let architecture = require_native_process(unsafe { GetCurrentProcess() })?;
    let model_root = match model_root {
        Some(path) => path,
        None => DesktopSettingsStore::default_directory()?.join("Models"),
    };
    ensure!(model_root.is_absolute(), "--model-root must be absolute");
    let model =
        ResolvedLocalSpeech::resolve_windows(&DesktopLocalSpeechModel::Parakeet, &model_root)
            .context("resolve the bundled Windows Parakeet manifests")?;
    model
        .verify_installed(&AtomicBool::new(false))
        .context("verify Windows Parakeet files before replay")?;
    let manifests = model
        .installers()
        .map(|installer| ModelIdentity {
            id: installer.manifest.id.clone(),
            revision: installer.manifest.revision.clone(),
        })
        .collect();
    let executable = std::env::current_exe()?;
    let engine = match mode {
        OrtMode::Default => WorkerEngine::new(&model_root, executable),
        OrtMode::NoSpinning => WorkerEngine::new_without_intra_op_spinning(&model_root, executable),
        OrtMode::CropActualMel => {
            WorkerEngine::new_with_cropped_actual_mel(&model_root, executable)
        }
        OrtMode::CropPartialMel => {
            WorkerEngine::new_with_cropped_partial_actual_mel(&model_root, executable)
        }
    };
    Ok((engine, architecture, manifests))
}
