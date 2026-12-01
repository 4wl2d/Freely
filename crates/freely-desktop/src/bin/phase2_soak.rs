#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    eprintln!("This soak exercises the macOS Core ML backend.");
    std::process::ExitCode::FAILURE
}

#[cfg(target_os = "macos")]
fn main() -> anyhow::Result<()> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() == Some(std::ffi::OsStr::new("--coreml-worker")) {
        use anyhow::Context as _;
        let model = args.next().context("missing Core ML model directory")?;
        anyhow::ensure!(args.next().is_none(), "unexpected worker argument");
        return Ok(freely_platform_mac::run_coreml_worker(model)?);
    }
    macos::run()
}

#[cfg(target_os = "macos")]
mod macos {
    use anyhow::{ensure, Context, Result};
    use freely_audio::{
        monotonic_uptime_seconds, AudioIngress, SourcePipeline, WorkerTranscriberAdapter,
    };
    use freely_core::{
        AudioSource, ConversationEngine, SessionEpoch, SessionId, SourceEpoch, TranscriptEvent,
    };
    use freely_platform_mac::{current_process_memory, CoreMlProcessEngine, CoreMlTdtEngine};
    use freely_stt::{ModelInstaller, ModelManifest, SingleModelWorker, SpeechEngine};
    use parking_lot::Mutex;
    use std::collections::BTreeMap;
    use std::fs::File;
    use std::io::{BufReader, Read, Seek};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    const MODEL_MANIFEST: &[u8] =
        include_bytes!("../../../../Benchmarks/STT/tdt-model-manifest.json");
    const BYTES_PER_MIB: f64 = 1_048_576.0;
    const SAMPLES_PER_FRAME: usize = 320;

    #[derive(Default)]
    struct MemoryPeaks {
        rss: f64,
        footprint: f64,
        worker_rss: f64,
        worker_samples: u64,
    }

    impl MemoryPeaks {
        fn sample(&mut self, worker: Option<&CoreMlProcessEngine>) -> f64 {
            let host = current_process_memory();
            let child = worker
                .and_then(CoreMlProcessEngine::worker_pid)
                .and_then(child_memory_mib);
            if let Some((rss, _)) = child {
                self.worker_rss = self.worker_rss.max(rss);
                self.worker_samples += 1;
            }
            let (child_rss, child_footprint) = child.unwrap_or_default();
            let rss = host.resident_mib + child_rss;
            self.rss = self.rss.max(rss);
            self.footprint = self
                .footprint
                .max(host.phys_footprint_mib + child_footprint);
            rss
        }
    }

    fn child_memory_mib(pid: u32) -> Option<(f64, f64)> {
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
        Some((
            info.ri_resident_size as f64 / BYTES_PER_MIB,
            info.ri_phys_footprint as f64 / BYTES_PER_MIB,
        ))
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
    pub async fn run() -> Result<()> {
        let mut args = std::env::args_os().skip(1);
        let mut duration_secs = 60.0;
        let mut output_path = None;
        let mut isolated = false;
        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("--seconds") => {
                    duration_secs = args
                        .next()
                        .and_then(|value| value.to_str()?.parse::<f64>().ok())
                        .context("expected a number after --seconds")?;
                }
                Some("--output") => {
                    output_path =
                        Some(PathBuf::from(args.next().context("missing --output path")?));
                }
                Some("--coreml-process") => isolated = true,
                _ => anyhow::bail!("expected --seconds, --output, or --coreml-process"),
            }
        }
        let duration = Duration::try_from_secs_f64(duration_secs).context("invalid --seconds")?;
        let total_frames = (duration_secs * 50.0) as usize;
        ensure!(
            total_frames > 0 && total_frames.checked_mul(SAMPLES_PER_FRAME).is_some(),
            "duration is outside the supported range"
        );
        let output_path = output_path.unwrap_or_else(|| {
            let variant = if isolated { "-process" } else { "" };
            PathBuf::from(format!(
                "Benchmarks/results/rust-phase2{variant}-soak-{duration_secs}s.json"
            ))
        });

        let home = std::env::var_os("HOME").context("HOME not set")?;
        let manifest = ModelManifest::from_json_bytes(MODEL_MANIFEST)?;
        let model_dir = PathBuf::from(home)
            .join("Library/Application Support/Freely/Models")
            .join(format!("{}-{}", manifest.id, manifest.revision));
        let corpus_dir = PathBuf::from(".cache/redesign-soak-corpus");

        let mem_baseline = current_process_memory();
        ModelInstaller::verify_directory(&model_dir, &manifest, &AtomicBool::new(false))?;
        let mut local_pcm = PcmFixture::open(&corpus_dir.join("local.f32"))?;
        let mut remote_pcm = PcmFixture::open(&corpus_dir.join("remote.f32"))?;

