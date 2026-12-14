//! Headless two-source speech replay. macOS runs this in phase2_soak. Windows
//! runs it in the installed app so the ONNX worker uses the packaged runtime.
#[path = "memory.rs"]
mod memory;
#[path = "memory_gate.rs"]
mod memory_gate;
#[path = "options.rs"]
mod options;
#[path = "playback.rs"]
mod playback;
#[cfg(target_os = "windows")]
#[path = "windows.rs"]
mod windows;

use self::memory::{current_process_memory, MemoryObserver};
use self::memory_gate::MemoryGateReport;
#[cfg(target_os = "windows")]
use self::options::OrtMode;
use self::options::{write_report, Options};
use self::playback::{Fixtures, Playback, INPUT_QUEUE_SECONDS};
#[cfg(target_os = "windows")]
use anyhow::Context;
use anyhow::Result;
#[cfg(target_os = "macos")]
use freely_mac_host::local::application_directory;
#[cfg(target_os = "macos")]
use freely_platform_mac::{
    CoreMlProcessEngine as WorkerEngine, CoreMlTdtEngine, CoreMlWorkerIncidents as WorkerIncidents,
};
#[cfg(target_os = "windows")]
use freely_platform_win::{
    OrtProcessEngine as WorkerEngine, OrtWorkerIncidents as WorkerIncidents,
};
use freely_stt::SpeechEngine;
#[cfg(target_os = "macos")]
use freely_stt::{ModelInstaller, ModelManifest};
use serde_json::json;
use std::collections::BTreeMap;
#[cfg(target_os = "macos")]
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

#[cfg(target_os = "macos")]
const MODEL_MANIFEST: &[u8] =
    include_bytes!("../../../../../Resources/Models/macos-parakeet-v3.json");

#[tokio::main(worker_threads = 2)]
pub(crate) async fn run(args: impl Iterator<Item = std::ffi::OsString>) -> Result<()> {
    let options = Options::parse(args)?;
    let duration_secs = options.duration.as_secs_f64();
    let baseline = current_process_memory()?;
    let fixtures = Fixtures::open(&options.corpus_dir)?;

    #[cfg(target_os = "macos")]
    let (engine, helper) = {
        let manifest = ModelManifest::from_json_bytes(MODEL_MANIFEST)?;
        let installer = ModelInstaller::new(application_directory()?.join("Models"), manifest)?;
        let model_dir = installer.verified_installation(&AtomicBool::new(false))?;
        let helper = if options.isolated {
            Some(Arc::new(WorkerEngine::new(
                &model_dir,
                std::env::current_exe()?,
            )))
        } else {
            None
        };
        let engine: Arc<dyn SpeechEngine> = match &helper {
            Some(helper) => helper.clone(),
            None => Arc::new(CoreMlTdtEngine::new(&model_dir)),
        };
        (engine, helper)
    };
    #[cfg(target_os = "windows")]
    let (engine, helper, native_host, model_manifests) = {
        let (mut ort, host, manifests) =
            windows::prepare_engine(options.model_root.clone(), options.ort_mode)?;
        ort.enable_incident_observation();
        if !options.release_memory_gate && duration_secs <= 360.0 {
            ort.enable_decode_timing();
        }
        let ort = Arc::new(ort);
        let engine: Arc<dyn SpeechEngine> = ort.clone();
        (engine, Some(ort), host, manifests)
    };
    let backend = engine.backend_name();
    engine.ensure_loaded()?;
    let mut memory = MemoryObserver::new(&options)?;
    #[cfg(target_os = "windows")]
    let native_worker = memory.monitor.attach(
        helper
            .as_deref()
            .and_then(WorkerEngine::worker_pid)
            .context("missing ready ONNX Runtime worker")?,
    )?;

    let playback =
        playback::play(engine, helper.as_deref(), &options, fixtures, &mut memory).await?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let after_stop = current_process_memory()?;
    let reaped = helper.as_deref().is_none_or(|worker| {
        worker.worker_pid().is_none()
            && playback
                .before_stop
                .worker_pid
                .is_some_and(|pid| memory.worker_exited(pid))
    });
    let growth = memory.finish_trace()?;
    let gates = gate_checks(
        &options,
        &playback,
        &memory,
        after_stop.resident_mib,
        reaped,
        growth.as_ref(),
    );
    let passed = gates.values().all(|pass| *pass);

    let report = json!({
        "phase": "phase2-headless-soak",
        "duration_seconds": duration_secs,
        "actual_wall_seconds": (playback.started.elapsed().as_secs_f64() * 100.0).round() / 100.0,
        "backend": backend,
        "single_shared_model": true,
        "passed": passed,
        "gate_checks": gates,
        "teardown_ms": (playback.teardown_ms * 100.0).round() / 100.0,
        "retained_segments": playback.retained_segments,
        "retained_gaps": playback.retained_gaps,
        "gap_events": playback.gap_events,
        "gap_samples": playback.gap_samples,
        "worker_stats": playback.worker_stats,
        "worker_incidents": helper.as_deref().map(WorkerEngine::incidents),
        "observed_worker_pids": memory.observed_worker_pids,
        "expected_frames_per_source": options.total_frames,
        "memory_trace": options.trace_path,
        "release_memory_growth": growth.map(MemoryGateReport::summary),
        "local_source": playback.local.report(),
        "remote_source": playback.remote.report(),
        "memory_mib": memory.summary(options.isolated, baseline, &playback.before_stop, after_stop),
    });
    #[cfg(target_os = "windows")]
    let mut report = report;
    #[cfg(target_os = "windows")]
    {
        report["windows_native_architecture"] = serde_json::json!({
            "host": native_host,
            "worker": native_worker,
            "rust_target_arch": std::env::consts::ARCH,
        });
        report["onnx_intra_op_spinning_disabled"] =
            (options.ort_mode == OrtMode::NoSpinning).into();
        report["onnx_actual_mel_crop_enabled"] =
            (options.ort_mode == OrtMode::CropActualMel).into();
        report["onnx_partial_actual_mel_crop_enabled"] =
            (options.ort_mode == OrtMode::CropPartialMel).into();
        if let Some(timing) = helper.as_deref().and_then(WorkerEngine::take_decode_timing) {
            report["onnx_decode_timing"] = serde_json::to_value(timing)?;
        }
        report["model_manifests"] = serde_json::json!(model_manifests);
        report["evidence_scope"] =
            "paced two-source PCM fixture replay with packaged ONNX Runtime".into();
    }
    let report = serde_json::to_string_pretty(&report)?;
    write_report(&options.output_path, &report)?;
    println!("{report}");
    if !passed {
        anyhow::bail!("Phase 2 soak invariant failure");
    }
    Ok(())
}

