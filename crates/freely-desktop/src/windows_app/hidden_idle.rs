//! External observer for the installed Windows End and Hide acceptance gate.

use super::display_share_control::{self, Command, ControlFailure, HiddenIdleStatus, Status};
use anyhow::{bail, ensure, Context, Result};
use freely_storage::{DesktopSettingsStore, DisplayShareMode, DisplayShareStore};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::mem::size_of;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::time::{sleep, sleep_until, Instant};
use windows::core::{BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, WAIT_TIMEOUT};
use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JobObjectBasicProcessIdList,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::SystemInformation::{
    IMAGE_FILE_MACHINE, IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64,
    IMAGE_FILE_MACHINE_UNKNOWN,
};
use windows::Win32::System::Threading::{
    CreateProcessW, IsWow64Process2, OpenProcess, ResumeThread, TerminateProcess,
    WaitForSingleObject, CREATE_SUSPENDED, PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
    STARTUPINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
};

const CYCLE_COUNT: usize = 10;
const DELAYS_MS: [u64; 2] = [2_000, 30_000];
const WORKING_SET_LIMIT_BYTES: u64 = 30 * 1024 * 1024;
const MAX_LATE_MS: u64 = 125;
const READY_POLL: Duration = Duration::from_millis(80);
const CYCLE_TIMEOUT: Duration = Duration::from_secs(600);
const PID_CAPACITY: usize = 64;

#[derive(Serialize)]
struct Report {
    schema_version: u8,
    architecture: &'static str,
    executable_sha256: String,
    owner_pid: u32,
    working_set_limit_bytes: u64,
    max_sample_lateness_ms: u64,
    cycles: Vec<Cycle>,
    passed: bool,
    error: Option<String>,
}

#[derive(Serialize)]
struct Cycle {
    capture_end_tick: u64,
    hide_generation: u64,
    samples: Vec<Sample>,
}

#[derive(Serialize)]
struct Sample {
    target_delay_ms: u64,
    started_ms: u128,
    completed_ms: u128,
    total_working_set_bytes: u64,
    processes: Vec<ProcessSample>,
}

#[derive(Serialize)]
struct ProcessSample {
    pid: u32,
    working_set_bytes: u64,
}

impl Sample {
    fn passed(&self) -> bool {
        !self.processes.is_empty()
            && self.started_ms >= u128::from(self.target_delay_ms)
            && self.completed_ms <= u128::from(self.target_delay_ms + MAX_LATE_MS)
            && self.total_working_set_bytes <= WORKING_SET_LIMIT_BYTES
    }
}

pub(super) fn run(mut args: impl Iterator<Item = std::ffi::OsString>) -> Result<()> {
    let output = PathBuf::from(args.next().context("missing hidden-idle report path")?);
    let expected = args.next().context("missing installed EXE SHA-256")?;
    let expected = expected.to_str().context("invalid installed EXE SHA-256")?;
    ensure!(
        output.is_absolute() && output.file_name().is_some() && args.next().is_none(),
        "--hidden-idle-audit requires an absolute new report path and the installed EXE SHA-256"
    );
    ensure!(
        expected.len() == 64 && expected.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "installed EXE SHA-256 must be 64 hexadecimal digits"
    );
    let executable = std::env::current_exe()?.canonicalize()?;
    // Keep the image pinned for the full test so it cannot be replaced between hashing and launch.
    let mut image = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .open(&executable)?;
    let executable_sha256 = sha256(&mut image)?;
    ensure!(
        expected.eq_ignore_ascii_case(&executable_sha256),
        "the installed Freely executable does not match its expected SHA-256"
    );
    let directory = DesktopSettingsStore::default_directory()?;
    {
        let owner = DisplayShareStore::open(&directory)
            .context("close Freely before starting the hidden-idle audit")?;
        ensure!(
            owner.mode() == DisplayShareMode::Inactive,
            "recover the hidden Freely panel before starting the audit"
        );
    }
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)
        .context("create the hidden-idle report")?;
    let mut file = io::BufWriter::new(file);
    let mut report = Report {
        schema_version: 1,
        architecture: std::env::consts::ARCH,
        executable_sha256,
        owner_pid: 0,
        working_set_limit_bytes: WORKING_SET_LIMIT_BYTES,
        max_sample_lateness_ms: MAX_LATE_MS,
        cycles: Vec::with_capacity(CYCLE_COUNT),
        passed: false,
        error: None,
    };
    let result = (|| {
        let application = ContainedApplication::start(&executable)?;
        report.owner_pid = application.pid;
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(measure(&directory, &application, &mut report.cycles))
    })();
    report.passed = result.is_ok()
        && report.cycles.len() == CYCLE_COUNT
        && report.cycles.iter().all(|cycle| {
            cycle.samples.len() == DELAYS_MS.len() && cycle.samples.iter().all(Sample::passed)
        });
    report.error = result
        .as_ref()
        .err()
        .map(|error| format!("{error:#}"))
        .or_else(|| {
            (!report.passed).then(|| "A sample missed its checkpoint or exceeded 30 MiB.".into())
        });
    serde_json::to_writer_pretty(&mut file, &report)?;
    writeln!(file)?;
    file.flush()?;
    file.get_ref().sync_all()?;
    result?;
    ensure!(report.passed, "the Windows hidden-idle release gate failed");
    Ok(())
}

