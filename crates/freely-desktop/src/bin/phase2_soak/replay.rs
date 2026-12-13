#[path = "memory_gate.rs"]
mod memory_gate;
#[cfg(target_os = "windows")]
#[path = "windows.rs"]
mod windows;

use self::memory_gate::MemoryGate;
use anyhow::{ensure, Context, Result};
use freely_audio::{
    monotonic_uptime_seconds, AudioIngress, SourcePipeline, WorkerTranscriberAdapter,
};
use freely_core::{
    AudioDiscontinuity, AudioSource, ConversationEngine, SessionEpoch, SessionId, SourceEpoch,
    TranscriptEvent,
};
#[cfg(target_os = "macos")]
use freely_mac_host::local::application_directory;
#[cfg(target_os = "macos")]
use freely_platform_mac::{
    CoreMlProcessEngine as WorkerEngine, CoreMlTdtEngine, CoreMlWorkerIncidents as WorkerIncidents,
    ProcessMemorySnapshot,
};
#[cfg(target_os = "windows")]
use freely_platform_win::{
    OrtProcessEngine as WorkerEngine, OrtWorkerIncidents as WorkerIncidents,
};
#[cfg(target_os = "macos")]
use freely_stt::{ModelInstaller, ModelManifest};
use freely_stt::{SingleModelWorker, SpeechEngine};
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Seek, Write};
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(target_os = "windows")]
use self::windows::{current_process_memory, ProcessMemorySnapshot, WorkerMonitor};

#[cfg(target_os = "macos")]
const MODEL_MANIFEST: &[u8] =
    include_bytes!("../../../../../Resources/Models/macos-parakeet-v3.json");
const BYTES_PER_MIB: f64 = 1_048_576.0;
const INPUT_QUEUE_SECONDS: f64 = 2.0;
const SAMPLES_PER_FRAME: usize = 320;
const FRAMES_PER_SECOND: usize = 50;
const MAX_GAP_SAMPLES: usize = 16;

#[derive(Default)]
struct GapLog {
    count: u64,
    samples: Vec<AudioDiscontinuity>,
}

fn record_gap(events: &Mutex<GapLog>, event: &TranscriptEvent) {
    let TranscriptEvent::Gap(gap) = event else {
        return;
    };
    let mut log = events.lock();
    log.count += 1;
    if log.samples.len() < MAX_GAP_SAMPLES {
        eprintln!(
            "audio gap · {:?} · {} · {:.3}–{:.3} s",
            gap.source,
            gap.cause.raw_value(),
            gap.start_time,
            gap.end_time
        );
        log.samples.push(gap.clone());
    }
}

#[derive(Default, Serialize)]
struct TranscriptCoverage {
    final_segments: u64,
    last_final_end_seconds: Option<f64>,
}

impl TranscriptCoverage {
    fn record(&mut self, event: &TranscriptEvent) {
        let TranscriptEvent::Finalize(segment) = event else {
            return;
        };
        if segment.end_time.is_finite() && !segment.text.trim().is_empty() {
            self.final_segments += 1;
            self.last_final_end_seconds = Some(
                self.last_final_end_seconds
                    .map_or(segment.end_time, |end| end.max(segment.end_time)),
            );
        }
    }

    fn has_final_since(&self, start: f64) -> bool {
        self.last_final_end_seconds
            .is_some_and(|last| last >= start)
    }
}

#[derive(Clone, Copy, Serialize)]
struct WorkerMemory {
    rss_bytes: u64,
    #[cfg(target_os = "macos")]
    physical_footprint_bytes: u64,
    #[cfg(target_os = "windows")]
    private_usage_bytes: u64,
}

