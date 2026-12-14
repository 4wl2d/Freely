//! Core ML load, cancellation and allocator measurements for the direct replay.
use super::create_evidence;
use anyhow::{ensure, Result};
use freely_platform_mac::{current_process_memory, CoreMlTdtEngine, ProcessMemorySnapshot};
use freely_stt::{SingleModelWorker, SpeechEngine, SpeechHypothesis, SttError, SttSource};
use serde_json::json;
use std::io::Write;
use std::path::Path;
use std::process::{self, Command};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

pub(super) fn capture_memory_map(path: &Path) -> Result<Option<i32>> {
    let memory_map = Command::new("/usr/bin/vmmap")
        .args(["-summary", &process::id().to_string()])
        .output()?;
    let mut log = create_evidence(path)?;
    log.write_all(&memory_map.stdout)?;
    log.write_all(&memory_map.stderr)?;
    Ok(memory_map.status.code())
}

pub(super) fn probe_unload(pcm: &[f32], model_dir: &Path, map_path: &Path) -> Result<()> {
    extern "C" {
        fn malloc_zone_pressure_relief(zone: *mut libc::c_void, goal: usize) -> usize;
    }
    let engine = Arc::new(CoreMlTdtEngine::new(model_dir));
    let worker = SingleModelWorker::new(engine.clone());
    let baseline = checked_memory()?;
    engine.ensure_loaded()?;
    let loaded = checked_memory()?;
    let hypothesis = worker
        .submit(SttSource::SystemAudio, 1, pcm.to_vec())
        .recv()?;
    let active = checked_memory()?;
    worker.unload_sync();
    ensure!(!engine.is_loaded(), "worker retained the loaded model");
    thread::sleep(Duration::from_millis(200));
    let unloaded = checked_memory()?;
    worker.shutdown();
    let stopped_worker = checked_memory()?;
    let vmmap_exit = capture_memory_map(map_path)?;
    // Ask the allocator to release unused pages for diagnosis, after the
    // benchmark's regular unload sample has already been taken.
    let released_bytes = unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
    let after_pressure_relief = checked_memory()?;
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "baseline": baseline,
            "loaded": loaded,
            "active": active,
            "after_unload": unloaded,
            "after_worker_shutdown": stopped_worker,
            "vmmap_exit": vmmap_exit,
            "allocator_released_bytes": released_bytes,
            "after_pressure_relief": after_pressure_relief,
            "inference_tokens": hypothesis.token_count,
            "inference_ms": hypothesis.processing_ms,
        }))?
    );
    Ok(())
}

pub(super) struct ObservedEngine {
    core: CoreMlTdtEngine,
    started: AtomicUsize,
    active: AtomicBool,
}

impl ObservedEngine {
    pub(super) fn new(model_dir: &Path) -> Self {
        Self {
            core: CoreMlTdtEngine::new(model_dir),
            started: AtomicUsize::new(0),
            active: AtomicBool::new(false),
        }
    }
}

impl SpeechEngine for ObservedEngine {
    fn ensure_loaded(&self) -> Result<(), SttError> {
        self.core.ensure_loaded()
    }

    fn unload(&self) {
        self.core.unload();
    }

    fn is_loaded(&self) -> bool {
        self.core.is_loaded()
    }

    fn backend_name(&self) -> &'static str {
        self.core.backend_name()
    }

    fn transcribe(
        &self,
        samples: &[f32],
        cancel: &AtomicBool,
    ) -> Result<SpeechHypothesis, SttError> {
        self.active.store(true, Ordering::Release);
        self.started.fetch_add(1, Ordering::Release);
        let result = self.core.transcribe(samples, cancel);
        self.active.store(false, Ordering::Release);
        result
    }
}

pub(super) struct Peaks {
    pub(super) rss: u64,
    pub(super) footprint: u64,
}

impl Peaks {
    pub(super) fn new() -> Self {
        let memory = current_process_memory();
        Self {
            rss: memory.resident_bytes,
            footprint: memory.phys_footprint_bytes,
        }
    }

    pub(super) fn sample(&mut self) {
        let memory = current_process_memory();
        self.rss = self.rss.max(memory.resident_bytes);
        self.footprint = self.footprint.max(memory.phys_footprint_bytes);
    }
}

#[derive(serde::Serialize)]
pub(super) struct CancellationAttempt {
    delay_ms: u64,
    active: bool,
    cancelled: bool,
    termination_ms: f64,
}

pub(super) fn cancellation(
    engine: &ObservedEngine,
    worker: &SingleModelWorker,
    pcm: &[f32],
) -> Result<Vec<CancellationAttempt>> {
    let mut attempts = Vec::new();
    for delay in [5, 20, 50].into_iter().cycle().take(9) {
        let started = engine.started.load(Ordering::Acquire);
        let handle = worker.submit(SttSource::SystemAudio, 3, pcm.to_vec());
        let deadline = Instant::now() + Duration::from_secs(2);
        while engine.started.load(Ordering::Acquire) == started {
            ensure!(Instant::now() < deadline, "inference did not start");
            thread::sleep(Duration::from_micros(100));
        }
        thread::sleep(Duration::from_millis(delay));
        let active = engine.active.load(Ordering::Acquire);
        let start = Instant::now();
        handle.cancel();
        let cancelled = match handle.recv() {
            Err(SttError::Cancelled) => true,
            Ok(_) => false,
            Err(error) => return Err(error.into()),
        };
        attempts.push(CancellationAttempt {
            delay_ms: delay,
            active,
            cancelled,
            termination_ms: start.elapsed().as_secs_f64() * 1_000.0,
        });
    }
    Ok(attempts)
}

pub(super) fn checked_memory() -> Result<ProcessMemorySnapshot> {
    let value = current_process_memory();
    ensure!(
        value.resident_bytes > 0 && value.phys_footprint_bytes > 0,
        "process memory measurement failed"
    );
    Ok(value)
}