fn sha256(file: &mut File) -> Result<String> {
    let mut hasher = Sha256::new();
    let mut buffer = [0; 16 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let mut hex = String::with_capacity(64);
    for byte in hasher.finalize() {
        write!(&mut hex, "{byte:02x}")?;
    }
    Ok(hex)
}

async fn measure(
    directory: &Path,
    app: &ContainedApplication,
    cycles: &mut Vec<Cycle>,
) -> Result<()> {
    let mut previous_end = 0;
    for number in 1..=CYCLE_COUNT {
        println!("Cycle {number}/{CYCLE_COUNT}: start a meeting, End it, then Hide Freely.");
        let deadline = Instant::now() + CYCLE_TIMEOUT;
        let proof = loop {
            ensure!(
                Instant::now() < deadline,
                "timed out waiting for a completed capture, End, and Hide"
            );
            app.check_alive()?;
            if let Some(status) = owner_status(directory, app.pid).await? {
                if let Some(proof) = ready(&status).filter(|proof| {
                    proof
                        .capture_end_tick
                        .is_some_and(|tick| tick > previous_end)
                }) {
                    break proof;
                }
            }
            sleep(READY_POLL).await;
        };
        // The clock starts at the first same-owner acknowledgment of verified concealment.
        let hidden_at = Instant::now();
        previous_end = proof
            .capture_end_tick
            .context("missing capture End proof")?;
        cycles.push(Cycle {
            capture_end_tick: previous_end,
            hide_generation: proof.hide_generation,
            samples: Vec::with_capacity(DELAYS_MS.len()),
        });
        let cycle = cycles.last_mut().context("missing hidden-idle cycle")?;
        for delay_ms in DELAYS_MS {
            sleep_until(hidden_at + Duration::from_millis(delay_ms)).await;
            let started_ms = hidden_at.elapsed().as_millis();
            let processes = app.sample()?;
            let completed_ms = hidden_at.elapsed().as_millis();
            let total_working_set_bytes = processes.iter().try_fold(0u64, |total, process| {
                total
                    .checked_add(process.working_set_bytes)
                    .context("working set total overflow")
            })?;
            let readback = owner_status(directory, app.pid).await?;
            ensure!(
                readback.as_ref().and_then(ready) == Some(proof),
                "Freely interrupted the verified hidden interval"
            );
            cycle.samples.push(Sample {
                target_delay_ms: delay_ms,
                started_ms,
                completed_ms,
                total_working_set_bytes,
                processes,
            });
        }
        if number != CYCLE_COUNT {
            println!("Samples recorded. End Display Sharing, then Show Freely for the next cycle.");
        }
    }
    Ok(())
}

async fn owner_status(directory: &Path, pid: u32) -> Result<Option<Status>> {
    match display_share_control::request(directory, Command::HiddenIdleStatus).await {
        Ok(Ok(status)) => {
            ensure!(
                status
                    .hidden_idle
                    .is_some_and(|proof| proof.owner_pid == pid),
                "the display control owner is not the process launched by this audit"
            );
            Ok(Some(status))
        }
        Ok(Err(ControlFailure::Busy)) => Ok(None),
        Ok(Err(error)) => bail!("the display control owner refused audit status ({error:?})"),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::NotConnected
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

fn ready(status: &Status) -> Option<HiddenIdleStatus> {
    status.hidden_idle.filter(|proof| {
        status.active
            && status.ready
            && status.visible_windows == 0
            && proof.hide_generation != 0
            && proof.capture_end_tick.is_some()
    })
}

struct ContainedApplication {
    job: OwnedHandle,
    process: OwnedHandle,
    pid: u32,
}

impl ContainedApplication {
    fn start(executable: &Path) -> Result<Self> {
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
        // The real application starts suspended and receives no audit arguments or handles.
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
            // Assignment failed. Terminate only the suspended process created by this audit.
            unsafe { TerminateProcess(handle(&process), 1) }
                .context("terminate the uncontained suspended test process")?;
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
            "resume the native Freely window after assigning the audit Job"
        );
        Ok(Self {
            job,
            process,
            pid: info.dwProcessId,
        })
    }

    fn check_alive(&self) -> Result<()> {
        ensure!(
            unsafe { WaitForSingleObject(handle(&self.process), 0) } == WAIT_TIMEOUT,
            "the contained Freely owner exited before the gate completed"
        );
        Ok(())
    }

    fn pids(&self) -> Result<Vec<u32>> {
        #[repr(C)]
        struct JobProcesses {
            assigned: u32,
            returned: u32,
            pids: [usize; PID_CAPACITY],
        }
        let mut list = JobProcesses {
            assigned: 0,
            returned: 0,
            pids: [0; PID_CAPACITY],
        };
        // The Win32 list begins with two DWORDs followed by an ULONG_PTR for each PID.
        // A capped/incomplete query fails the sample rather than omitting any members.
        unsafe {
            QueryInformationJobObject(
                Some(handle(&self.job)),
                JobObjectBasicProcessIdList,
                std::ptr::addr_of_mut!(list).cast(),
                size_of::<JobProcesses>() as u32,
                None,
            )
        }
        .context("enumerate all processes in Freely's audit Job")?;
        ensure!(
            list.returned == list.assigned && list.returned as usize <= PID_CAPACITY,
            "incomplete Freely Job process inventory"
        );
        let mut pids = list.pids[..list.returned as usize]
            .iter()
            .map(|pid| u32::try_from(*pid))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        pids.sort_unstable();
        ensure!(
            pids.contains(&self.pid)
                && !pids.contains(&0)
                && !pids.windows(2).any(|pair| pair[0] == pair[1]),
            "invalid Freely Job process inventory"
        );
        Ok(pids)
    }

    fn sample(&self) -> Result<Vec<ProcessSample>> {
        self.check_alive()?;
        let pids = self.pids()?;
        let mut readings = Vec::with_capacity(pids.len());
        for pid in &pids {
            let process =
                owned(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, *pid) }?);
            let mut member = BOOL(0);
            unsafe { IsProcessInJob(handle(&process), Some(handle(&self.job)), &mut member) }?;
            ensure!(
                member.as_bool(),
                "process identity changed while reading the Freely Job"
            );
            let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            let mut counters = PROCESS_MEMORY_COUNTERS {
                cb: size,
                ..Default::default()
            };
            unsafe { GetProcessMemoryInfo(handle(&process), &mut counters, size) }
                .context("read the Win32 working set of an owned Freely process")?;
            ensure!(
                counters.WorkingSetSize != 0,
                "an owned working set is unavailable"
            );
            readings.push(ProcessSample {
                pid: *pid,
                working_set_bytes: counters.WorkingSetSize as u64,
            });
        }
        ensure!(
            visible_windows(&pids)? == 0,
            "an owned Freely process still has a visible window"
        );
        ensure!(
            self.pids()? == pids,
            "the Freely Job inventory changed during a sample"
        );
        self.check_alive()?;
        Ok(readings)
    }
}

