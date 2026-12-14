//! Sample the host and its current decoder process on the same audio schedule.
//! The final pre-stop observation participates in the peak, never in the timed windows.
use super::memory_gate::{MemoryGate, MemoryGateReport};
use super::options::{new_output, Options};
#[cfg(target_os = "windows")]
use super::windows::{ProcessMemorySnapshot, WorkerMonitor};
use super::{WorkerEngine, WorkerIncidents};
use anyhow::Result;
#[cfg(target_os = "macos")]
use freely_platform_mac::ProcessMemorySnapshot;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{BufWriter, Write};

pub(super) const BYTES_PER_MIB: f64 = 1_048_576.0;

#[derive(Clone, Copy, Serialize)]
pub(super) struct WorkerMemory {
    pub(super) rss_bytes: u64,
    #[cfg(target_os = "macos")]
    physical_footprint_bytes: u64,
    #[cfg(target_os = "windows")]
    pub(super) private_usage_bytes: u64,
}

#[derive(Serialize)]
pub(super) struct MemorySample {
    audio_seconds: u64,
    wall_seconds: f64,
    host_pid: u32,
    host: ProcessMemorySnapshot,
    pub(super) worker_pid: Option<u32>,
    worker: Option<WorkerMemory>,
    #[serde(skip_serializing_if = "Option::is_none")]
    worker_incidents: Option<WorkerIncidents>,
}

impl MemorySample {
    fn worker_rss(&self) -> Option<(u32, u64)> {
        self.worker_pid
            .zip(self.worker.map(|memory| memory.rss_bytes))
    }

    fn rss_mib(&self) -> f64 {
        self.host.resident_mib
            + self
                .worker
                .map_or(0.0, |memory| memory.rss_bytes as f64 / BYTES_PER_MIB)
    }
}

#[derive(Default)]
pub(super) struct MemoryObserver {
    trace: Option<BufWriter<File>>,
    gate: Option<MemoryGate>,
    last_incidents: Option<WorkerIncidents>,
    warm_rss: Option<f64>,
    warm_after: f64,
    pub(super) peak_rss_mib: f64,
    #[cfg(target_os = "macos")]
    peak_footprint_mib: f64,
    #[cfg(target_os = "windows")]
    peak_private_mib: f64,
    peak_worker_rss_mib: f64,
    pub(super) worker_samples: u64,
    pub(super) observed_worker_pids: BTreeSet<u32>,
    #[cfg(target_os = "windows")]
    pub(super) monitor: WorkerMonitor,
}

impl MemoryObserver {
    pub(super) fn new(options: &Options) -> Result<Self> {
        let trace = options
            .trace_path
            .as_deref()
            .map(new_output)
            .transpose()?
            .map(BufWriter::new);
        Ok(Self {
            trace,
            gate: options.release_memory_gate.then(MemoryGate::new),
            warm_after: (options.duration.as_secs_f64() * 0.5).min(30.0),
            ..Self::default()
        })
    }

    pub(super) fn record(
        &mut self,
        worker: Option<&WorkerEngine>,
        audio_seconds: u64,
        wall_seconds: f64,
    ) -> Result<f64> {
        let mut observation = self.sample(worker, audio_seconds, wall_seconds)?;
        let rss = observation.rss_mib();
        if let Some(gate) = &mut self.gate {
            gate.record(
                audio_seconds,
                observation.host.resident_bytes,
                observation.worker_rss(),
            );
        }
        if let Some(trace) = &mut self.trace {
            let incidents = worker.map(WorkerEngine::incidents);
            if incidents != self.last_incidents {
                #[cfg(target_os = "macos")]
                let changed = incidents;
                #[cfg(target_os = "windows")]
                let changed = incidents.clone();
                observation.worker_incidents = changed;
                self.last_incidents = incidents;
            }
            serde_json::to_writer(&mut *trace, &observation)?;
            trace.write_all(b"\n")?;
            if observation.worker_incidents.is_some() {
                trace.flush()?;
            }
        }
        if self.warm_rss.is_none() && audio_seconds as f64 >= self.warm_after {
            self.warm_rss = Some(rss);
        }
        Ok(rss)
    }

    pub(super) fn finish_trace(&mut self) -> Result<Option<MemoryGateReport>> {
        if let Some(mut trace) = self.trace.take() {
            trace.flush()?;
        }
        Ok(self.gate.take().map(MemoryGate::finish))
    }

    pub(super) fn worker_exited(&self, pid: u32) -> bool {
        #[cfg(target_os = "macos")]
        {
            child_memory(pid).is_none()
        }
        #[cfg(target_os = "windows")]
        {
            self.monitor.exited(pid)
        }
    }