        let helper = if isolated {
            Some(Arc::new(CoreMlProcessEngine::new(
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
        let backend = engine.backend_name();
        engine.ensure_loaded()?;
        let worker = Arc::new(SingleModelWorker::new(engine));

        let conv = Arc::new(Mutex::new(ConversationEngine::default()));
        let gap_events = Arc::new(AtomicU64::new(0));
        let session_id = SessionId::new();
        let epoch = SessionEpoch::new(1);
        {
            let mut c = conv.lock();
            c.begin(session_id, epoch, false);
            c.set_source_epoch(SourceEpoch::new(1), AudioSource::LocalUser, epoch);
            c.set_source_epoch(SourceEpoch::new(1), AudioSource::SystemAudio, epoch);
        }

        let origin = monotonic_uptime_seconds();
        let local_ingress = Arc::new(AudioIngress::new(2.0));
        let remote_ingress = Arc::new(AudioIngress::new(2.0));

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
            lp.run(move |ev| {
                if matches!(ev, TranscriptEvent::Gap(_)) {
                    local_gaps.fetch_add(1, Ordering::Relaxed);
                }
                let now = monotonic_uptime_seconds() - origin;
                let _ = conv_l.lock().apply(ev, epoch, now);
            })
            .await;
        });

        let rp = Arc::clone(&remote_pipeline);
        let conv_r = Arc::clone(&conv);
        let remote_gaps = Arc::clone(&gap_events);
        let remote_task = tokio::spawn(async move {
            rp.run(move |ev| {
                if matches!(ev, TranscriptEvent::Gap(_)) {
                    remote_gaps.fetch_add(1, Ordering::Relaxed);
                }
                let now = monotonic_uptime_seconds() - origin;
                let _ = conv_r.lock().apply(ev, epoch, now);
            })
            .await;
        });

        // Feed both sources simultaneously in paced 20 ms frames.
        let mut warm_rss = None;
        let mut memory_peaks = MemoryPeaks::default();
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

            if frame_idx % 250 == 0 {
                let rss = memory_peaks.sample(helper.as_deref());
                max_local_q = max_local_q.max(local_ingress.snapshot().queued_seconds);
                max_remote_q = max_remote_q.max(remote_ingress.snapshot().queued_seconds);
                if warm_rss.is_none()
                    && (frame_idx as f64) * 0.02 >= (duration_secs * 0.5).min(30.0)
                {
                    warm_rss = Some(rss);
                }
                if duration_secs >= 300.0 && frame_idx > 0 && frame_idx % 3_000 == 0 {
                    eprintln!(
                        "{} s of audio, RSS {:.2} MiB, gaps {}, dropped seconds {:.3}/{:.3}",
                        frame_idx / 50,
                        rss,
                        gap_events.load(Ordering::Relaxed),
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
        let mem_before_stop = current_process_memory();
        let rss_before_stop = memory_peaks.sample(helper.as_deref());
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
        local_join.context("local audio worker panicked")?;
        remote_join.context("remote audio worker panicked")?;
        conv.lock().stop(SessionEpoch::new(2));
        let worker_stats = worker.stats();
        let gap_events = gap_events.load(Ordering::Relaxed);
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
        let mem_after_stop = current_process_memory();
        let warm_rss = warm_rss.unwrap_or(rss_before_stop);
        let worker_reaped = helper.as_ref().is_none_or(|engine| {
            engine.worker_pid().is_none()
                && helper_pid.is_some_and(|pid| child_memory_mib(pid).is_none())
        });
        let gates = BTreeMap::from([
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
                "worker_memory_sampled",
                !isolated || memory_peaks.worker_samples > 0,
            ),
            ("worker_reaped", worker_reaped),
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
        let passed = gates.values().all(|pass| *pass);

        let report = serde_json::json!({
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
            "worker_stats": worker_stats,
            "local_source": {
                "received_frames": local_snap.received_frames,
                "dropped_seconds": local_snap.dropped_seconds,
                "max_queued_seconds": max_local_q,
                "analysis_seconds": (local_snap.analysis_seconds * 100.0).round() / 100.0,
                "rtf": (local_snap.real_time_factor * 10000.0).round() / 10000.0,
            },
            "remote_source": {
                "received_frames": remote_snap.received_frames,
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
                "peak_active_footprint": (memory_peaks.footprint * 100.0).round() / 100.0,
                "peak_worker_rss": (memory_peaks.worker_rss * 100.0).round() / 100.0,
                "host_neural_nofootprint_peak": mem_before_stop.neural_nofootprint_peak_mib,
                "after_stop_rss": (mem_after_stop.resident_mib * 100.0).round() / 100.0,
                "after_stop_footprint": (mem_after_stop.phys_footprint_mib * 100.0).round() / 100.0,
                "after_stop_internal": mem_after_stop.internal_mib,
                "after_stop_external": mem_after_stop.external_mib,
                "after_stop_reusable": mem_after_stop.reusable_mib,
            }
        });

        if let Some(parent) = output_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&output_path, serde_json::to_string_pretty(&report)?)?;
        println!("{}", serde_json::to_string_pretty(&report)?);
        if !passed {
            anyhow::bail!("Phase 2 soak invariant failure");
        }
        Ok(())
    }
}