fn gate_checks(
    options: &Options,
    playback: &Playback,
    memory: &MemoryObserver,
    after_stop_rss: f64,
    worker_reaped: bool,
    growth: Option<&MemoryGateReport>,
) -> BTreeMap<&'static str, bool> {
    let sources = [&playback.local, &playback.remote];
    let mut gates = BTreeMap::from([
        (
            "all_frames_received",
            sources
                .iter()
                .all(|source| source.metrics.received_frames == options.total_frames as u64),
        ),
        (
            "no_input_loss",
            playback.gap_events == 0
                && sources
                    .iter()
                    .all(|source| source.metrics.dropped_seconds == 0.0),
        ),
        ("both_sources_transcribed", playback.both_transcribed()),
        ("queue_drained", playback.queue_drained),
        (
            "sampled_queues_within_ingress_caps",
            sources
                .iter()
                .all(|source| source.peak_queue <= INPUT_QUEUE_SECONDS),
        ),
        (
            "worker_memory_sampled",
            !options.isolated || memory.worker_samples > 0,
        ),
        ("worker_reaped", worker_reaped),
    ]);
    #[cfg(target_os = "macos")]
    gates.extend([
        (
            "active_rss_le_380_mib",
            memory.peak_rss_mib > 0.0 && memory.peak_rss_mib <= 380.0,
        ),
        (
            "post_stop_rss_lt_25_mib",
            after_stop_rss > 0.0 && after_stop_rss < 25.0,
        ),
        ("teardown_lt_100_ms", playback.teardown_ms < 100.0),
    ]);
    #[cfg(target_os = "windows")]
    gates.extend([
        (
            "active_and_post_stop_working_sets_sampled",
            memory.peak_rss_mib > 0.0 && after_stop_rss > 0.0,
        ),
        ("teardown_le_2000_ms", playback.teardown_ms <= 2_000.0),
    ]);
    if let Some(growth) = growth {
        let tail_start = options.duration.as_secs_f64() - memory_gate::WINDOW_SECONDS as f64;
        gates.insert(
            "both_sources_finalized_in_tail",
            sources
                .iter()
                .all(|source| source.has_final_since(tail_start)),
        );
        gates.insert("four_hour_rss_growth_lt_5_percent", growth.passed);
    }
    gates
}
