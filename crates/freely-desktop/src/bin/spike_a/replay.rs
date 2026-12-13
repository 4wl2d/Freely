use anyhow::{bail, ensure, Context, Result};
use freely_audio::SpeechWindow;
#[cfg(feature = "ami-product-benchmark")]
use freely_platform_mac::CoreMlProcessEngine;
use freely_platform_mac::{current_process_memory, CoreMlTdtEngine, ProcessMemorySnapshot};
use freely_stt::tdt::{MAX_MODEL_SAMPLES, SAMPLE_RATE};
use freely_stt::{
    ModelInstaller, ModelManifest, SingleModelWorker, SpeechEngine, SpeechHypothesis, SttError,
    SttSource,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::mem::size_of;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

#[path = "paced.rs"]
mod paced;

const MODEL_MANIFEST: &[u8] =
    include_bytes!("../../../../../Resources/Models/macos-parakeet-v3.json");
const FRAME_SAMPLES: usize = SAMPLE_RATE / 50;
const DECODE_STEP: usize = SAMPLE_RATE * 32 / 100;
const DENSE_SECONDS: usize = 1_200;
const HELDOUT_SECONDS: usize = 300;
const ENGINE: &str = "coreml-direct-tdt-v3";
#[cfg(feature = "ami-product-benchmark")]
const PROCESS_ENGINE: &str = "coreml-process-tdt-v3";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Fixture {
    id: String,
    file: PathBuf,
    reference: String,
    split: String,
    source_start: usize,
    #[serde(default)]
    words: Vec<ReferenceWord>,
    #[serde(default)]
    questions: Vec<ReferenceQuestion>,
}

#[derive(Deserialize, Serialize)]
struct ReferenceWord {
    start: f64,
    #[serde(default)]
    end: Option<f64>,
    text: String,
    channel: String,
}

#[derive(Deserialize)]
struct ReferenceQuestion {
    end: f64,
    text: String,
}

fn model_path(argument: Option<std::ffi::OsString>) -> Result<PathBuf> {
    if let Some(path) = argument {
        return Ok(path.into());
    }
    let manifest = ModelManifest::from_json_bytes(MODEL_MANIFEST)?;
    let home = std::env::var_os("HOME").context("HOME missing")?;
    Ok(PathBuf::from(home)
        .join("Library/Application Support/Freely/Models")
        .join(format!("{}-{}", manifest.id, manifest.revision)))
}

fn load_fixtures(path: &Path, split: &str, start: usize, duration: usize) -> Result<Vec<Fixture>> {
    let fixtures: Vec<Fixture> = serde_json::from_slice(&fs::read(path)?)
        .with_context(|| format!("decode {}", path.display()))?;
    ensure!(
        fixtures.len() == duration / 15
            && fixtures.iter().enumerate().all(|(index, fixture)| {
                fixture.split == split && fixture.source_start == start + index * 15
            }),
        "unexpected AMI timeline in {}",
        path.display()
    );
    Ok(fixtures)
}

fn read_pcm(root: &Path, fixture: &Fixture) -> Result<Vec<f32>> {
    read_window(&root.join(&fixture.file))
}

fn read_window(path: &Path) -> Result<Vec<f32>> {
    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    ensure!(
        bytes.len() == MAX_MODEL_SAMPLES * size_of::<f32>(),
        "expected a full AMI window in {}",
        path.display()
    );
    Ok(bytes
        .chunks_exact(4)
        .map(|sample| f32::from_le_bytes([sample[0], sample[1], sample[2], sample[3]]))
        .collect())
}

fn capture_memory_map(path: &Path) -> Result<Option<i32>> {
    let memory_map = Command::new("/usr/bin/vmmap")
        .args(["-summary", &process::id().to_string()])
        .output()?;
    let mut log = File::create(path)?;
    log.write_all(&memory_map.stdout)?;
    log.write_all(&memory_map.stderr)?;
    Ok(memory_map.status.code())
}

fn probe_unload(pcm: &[f32], model_dir: &Path, map_path: &Path) -> Result<()> {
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

fn source_name(source: SttSource) -> &'static str {
    match source {
        SttSource::LocalUser => "localUser",
        SttSource::SystemAudio => "systemAudio",
    }
}

fn emit(output: &mut impl Write, event: serde_json::Value) -> Result<()> {
    serde_json::to_writer(&mut *output, &event)?;
    output.write_all(b"\n")?;
    Ok(())
}

struct ObservedEngine {
    core: CoreMlTdtEngine,
    started: AtomicUsize,
    active: AtomicBool,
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

struct Peaks {
    rss: u64,
    footprint: u64,
}

impl Peaks {
    fn new() -> Self {
        let memory = current_process_memory();
        Self {
            rss: memory.resident_bytes,
            footprint: memory.phys_footprint_bytes,
        }
    }

    fn sample(&mut self) {
        let memory = current_process_memory();
        self.rss = self.rss.max(memory.resident_bytes);
        self.footprint = self.footprint.max(memory.phys_footprint_bytes);
    }
}

fn dense_replay(
    corpus: &Path,
    output: &mut impl Write,
    worker: &SingleModelWorker,
    peaks: &mut Peaks,
    load_time: f64,
) -> Result<Vec<f32>> {
    let fixtures = load_fixtures(
        &corpus.join("calibration.json"),
        "calibration",
        0,
        DENSE_SECONDS,
    )?;
    let sources = [SttSource::LocalUser, SttSource::SystemAudio];
    for source in sources {
        emit(
            output,
            json!({
                "event": "load", "engine": ENGINE, "source": source_name(source), "seconds": load_time,
            }),
        )?;
    }
    let cancel_fixture = fixtures
        .iter()
        .max_by_key(|fixture| fixture.reference.split_whitespace().count())
        .context("AMI cancellation fixture is missing")?;
    let cancel_pcm = read_pcm(corpus, cancel_fixture)?;
    for fixture in fixtures {
        let pcm = read_pcm(corpus, &fixture)?;
        let mut latest = [String::new(), String::new()];
        for start in (0..pcm.len()).step_by(DECODE_STEP) {
            let end = (start + DECODE_STEP).min(pcm.len());
            let pending = sources.map(|source| worker.submit(source, 1, pcm[..end].to_vec()));
            for (index, handle) in pending.into_iter().enumerate() {
                let hypothesis = handle.recv()?;
                let prefix_seconds = end as f64 / SAMPLE_RATE as f64;
                emit(
                    output,
                    json!({
                        "event": "partial", "engine": ENGINE, "source": source_name(sources[index]),
                        "fixture": fixture.id, "inferenceSeconds": hypothesis.processing_ms / 1_000.0,
                        "fixtureEnd": prefix_seconds, "sourceEnd": fixture.source_start as f64 + prefix_seconds,
                        "text": hypothesis.text,
                    }),
                )?;
                latest[index] = hypothesis.text;
            }
            peaks.sample();
        }
        for (source, hypothesis) in sources.into_iter().zip(latest) {
            emit(
                output,
                json!({
                    "event": "final", "engine": ENGINE, "source": source_name(source),
                    "fixture": fixture.id, "completeFixture": true, "duration": 15.0,
                    "reference": fixture.reference, "text": hypothesis,
                }),
            )?;
        }
    }
    for source in sources {
        emit(
            output,
            json!({"event": "end", "engine": ENGINE, "source": source_name(source)}),
        )?;
    }
    Ok(cancel_pcm)
}

struct EndpointTrack {
    source: SttSource,
    engine: &'static str,
    window: SpeechWindow,
    frames: usize,
    last_decode_end: usize,
    vad_seconds: f64,
    reference: Vec<ReferenceWord>,
    questions: Vec<ReferenceQuestion>,
    next_question: usize,
    previous_words: Vec<String>,
    finalized_text: String,
}

impl EndpointTrack {
    fn new(source: SttSource, window: SpeechWindow, engine: &'static str) -> Self {
        Self {
            source,
            engine,
            window,
            frames: 0,
            last_decode_end: 0,
            vad_seconds: 0.0,
            reference: Vec::new(),
            questions: Vec::new(),
            next_question: 0,
            previous_words: Vec::new(),
            finalized_text: String::new(),
        }
    }

    fn add_reference(&mut self, mut fixture: Fixture) {
        self.reference.extend(fixture.words);
        fixture.questions.sort_by(|a, b| a.end.total_cmp(&b.end));
        self.questions.extend(fixture.questions);
    }

    fn offer(
        &mut self,
        pcm: &[f32],
        eof: bool,
        worker: &SingleModelWorker,
    ) -> (
        Option<freely_stt::WorkerRequestHandle>,
        Option<&'static str>,
    ) {
        let start = Instant::now();
        let offset = self.frames * FRAME_SAMPLES;
        self.window.append(pcm, offset as f64 / SAMPLE_RATE as f64);
        self.frames += 1;
        let source_end = self.frames * FRAME_SAMPLES;
        let reason = if self.window.samples.len() == MAX_MODEL_SAMPLES {
            Some("maximumWindow")
        } else if self.window.should_finalize() {
            Some("silence")
        } else if eof && self.window.active() {
            Some("endOfFixture")
        } else {
            None
        };
        let should_decode = self.window.can_decode()
            && (reason.is_some() || source_end - self.last_decode_end >= DECODE_STEP);
        self.vad_seconds += start.elapsed().as_secs_f64();
        let pending = should_decode.then(|| {
            self.last_decode_end = source_end;
            worker.submit(self.source, 2, self.window.samples.clone())
        });
        (pending, reason)
    }

    fn resolve(
        &mut self,
        output: &mut impl Write,
        pending: Option<freely_stt::WorkerRequestHandle>,
        reason: Option<&str>,
        timing: Option<paced::Stamp<'_>>,
    ) -> Result<()> {
        let hypothesis = pending.map(|request| request.recv()).transpose()?;
        let observed = timing.map(paced::Stamp::elapsed);
        let source = source_name(self.source);
        let end = (self.frames * FRAME_SAMPLES) as f64 / SAMPLE_RATE as f64;
        if let Some(hypothesis) = &hypothesis {
            let mut row = json!({
                "event": "partial", "engine": self.engine, "source": source, "sourceEnd": end,
                "inferenceSeconds": hypothesis.processing_ms / 1_000.0, "backlogSeconds": 0.0,
                "text": hypothesis.text,
            });
            if let (Some(timing), Some(observed)) = (timing, observed) {
                timing.decorate(&mut row, end, observed);
                row["backlogSeconds"] = json!(timing.dequeue_delay);
                row["finalDecode"] = json!(reason.is_some());
                row["text"] = json!(format!("{}{}", self.finalized_text, hypothesis.text));
            }
            emit(output, row)?;
        }
        if let Some(reason) = reason {
            let text = hypothesis
                .as_ref()
                .map_or("", |hypothesis| &hypothesis.text);
            let start = self.window.start_time();
            let mut row = json!({
                "event": "final", "engine": self.engine, "source": source, "sourceEnd": end,
                "windowStart": start, "reason": reason, "decoded": hypothesis.is_some(),
                "text": text,
            });
            if let (Some(timing), Some(observed)) = (timing, observed) {
                timing.decorate(&mut row, end, observed);
                if reason == "silence" && !text.trim().is_empty() {
                    let reference_end = self
                        .reference
                        .iter()
                        .filter_map(|word| word.end.map(|time| time - DENSE_SECONDS as f64))
                        .filter(|time| *time > start && *time <= end)
                        .max_by(f64::total_cmp);
                    if let Some(latency) =
                        reference_end.and_then(|time| timing.delay_since(time, observed))
                    {
                        row["finalizationFromReferenceSeconds"] = json!(latency);
                    }
                }
                if !text.trim().is_empty() {
                    self.finalized_text.push_str(text.trim());
                    self.finalized_text.push(' ');
                }
            }
            emit(output, row)?;
            self.previous_words.extend(normalized_words(text));
            while let Some(question) = self.questions.get(self.next_question) {
                let question_end = question.end - DENSE_SECONDS as f64;
                if question_end > end {
                    break;
                }
                let words = normalized_words(&question.text);
                let tail = &words[words.len().saturating_sub(2)..];
                let recognized = hypothesis.is_some()
                    && question_end >= start
                    && !tail.is_empty()
                    && self
                        .previous_words
                        .windows(tail.len())
                        .any(|window| window == tail);
                let mut row = json!({
                    "event": "questionFinal", "engine": self.engine, "source": source,
                    "sourceEnd": end, "windowStart": start, "questionEnd": question_end,
                    "questionReference": question.text, "recognizedTail": recognized,
                });
                if let (Some(timing), Some(observed)) = (timing, observed) {
                    timing.decorate(&mut row, end, observed);
                    row["delaySeconds"] =
                        json!(timing.delay_since(question_end, observed).unwrap_or(-1.0));
                }
                emit(output, row)?;
                self.next_question += 1;
            }
            let removed = self.previous_words.len().saturating_sub(20);
            self.previous_words.drain(..removed);
            self.last_decode_end = self.frames * FRAME_SAMPLES;
            self.window.reset();
        }
        Ok(())
    }
}

fn normalized_words(text: &str) -> Vec<String> {
    text.split(|letter: char| !letter.is_ascii_alphanumeric() && letter != '\'')
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

fn heldout_replay(
    corpus: &Path,
    output: &mut impl Write,
    worker: &SingleModelWorker,
    peaks: &mut Peaks,
    paced_dir: Option<&Path>,
    engine: &'static str,
) -> Result<()> {
    let load = |source| {
        load_fixtures(
            &corpus.join(format!("{}-endpoint-heldout.json", source_name(source))),
            "heldout",
            DENSE_SECONDS,
            HELDOUT_SECONDS,
        )
    };
    let mut local = EndpointTrack::new(SttSource::LocalUser, SpeechWindow::local_default(), engine);
    let mut remote = EndpointTrack::new(
        SttSource::SystemAudio,
        SpeechWindow::system_default(),
        engine,
    );
    let local_fixtures = load(local.source)?;
    let remote_fixtures = load(remote.source)?;
    if let Some(directory) = paced_dir {
        let local_pcm = paced::preload(corpus, &mut local, local_fixtures)?;
        let remote_pcm = paced::preload(corpus, &mut remote, remote_fixtures)?;
        paced::replay(
            directory,
            output,
            worker,
            &mut local,
            &mut remote,
            &local_pcm,
            &remote_pcm,
        )?;
    } else {
        let fixture_count = local_fixtures.len();
        for (index, (local_fixture, remote_fixture)) in
            local_fixtures.into_iter().zip(remote_fixtures).enumerate()
        {
            let local_pcm = read_pcm(corpus, &local_fixture)?;
            let remote_pcm = read_pcm(corpus, &remote_fixture)?;
            local.add_reference(local_fixture);
            remote.add_reference(remote_fixture);
            for (frame_index, (l, r)) in local_pcm
                .chunks_exact(FRAME_SAMPLES)
                .zip(remote_pcm.chunks_exact(FRAME_SAMPLES))
                .enumerate()
            {
                let eof = index + 1 == fixture_count
                    && (frame_index + 1) * FRAME_SAMPLES == MAX_MODEL_SAMPLES;
                let (local_pending, local_reason) = local.offer(l, eof, worker);
                let (remote_pending, remote_reason) = remote.offer(r, eof, worker);
                local.resolve(output, local_pending, local_reason, None)?;
                remote.resolve(output, remote_pending, remote_reason, None)?;
                if frame_index % 16 == 0 {
                    peaks.sample();
                }
            }
        }
    }
    for mut track in [local, remote] {
        track.reference.sort_by(|a, b| {
            a.start
                .total_cmp(&b.start)
                .then_with(|| a.channel.cmp(&b.channel))
        });
        let reference = track
            .reference
            .iter()
            .map(|word| word.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        emit(
            output,
            json!({
                "event": "end", "engine": track.engine, "source": source_name(track.source), "paced": paced_dir.is_some(),
                "audioSeconds": HELDOUT_SECONDS, "frames20ms": track.frames,
                "vadCPUSeconds": track.vad_seconds, "reference": reference,
                "annotatedQuestionCount": track.questions.len(),
            }),
        )?;
    }
    Ok(())
}

#[derive(serde::Serialize)]
struct CancellationAttempt {
    delay_ms: u64,
    active: bool,
    cancelled: bool,
    termination_ms: f64,
}

fn cancellation(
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

fn checked_memory() -> Result<ProcessMemorySnapshot> {
    let value = current_process_memory();
    ensure!(
        value.resident_bytes > 0 && value.phys_footprint_bytes > 0,
        "process memory measurement failed"
    );
    Ok(value)
}

pub(super) fn run() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let Some(operation) = args.next() else {
        bail!("usage: spike_a_stt verify-model [MODEL_DIR] | (ami, ami-heldout, or ami-heldout-paced) AMI_CACHE RESULT_DIR [MODEL_DIR] | ami-heldout AMI_CACHE RESULT_DIR MODEL_DIR --packaged-worker EXECUTABLE | probe-unload PCM VMMAP_LOG [MODEL_DIR]");
    };
    if operation == "verify-model" {
        let model_dir = model_path(args.next())?;
        ensure!(args.next().is_none(), "unexpected argument");
        let manifest = ModelManifest::from_json_bytes(MODEL_MANIFEST)?;
        ModelInstaller::verify_directory(&model_dir, &manifest, &AtomicBool::new(false))?;
        return Ok(());
    }
    if operation == "probe-unload" {
        let pcm = read_window(&PathBuf::from(args.next().context("missing PCM")?))?;
        let map_path = PathBuf::from(args.next().context("missing VMMAP_LOG")?);
        let model_dir = model_path(args.next())?;
        ensure!(args.next().is_none(), "unexpected argument");
        return probe_unload(&pcm, &model_dir, &map_path);
    }
    let paced = operation == "ami-heldout-paced";
    let heldout_only = operation == "ami-heldout" || paced;
    ensure!(operation == "ami" || heldout_only, "unexpected operation");
    let corpus: PathBuf = args.next().context("missing AMI_CACHE")?.into();
    let result: PathBuf = args.next().context("missing RESULT_DIR")?.into();
    let model_dir = model_path(args.next())?;
    let packaged_worker: Option<PathBuf> = match args.next() {
        #[cfg(feature = "ami-product-benchmark")]
        Some(arg) if operation == "ami-heldout" && arg == "--packaged-worker" => {
            let path = PathBuf::from(args.next().context("missing packaged worker executable")?);
            ensure!(
                path.is_absolute() && path.is_file(),
                "packaged worker must be an absolute path to a file"
            );
            let manifest = ModelManifest::from_json_bytes(MODEL_MANIFEST)?;
            ModelInstaller::verify_directory(&model_dir, &manifest, &AtomicBool::new(false))?;
            Some(path)
        }
        None => None,
        Some(_) => bail!("unexpected argument"),
    };
    ensure!(args.next().is_none(), "unexpected argument");
    fs::create_dir_all(&result)?;
    let file = if paced || packaged_worker.is_some() {
        let name = if paced {
            "paced-heldout.jsonl"
        } else {
            "heldout.jsonl"
        };
        File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(result.join(name))?
    } else {
        File::create(result.join("heldout.jsonl"))?
    };
    let mut heldout = BufWriter::new(file);
    let engine = Arc::new(ObservedEngine {
        core: CoreMlTdtEngine::new(&model_dir),
        started: AtomicUsize::new(0),
        active: AtomicBool::new(false),
    });
    let (backend, engine_name): (Arc<dyn SpeechEngine>, _) = match packaged_worker {
        #[cfg(feature = "ami-product-benchmark")]
        Some(executable) => (
            Arc::new(CoreMlProcessEngine::new_packaged_benchmark(
                &model_dir, executable,
            )),
            PROCESS_ENGINE,
        ),
        _ => (engine.clone(), ENGINE),
    };
    let worker = SingleModelWorker::new(backend.clone());
    let baseline = checked_memory()?;
    let start = Instant::now();
    backend.ensure_loaded()?;
    let load_seconds = start.elapsed().as_secs_f64();
    let after_load = checked_memory()?;
    let mut peaks = Peaks::new();
    if heldout_only {
        heldout_replay(
            &corpus.join("paired-corpus-v1"),
            &mut heldout,
            &worker,
            &mut peaks,
            paced.then_some(result.as_path()),
            engine_name,
        )?;
        heldout.flush()?;
        return Ok(());
    }
    let mut dense = BufWriter::new(File::create(result.join("dense.jsonl"))?);
    let start = Instant::now();
    let cancel_pcm = dense_replay(
        &corpus.join("corpus-v1"),
        &mut dense,
        &worker,
        &mut peaks,
        load_seconds,
    )?;
    dense.flush()?;
    let dense_seconds = start.elapsed().as_secs_f64();
    eprintln!("Dense AMI replay completed in {dense_seconds:.2} s");
    heldout_replay(
        &corpus.join("paired-corpus-v1"),
        &mut heldout,
        &worker,
        &mut peaks,
        None,
        ENGINE,
    )?;
    heldout.flush()?;
    let cancellation_attempts = cancellation(&engine, &worker, &cancel_pcm)?;
    drop(cancel_pcm);
    worker.unload_sync();
    ensure!(!engine.is_loaded(), "worker retained the loaded model");
    thread::sleep(Duration::from_millis(200));
    let unloaded = checked_memory()?;
    let reload_start = Instant::now();
    engine.ensure_loaded()?;
    let warm_reload_ms = reload_start.elapsed().as_secs_f64() * 1_000.0;
    worker.shutdown();
    let vmmap_exit = capture_memory_map(&result.join("memory-after-reload-and-unload.txt"))?;
    let report = json!({
        "backend": ENGINE,
        "single_shared_model": true,
        "paced": false,
        "dense_wall_seconds": dense_seconds,
        "initial_load_ms": load_seconds * 1_000.0,
        "warm_reload_ms": warm_reload_ms,
        "cancellation_attempts": cancellation_attempts,
        "memory": {
            "baseline": baseline, "after_load": after_load, "unloaded_after_200ms": unloaded,
            "sampled_peak_active_rss_bytes": peaks.rss,
            "sampled_peak_active_footprint_bytes": peaks.footprint,
            "post_reload_unload_vmmap_exit": vmmap_exit,
        },
    });
    let mut runtime = File::create(result.join("runtime.json"))?;
    serde_json::to_writer_pretty(&mut runtime, &report)?;
    runtime.write_all(b"\n")?;
    Ok(())
}