#[derive(Serialize)]
struct MemorySample {
    audio_seconds: u64,
    wall_seconds: f64,
    host_pid: u32,
    host: ProcessMemorySnapshot,
    worker_pid: Option<u32>,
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
struct MemoryPeaks {
    rss: f64,
    #[cfg(target_os = "macos")]
    footprint: f64,
    #[cfg(target_os = "windows")]
    private_usage: f64,
    worker_rss: f64,
    worker_samples: u64,
    observed_worker_pids: BTreeSet<u32>,
    #[cfg(target_os = "windows")]
    monitor: WorkerMonitor,
}

impl MemoryPeaks {
    fn sample(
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
            self.worker_rss = self.worker_rss.max(memory.rss_bytes as f64 / BYTES_PER_MIB);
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
        self.rss = self.rss.max(sample.rss_mib());
        #[cfg(target_os = "macos")]
        {
            self.footprint = self.footprint.max(
                host.phys_footprint_mib
                    + child.map_or(0.0, |m| m.physical_footprint_bytes as f64 / BYTES_PER_MIB),
            );
        }
        #[cfg(target_os = "windows")]
        {
            self.private_usage = self.private_usage.max(
                (host.private_usage_bytes as f64
                    + child.map_or(0.0, |m| m.private_usage_bytes as f64))
                    / BYTES_PER_MIB,
            );
        }
        Ok(sample)
    }
}

#[cfg(target_os = "macos")]
fn current_process_memory() -> Result<ProcessMemorySnapshot> {
    Ok(freely_platform_mac::current_process_memory())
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

#[cfg(target_os = "macos")]
fn worker_incidents(worker: &WorkerEngine) -> Option<WorkerIncidents> {
    Some(worker.incidents())
}

#[cfg(target_os = "windows")]
fn worker_incidents(worker: &WorkerEngine) -> Option<WorkerIncidents> {
    Some(worker.incidents())
}

struct PcmFixture(BufReader<File>);

impl PcmFixture {
    fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
        let size = file.metadata()?.len();
        ensure!(
            size > 0 && size % 4 == 0,
            "fixture must contain complete little-endian f32 samples: {}",
            path.display()
        );
        Ok(Self(BufReader::new(file)))
    }

    fn next_frame(&mut self) -> Result<[f32; SAMPLES_PER_FRAME]> {
        let mut bytes = [0; SAMPLES_PER_FRAME * 4];
        let mut filled = 0;
        while filled < bytes.len() {
            let count = self.0.read(&mut bytes[filled..])?;
            if count == 0 {
                ensure!(
                    filled % 4 == 0 && self.0.stream_position()? > 0,
                    "fixture became empty or ended in a partial sample"
                );
                self.0.rewind()?;
            }
            filled += count;
        }
        Ok(std::array::from_fn(|index| {
            let offset = index * 4;
            f32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
        }))
    }
}

#[tokio::main(worker_threads = 2)]
pub(crate) async fn run(mut args: impl Iterator<Item = std::ffi::OsString>) -> Result<()> {
    let mut duration_secs = None;
    let mut output_path = None;
    let mut corpus_dir = PathBuf::from(".cache/redesign-soak-corpus");
    #[cfg(target_os = "macos")]
    let mut isolated = false;
    #[cfg(target_os = "windows")]
    let isolated = true;
    #[cfg(target_os = "windows")]
    let mut model_root = None;
    #[cfg(target_os = "windows")]
    let mut disable_ort_spinning = false;
    #[cfg(target_os = "windows")]
    let mut crop_actual_mel = false;
    #[cfg(target_os = "windows")]
    let mut crop_partial_actual_mel = false;
    let mut trace_memory = false;
    let mut release_memory_gate = false;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--seconds") => {
                duration_secs = Some(
                    args.next()
                        .and_then(|value| value.to_str()?.parse::<f64>().ok())
                        .context("expected a number after --seconds")?,
                );
            }
            Some("--output") => {
                output_path = Some(PathBuf::from(args.next().context("missing --output path")?));
            }
            Some("--corpus-dir") => {
                corpus_dir = PathBuf::from(args.next().context("missing --corpus-dir path")?);
            }
            #[cfg(target_os = "macos")]
            Some("--coreml-process") => isolated = true,
            #[cfg(target_os = "windows")]
            Some("--model-root") => {
                model_root = Some(PathBuf::from(
                    args.next().context("missing --model-root path")?,
                ));
            }
            #[cfg(target_os = "windows")]
            Some("--ort-no-intra-spinning") => disable_ort_spinning = true,
            #[cfg(target_os = "windows")]
            Some("--ort-crop-actual-mel") => crop_actual_mel = true,
            #[cfg(target_os = "windows")]
            Some("--ort-crop-partial-actual-mel") => crop_partial_actual_mel = true,
            Some("--memory-trace") => trace_memory = true,
            Some("--release-memory-gate") => release_memory_gate = true,
            _ => anyhow::bail!("unrecognized soak option"),
        }
    }
    #[cfg(target_os = "windows")]
    ensure!(
        !release_memory_gate || !disable_ort_spinning,
        "--ort-no-intra-spinning is only available for diagnostic replays"
    );
    #[cfg(target_os = "windows")]
    ensure!(
        !crop_actual_mel || (!release_memory_gate && !disable_ort_spinning),
        "--ort-crop-actual-mel requires a diagnostic replay with default intra-op spinning"
    );
    #[cfg(target_os = "windows")]
    ensure!(
        !crop_partial_actual_mel
            || (!release_memory_gate && !disable_ort_spinning && !crop_actual_mel),
        "--ort-crop-partial-actual-mel requires an exclusive diagnostic replay with default intra-op spinning"
    );
    let release_duration = memory_gate::RUN_SECONDS as f64;
    let duration_secs = if release_memory_gate {
        #[cfg(target_os = "macos")]
        ensure!(isolated, "--release-memory-gate requires --coreml-process");
        ensure!(
            duration_secs.is_none_or(|seconds| seconds == release_duration),
            "--release-memory-gate requires {release_duration} seconds"
        );
        release_duration
    } else {
        duration_secs.unwrap_or(60.0)
    };
    let duration = Duration::try_from_secs_f64(duration_secs).context("invalid --seconds")?;
    let total_frames = (duration_secs * FRAMES_PER_SECOND as f64) as usize;
    ensure!(
        total_frames > 0 && total_frames.checked_mul(SAMPLES_PER_FRAME).is_some(),
        "duration is outside the supported range"
    );
    #[cfg(target_os = "macos")]
    let output_path = output_path.unwrap_or_else(|| {
        let variant = if isolated { "-process" } else { "" };
        PathBuf::from(format!(
            "Benchmarks/results/rust-phase2{variant}-soak-{duration_secs}s.json"
        ))
    });
    #[cfg(target_os = "windows")]
    let output_path = {
        let path =
            output_path.context("Windows speech replay requires an absolute --output path")?;
        ensure!(
            path.is_absolute() && path.file_name().is_some() && !path.exists(),
            "Windows speech replay requires an absolute --output path to a new file"
        );
        path
    };
    let trace_path =
        (trace_memory || release_memory_gate).then(|| output_path.with_extension("memory.jsonl"));
    let open_trace = || -> Result<_> {
        trace_path
            .as_ref()
            .map(|path| -> Result<_> {
                ensure!(
                    path != &output_path,
                    "memory trace path equals the report path"
                );
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(path)
                    .with_context(|| format!("create memory trace {}", path.display()))?;
                Ok(BufWriter::new(file))
            })
            .transpose()
    };
    #[cfg(target_os = "macos")]
    let mut trace = open_trace()?;
    let mut growth_gate = release_memory_gate.then(MemoryGate::new);

    #[cfg(target_os = "macos")]
    let (model_dir, manifest) = {
        let manifest = ModelManifest::from_json_bytes(MODEL_MANIFEST)?;
        let model_dir = application_directory()?
            .join("Models")
            .join(format!("{}-{}", manifest.id, manifest.revision));
        (model_dir, manifest)
    };
    let mem_baseline = current_process_memory()?;
    #[cfg(target_os = "macos")]
    ModelInstaller::verify_directory(&model_dir, &manifest, &AtomicBool::new(false))?;
    let mut local_pcm = PcmFixture::open(&corpus_dir.join("local.f32"))?;
    let mut remote_pcm = PcmFixture::open(&corpus_dir.join("remote.f32"))?;

    #[cfg(target_os = "macos")]
    let helper = if isolated {
        Some(Arc::new(WorkerEngine::new(
            &model_dir,
            std::env::current_exe()?,
        )))
    } else {
        None
    };
    #[cfg(target_os = "macos")]
    let engine: Arc<dyn SpeechEngine> = match &helper {
        Some(helper) => helper.clone(),
        None => Arc::new(CoreMlTdtEngine::new(&model_dir)),
    };
    #[cfg(target_os = "windows")]
    let (engine, helper, native_host, model_manifests) = {
        let (mut ort, host, manifests) = windows::prepare_engine(
            model_root,
            disable_ort_spinning,
            crop_actual_mel,
            crop_partial_actual_mel,
        )?;
        ort.enable_incident_observation();
        if !release_memory_gate && duration_secs <= 360.0 {
            ort.enable_decode_timing();
        }
        let ort = Arc::new(ort);
        let engine: Arc<dyn SpeechEngine> = ort.clone();
        (engine, Some(ort), host, manifests)
    };
    let backend = engine.backend_name();
    engine.ensure_loaded()?;
    let mut memory_peaks = MemoryPeaks::default();
    #[cfg(target_os = "windows")]
    let native_worker = memory_peaks.monitor.attach(
        helper
            .as_deref()
            .and_then(WorkerEngine::worker_pid)
            .context("missing ready ONNX Runtime worker")?,
    )?;
    #[cfg(target_os = "windows")]
    let mut trace = open_trace()?;
    let worker = Arc::new(SingleModelWorker::new(engine));

    let conv = Arc::new(Mutex::new(ConversationEngine::default()));
    let gap_events = Arc::new(Mutex::new(GapLog::default()));
    let session_id = SessionId::new();
    let epoch = SessionEpoch::new(1);
    {
        let mut c = conv.lock();
        c.begin(session_id, epoch, false);
        c.set_source_epoch(SourceEpoch::new(1), AudioSource::LocalUser, epoch);
        c.set_source_epoch(SourceEpoch::new(1), AudioSource::SystemAudio, epoch);
    }

    let origin = monotonic_uptime_seconds();
    let local_ingress = Arc::new(AudioIngress::new(INPUT_QUEUE_SECONDS));
    let remote_ingress = Arc::new(AudioIngress::new(INPUT_QUEUE_SECONDS));

    let local_pipeline = Arc::new(SourcePipeline::new(
        AudioSource::LocalUser,
        SourceEpoch::new(1),
        Arc::clone(&local_ingress),
        Arc::new(WorkerTranscriberAdapter::new(
            Arc::clone(&worker),
            AudioSource::LocalUser,
            1,
        )),
        origin,
        Some(session_id.raw_value()),
    ));
    let remote_pipeline = Arc::new(SourcePipeline::new(
        AudioSource::SystemAudio,
        SourceEpoch::new(1),
        Arc::clone(&remote_ingress),
        Arc::new(WorkerTranscriberAdapter::new(
            Arc::clone(&worker),
            AudioSource::SystemAudio,
            1,
        )),
        origin,
        Some(session_id.raw_value()),
    ));

    let lp = Arc::clone(&local_pipeline);
    let conv_l = Arc::clone(&conv);
    let local_gaps = Arc::clone(&gap_events);
    let local_task = tokio::spawn(async move {
        let mut coverage = TranscriptCoverage::default();
        lp.run(|ev| {
            record_gap(&local_gaps, &ev);
            coverage.record(&ev);
            let now = monotonic_uptime_seconds() - origin;
            let _ = conv_l.lock().apply(ev, epoch, now);
        })
        .await;
        coverage
    });

    let rp = Arc::clone(&remote_pipeline);
    let conv_r = Arc::clone(&conv);
    let remote_gaps = Arc::clone(&gap_events);
    let remote_task = tokio::spawn(async move {
        let mut coverage = TranscriptCoverage::default();
        rp.run(|ev| {
            record_gap(&remote_gaps, &ev);
            coverage.record(&ev);
            let now = monotonic_uptime_seconds() - origin;
            let _ = conv_r.lock().apply(ev, epoch, now);
        })
        .await;
        coverage
    });

    // Feed both sources simultaneously in paced 20 ms frames.
    let mut warm_rss = None;
    let mut last_worker_incidents = None;
    let mut max_local_q = 0.0f64;
    let mut max_remote_q = 0.0f64;

    let start_wall = Instant::now();
    let drain_deadline = start_wall
        .checked_add(duration)
        .and_then(|end| end.checked_add(Duration::from_secs(2)))
        .context("duration is outside the clock range")?;
    for frame_idx in 0..total_frames {
        let target_wall = Duration::from_secs_f64((frame_idx as f64) * 0.02);
        if let Some(wait) = target_wall.checked_sub(start_wall.elapsed()) {
            tokio::time::sleep(wait).await;
        }
        let ts = origin + (frame_idx as f64) * 0.02;
        let l_chunk = local_pcm.next_frame().context("read local PCM")?;
        let r_chunk = remote_pcm.next_frame().context("read remote PCM")?;
        local_ingress.offer(&l_chunk, 16_000.0, ts);
        remote_ingress.offer(&r_chunk, 16_000.0, ts);
        // Short bursts of backpressure can fit entirely between RSS samples.
        max_local_q = max_local_q.max(local_ingress.snapshot().queued_seconds);
        max_remote_q = max_remote_q.max(remote_ingress.snapshot().queued_seconds);

        if frame_idx % (FRAMES_PER_SECOND * memory_gate::SAMPLE_INTERVAL_SECONDS as usize) == 0 {
            let audio_seconds = (frame_idx / FRAMES_PER_SECOND) as u64;
            let mut observation = memory_peaks.sample(
                helper.as_deref(),
                audio_seconds,
                start_wall.elapsed().as_secs_f64(),
            )?;
            let rss = observation.rss_mib();
            if let Some(gate) = &mut growth_gate {
                gate.record(
                    audio_seconds,
                    observation.host.resident_bytes,
                    observation.worker_rss(),
                );
            }
            if let Some(trace) = &mut trace {
                let incidents = helper.as_deref().and_then(worker_incidents);
                if incidents != last_worker_incidents {
                    #[cfg(target_os = "macos")]
                    let sample_incidents = incidents;
                    #[cfg(target_os = "windows")]
                    let sample_incidents = incidents.clone();
                    observation.worker_incidents = sample_incidents;
                    last_worker_incidents = incidents;
                }
                serde_json::to_writer(&mut *trace, &observation)?;
                trace.write_all(b"\n")?;
                if observation.worker_incidents.is_some() {
                    trace.flush()?;
                }
            }
            if warm_rss.is_none() && (frame_idx as f64) * 0.02 >= (duration_secs * 0.5).min(30.0) {
                warm_rss = Some(rss);
            }
            if duration_secs >= 300.0 && frame_idx > 0 && frame_idx % 3_000 == 0 {
                eprintln!(
                    "{} s of audio, RSS {:.2} MiB, gaps {}, dropped seconds {:.3}/{:.3}",
                    frame_idx / 50,
                    rss,
                    gap_events.lock().count,
                    local_ingress.snapshot().dropped_seconds,
                    remote_ingress.snapshot().dropped_seconds,
                );
            }
        }
    }

    let queue_drained = loop {
        let local = local_pipeline.snapshot();
        let remote = remote_pipeline.snapshot();
        if local.queued_seconds
            + remote.queued_seconds
            + local.retained_batch_seconds
            + remote.retained_batch_seconds
            == 0.0
        {
            break true;
        }
        if Instant::now() >= drain_deadline {
            break false;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    let mem_before_stop = current_process_memory()?;
    let rss_before_stop = memory_peaks
        .sample(
            helper.as_deref(),
            (total_frames / FRAMES_PER_SECOND) as u64,
            start_wall.elapsed().as_secs_f64(),
        )?
        .rss_mib();
    let helper_pid = helper.as_ref().and_then(|engine| engine.worker_pid());
    let local_snap = local_pipeline.snapshot();
    let remote_snap = remote_pipeline.snapshot();
    let conv_snap = conv.lock().current_update();
    let retained_segments = conv_snap.segments.len();
    let retained_gaps = conv_snap.gaps.len();
    drop(conv_snap);

    let t_stop = Instant::now();
    local_pipeline.stop();
    remote_pipeline.stop();
    let (local_join, remote_join) = tokio::join!(local_task, remote_task);
    worker.shutdown();
    let local_coverage = local_join.context("local audio worker panicked")?;
    let remote_coverage = remote_join.context("remote audio worker panicked")?;
    conv.lock().stop(SessionEpoch::new(2));
    let worker_stats = worker.stats();
    let (gap_events, gap_samples) = {
        let mut log = gap_events.lock();
        (log.count, std::mem::take(&mut log.samples))
    };
    drop((
        worker,
        local_pipeline,
        remote_pipeline,
        local_ingress,
        remote_ingress,
        conv,
    ));
    let teardown_ms = t_stop.elapsed().as_secs_f64() * 1_000.0;

    drop((local_pcm, remote_pcm));
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mem_after_stop = current_process_memory()?;
    let warm_rss = warm_rss.unwrap_or(rss_before_stop);
    let worker_reaped = helper.as_ref().is_none_or(|engine| {
        #[cfg(target_os = "macos")]
        let exited = helper_pid.is_some_and(|pid| child_memory(pid).is_none());
        #[cfg(target_os = "windows")]
        let exited = helper_pid.is_some_and(|pid| memory_peaks.monitor.exited(pid));
        engine.worker_pid().is_none() && exited
    });
    if let Some(trace) = &mut trace {
        trace.flush()?;
    }
    let growth = growth_gate.map(MemoryGate::finish);
    let mut gates = BTreeMap::from([
        (
            "all_frames_received",
            local_snap.received_frames == total_frames as u64
                && remote_snap.received_frames == total_frames as u64,
        ),
        (
            "no_input_loss",
            local_snap.dropped_seconds == 0.0
                && remote_snap.dropped_seconds == 0.0
                && gap_events == 0,
        ),
        (
            "both_sources_transcribed",
            retained_segments > 0
                && worker_stats.completed_local > 0
                && worker_stats.completed_remote > 0,
        ),
        ("queue_drained", queue_drained),
        (
            "sampled_queues_within_ingress_caps",
            max_local_q <= INPUT_QUEUE_SECONDS && max_remote_q <= INPUT_QUEUE_SECONDS,
        ),
        (
            "worker_memory_sampled",
            !isolated || memory_peaks.worker_samples > 0,
        ),
        ("worker_reaped", worker_reaped),
    ]);
    #[cfg(target_os = "macos")]
    gates.extend([
        (
            "active_rss_le_380_mib",
            memory_peaks.rss > 0.0 && memory_peaks.rss <= 380.0,
        ),
        (
            "post_stop_rss_lt_25_mib",
            mem_after_stop.resident_mib > 0.0 && mem_after_stop.resident_mib < 25.0,
        ),
        ("teardown_lt_100_ms", teardown_ms < 100.0),
    ]);
    #[cfg(target_os = "windows")]
    gates.extend([
        (
            "active_and_post_stop_working_sets_sampled",
            memory_peaks.rss > 0.0 && mem_after_stop.resident_mib > 0.0,
        ),
        ("teardown_le_2000_ms", teardown_ms <= 2_000.0),
    ]);
    if let Some(growth) = &growth {
        let tail_start = duration_secs - memory_gate::WINDOW_SECONDS as f64;
        gates.insert(
            "both_sources_finalized_in_tail",
            local_coverage.has_final_since(tail_start)
                && remote_coverage.has_final_since(tail_start),
        );
        gates.insert("four_hour_rss_growth_lt_5_percent", growth.passed);
    }
    let passed = gates.values().all(|pass| *pass);

    let mut report = serde_json::json!({
        "phase": "phase2-headless-soak",
        "duration_seconds": duration_secs,
        "actual_wall_seconds": (start_wall.elapsed().as_secs_f64() * 100.0).round() / 100.0,
        "backend": backend,
        "single_shared_model": true,
        "passed": passed,
        "gate_checks": gates,
        "teardown_ms": (teardown_ms * 100.0).round() / 100.0,
        "retained_segments": retained_segments,
        "retained_gaps": retained_gaps,
        "gap_events": gap_events,
        "gap_samples": gap_samples,
        "worker_stats": worker_stats,
        "worker_incidents": helper.as_deref().and_then(worker_incidents),
        "observed_worker_pids": memory_peaks.observed_worker_pids,
        "expected_frames_per_source": total_frames,
        "memory_trace": trace_path,
        "release_memory_growth": growth.map(|growth| serde_json::json!({
            "elapsed_axis": "paced_audio_seconds",
            "metric": "median summed host and worker RSS",
            "warmup_seconds": memory_gate::WARMUP_SECONDS,
            "window_seconds": memory_gate::WINDOW_SECONDS,
            "comparison_offset_seconds": memory_gate::COMPARISON_OFFSET_SECONDS,
            "sample_interval_seconds": memory_gate::SAMPLE_INTERVAL_SECONDS,
            "limit_percent_exclusive": memory_gate::LIMIT_PERCENT,
            "complete_same_worker": growth.complete,
            "start_median_rss_bytes": growth.start_median_rss_bytes,
            "end_median_rss_bytes": growth.end_median_rss_bytes,
            "growth_percent": growth.growth_percent,
        })),
        "local_source": {
            "received_frames": local_snap.received_frames,
            "transcript_coverage": local_coverage,
            "dropped_seconds": local_snap.dropped_seconds,
            "max_queued_seconds": max_local_q,
            "analysis_seconds": (local_snap.analysis_seconds * 100.0).round() / 100.0,
            "rtf": (local_snap.real_time_factor * 10000.0).round() / 10000.0,
        },
        "remote_source": {
            "received_frames": remote_snap.received_frames,
            "transcript_coverage": remote_coverage,
            "dropped_seconds": remote_snap.dropped_seconds,
            "max_queued_seconds": max_remote_q,
            "analysis_seconds": (remote_snap.analysis_seconds * 100.0).round() / 100.0,
            "rtf": (remote_snap.real_time_factor * 10000.0).round() / 10000.0,
        },
        "memory_mib": {
            "active_accounting": if isolated { "RSS sum of host and worker" } else { "host RSS" },
            "baseline_rss": (mem_baseline.resident_mib * 100.0).round() / 100.0,
            "warm_rss": (warm_rss * 100.0).round() / 100.0,
            "rss_growth_after_warm_percent": (warm_rss > 0.0)
                .then(|| (rss_before_stop - warm_rss) / warm_rss * 100.0),
            "before_stop_rss": (rss_before_stop * 100.0).round() / 100.0,
            "peak_active_rss": (memory_peaks.rss * 100.0).round() / 100.0,
            "peak_worker_rss": (memory_peaks.worker_rss * 100.0).round() / 100.0,
            "after_stop_rss": (mem_after_stop.resident_mib * 100.0).round() / 100.0,
        }
    });
    let memory = &mut report["memory_mib"];
    #[cfg(target_os = "macos")]
    {
        memory["peak_active_footprint"] = ((memory_peaks.footprint * 100.0).round() / 100.0).into();
        memory["host_neural_nofootprint_peak"] =
            serde_json::json!(mem_before_stop.neural_nofootprint_peak_mib);
        memory["after_stop_footprint"] =
            ((mem_after_stop.phys_footprint_mib * 100.0).round() / 100.0).into();
        memory["after_stop_internal"] = serde_json::json!(mem_after_stop.internal_mib);
        memory["after_stop_external"] = serde_json::json!(mem_after_stop.external_mib);
        memory["after_stop_reusable"] = serde_json::json!(mem_after_stop.reusable_mib);
    }
    #[cfg(target_os = "windows")]
    {
        memory["active_accounting"] = "sum of host and worker Win32 working sets".into();
        memory["peak_active_private_commit_mib"] = memory_peaks.private_usage.into();
        memory["host_before_stop_private_commit_mib"] =
            (mem_before_stop.private_usage_bytes as f64 / BYTES_PER_MIB).into();
        memory["host_after_stop_private_commit_mib"] =
            (mem_after_stop.private_usage_bytes as f64 / BYTES_PER_MIB).into();
        if let Some(growth) = report["release_memory_growth"].as_object_mut() {
            growth.insert(
                "metric".into(),
                "median sum of host and worker Win32 working sets".into(),
            );
        }
        report["windows_native_architecture"] = serde_json::json!({
            "host": native_host,
            "worker": native_worker,
            "rust_target_arch": std::env::consts::ARCH,
        });
        report["onnx_intra_op_spinning_disabled"] = disable_ort_spinning.into();
        report["onnx_actual_mel_crop_enabled"] = crop_actual_mel.into();
        report["onnx_partial_actual_mel_crop_enabled"] = crop_partial_actual_mel.into();
        if let Some(timing) = helper.as_deref().and_then(WorkerEngine::take_decode_timing) {
            report["onnx_decode_timing"] = serde_json::to_value(timing)?;
        }
        report["model_manifests"] = serde_json::json!(model_manifests);
        report["evidence_scope"] =
            "paced two-source PCM fixture replay with packaged ONNX Runtime".into();
    }

    if let Some(parent) = output_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let report = serde_json::to_string_pretty(&report)?;
    #[cfg(target_os = "macos")]
    std::fs::write(&output_path, &report)?;
    #[cfg(target_os = "windows")]
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&output_path)
        .with_context(|| format!("create replay report {}", output_path.display()))?
        .write_all(report.as_bytes())?;
    println!("{report}");
    if !passed {
        anyhow::bail!("Phase 2 soak invariant failure");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_core::{SegmentId, TranscriptFinality, TranscriptSegment};

    #[test]
    fn only_final_text_in_the_tail_counts_as_speech_coverage() {
        let mut coverage = TranscriptCoverage::default();
        let tail_start = 100.0;
        let mut segment = TranscriptSegment {
            id: SegmentId::new(),
            source: AudioSource::LocalUser,
            stream_epoch: SourceEpoch::new(1),
            sequence: 1,
            start_time: 89.0,
            end_time: 90.0,
            text: "final".into(),
            confidence: None,
            finality: TranscriptFinality::Final,
            revision: 1,
        };
        coverage.record(&TranscriptEvent::Finalize(segment.clone()));
        assert!(!coverage.has_final_since(tail_start));

        segment.end_time = 110.0;
        segment.finality = TranscriptFinality::Partial;
        coverage.record(&TranscriptEvent::Upsert(segment.clone()));
        segment.finality = TranscriptFinality::Final;
        segment.text = " ".into();
        coverage.record(&TranscriptEvent::Finalize(segment.clone()));
        assert!(!coverage.has_final_since(tail_start));

        segment.text = "final in the tail".into();
        coverage.record(&TranscriptEvent::Finalize(segment));
        assert!(coverage.has_final_since(tail_start));
        assert_eq!(coverage.final_segments, 2);
    }
}