fn visible_windows(pids: &[u32]) -> Result<usize> {
    struct Inventory<'a> {
        pids: &'a [u32],
        visible: usize,
    }
    unsafe extern "system" fn count(hwnd: HWND, data: LPARAM) -> BOOL {
        let inventory = unsafe { &mut *(data.0 as *mut Inventory<'_>) };
        let mut pid = 0;
        if unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) } != 0
            && inventory.pids.binary_search(&pid).is_ok()
            && unsafe { IsWindowVisible(hwnd) }.as_bool()
        {
            inventory.visible += 1;
        }
        BOOL(1)
    }
    let mut inventory = Inventory { pids, visible: 0 };
    // Win32 enumerates synchronously while the borrowed PID list is valid.
    unsafe {
        EnumWindows(
            Some(count),
            LPARAM(std::ptr::addr_of_mut!(inventory) as isize),
        )
    }?;
    Ok(inventory.visible)
}

fn wide(value: &OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    value.encode_wide().chain([0]).collect()
}

fn owned(handle: HANDLE) -> OwnedHandle {
    // Every caller has received a new, non-pseudo Win32 handle.
    unsafe { OwnedHandle::from_raw_handle(handle.0) }
}

fn handle(owned: &OwnedHandle) -> HANDLE {
    HANDLE(owned.as_raw_handle())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sampling_requires_completed_capture_end_and_native_hide_readiness() {
        let proof = HiddenIdleStatus {
            owner_pid: 42,
            capture_end_tick: Some(10),
            hide_generation: 1,
        };
        let mut status = Status {
            active: true,
            ready: true,
            mode: DisplayShareMode::Active,
            reason: None,
            visible_windows: 0,
            hidden_idle: Some(proof),
        };
        assert_eq!(ready(&status), Some(proof));
        status.hidden_idle.as_mut().unwrap().capture_end_tick = None;
        assert_eq!(ready(&status), None);
        status.hidden_idle = Some(proof);
        status.visible_windows = 1;
        assert_eq!(ready(&status), None);
        status.visible_windows = 0;
        status.ready = false;
        assert_eq!(ready(&status), None);
    }

    #[test]
    fn threshold_and_sampling_window_are_both_required() {
        let mut sample = Sample {
            target_delay_ms: 2_000,
            started_ms: 2_000,
            completed_ms: 2_125,
            total_working_set_bytes: WORKING_SET_LIMIT_BYTES,
            processes: vec![],
        };
        assert!(!sample.passed());
        sample.processes.push(ProcessSample {
            pid: 42,
            working_set_bytes: WORKING_SET_LIMIT_BYTES,
        });
        assert!(sample.passed());
        sample.total_working_set_bytes += 1;
        assert!(!sample.passed());
        sample.total_working_set_bytes -= 1;
        sample.completed_ms += 1;
        assert!(!sample.passed());
        sample.completed_ms = 2_000;
        sample.started_ms -= 1;
        assert!(!sample.passed());
    }
}