    pub(super) fn sample(
        &mut self,
        worker: Option<&WorkerEngine>,
        audio_seconds: u64,
        wall_seconds: f64,
    ) -> Result<MemorySample> {
        let host = current_process_memory()?;
        let worker_pid = worker.and_then(WorkerEngine::worker_pid);
        if let Some(pid) = worker_pid {
            self.observed_worker_pids.insert(pid);
        }
        #[cfg(target_os = "macos")]
        let child = worker_pid.and_then(child_memory);
        #[cfg(target_os = "windows")]
        let child = worker_pid.and_then(|pid| self.monitor.sample(pid));
        if let Some(memory) = child {
            self.peak_worker_rss_mib = self
                .peak_worker_rss_mib
                .max(memory.rss_bytes as f64 / BYTES_PER_MIB);
            self.worker_samples += 1;
        }
        let sample = MemorySample {
            audio_seconds,
            wall_seconds,
            host_pid: std::process::id(),
            host,
            worker_pid,
            worker: child,
            worker_incidents: None,
        };
        self.peak_rss_mib = self.peak_rss_mib.max(sample.rss_mib());
        #[cfg(target_os = "macos")]
        {
            self.peak_footprint_mib = self.peak_footprint_mib.max(
                host.phys_footprint_mib
                    + child.map_or(0.0, |m| m.physical_footprint_bytes as f64 / BYTES_PER_MIB),
            );
        }
        #[cfg(target_os = "windows")]
        {
            self.peak_private_mib = self.peak_private_mib.max(
                (host.private_usage_bytes as f64
                    + child.map_or(0.0, |m| m.private_usage_bytes as f64))
                    / BYTES_PER_MIB,
            );
        }
        Ok(sample)
    }

    pub(super) fn summary(
        &self,
        isolated: bool,
        baseline: ProcessMemorySnapshot,
        before_stop: &MemorySample,
        after_stop: ProcessMemorySnapshot,
    ) -> Value {
        let rss_before_stop = before_stop.rss_mib();
        let warm_rss = self.warm_rss.unwrap_or(rss_before_stop);
        let mut memory = json!({
            "active_accounting": if isolated { "RSS sum of host and worker" } else { "host RSS" },
            "baseline_rss": (baseline.resident_mib * 100.0).round() / 100.0,
            "warm_rss": (warm_rss * 100.0).round() / 100.0,
            "rss_growth_after_warm_percent": (warm_rss > 0.0)
                .then(|| (rss_before_stop - warm_rss) / warm_rss * 100.0),
            "before_stop_rss": (rss_before_stop * 100.0).round() / 100.0,
            "peak_active_rss": (self.peak_rss_mib * 100.0).round() / 100.0,
            "peak_worker_rss": (self.peak_worker_rss_mib * 100.0).round() / 100.0,
            "after_stop_rss": (after_stop.resident_mib * 100.0).round() / 100.0,
        });
        #[cfg(target_os = "macos")]
        {
            memory["peak_active_footprint"] =
                ((self.peak_footprint_mib * 100.0).round() / 100.0).into();
            memory["host_neural_nofootprint_peak"] =
                serde_json::json!(before_stop.host.neural_nofootprint_peak_mib);
            memory["after_stop_footprint"] =
                ((after_stop.phys_footprint_mib * 100.0).round() / 100.0).into();
            memory["after_stop_internal"] = serde_json::json!(after_stop.internal_mib);
            memory["after_stop_external"] = serde_json::json!(after_stop.external_mib);
            memory["after_stop_reusable"] = serde_json::json!(after_stop.reusable_mib);
        }
        #[cfg(target_os = "windows")]
        {
            memory["active_accounting"] = "sum of host and worker Win32 working sets".into();
            memory["peak_active_private_commit_mib"] = self.peak_private_mib.into();
            memory["host_before_stop_private_commit_mib"] =
                (before_stop.host.private_usage_bytes as f64 / BYTES_PER_MIB).into();
            memory["host_after_stop_private_commit_mib"] =
                (after_stop.private_usage_bytes as f64 / BYTES_PER_MIB).into();
        }
        memory
    }
}

#[cfg(target_os = "macos")]
pub(super) fn current_process_memory() -> Result<ProcessMemorySnapshot> {
    Ok(freely_platform_mac::current_process_memory())
}

#[cfg(target_os = "windows")]
pub(super) fn current_process_memory() -> Result<ProcessMemorySnapshot> {
    super::windows::current_process_memory()
}

#[cfg(target_os = "macos")]
fn child_memory(pid: u32) -> Option<WorkerMemory> {
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v4>::uninit();
    // RUSAGE_INFO_V4 writes one rusage_info_v4 to the caller's buffer.
    let status = unsafe {
        libc::proc_pid_rusage(
            libc::pid_t::try_from(pid).ok()?,
            libc::RUSAGE_INFO_V4,
            info.as_mut_ptr().cast(),
        )
    };
    if status != 0 {
        return None;
    }
    let info = unsafe { info.assume_init() };
    Some(WorkerMemory {
        rss_bytes: info.ri_resident_size,
        physical_footprint_bytes: info.ri_phys_footprint,
    })
}
