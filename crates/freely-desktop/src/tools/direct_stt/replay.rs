//! Command entry point and dense calibration for the standalone macOS AMI benchmark.
use anyhow::{bail, ensure, Context, Result};
#[cfg(feature = "ami-product-benchmark")]
use freely_platform_mac::CoreMlProcessEngine;
use freely_stt::tdt::{MAX_MODEL_SAMPLES, SAMPLE_RATE};
use freely_stt::{ModelInstaller, ModelManifest, SingleModelWorker, SpeechEngine, SttSource};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::mem::size_of;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

#[path = "endpoint.rs"]
mod endpoint;
#[path = "../benchmark_support/pcm.rs"]
mod pcm;
#[path = "probes.rs"]
mod probes;

use self::endpoint::heldout_replay;
use self::probes::{
    cancellation, capture_memory_map, checked_memory, probe_unload, ObservedEngine, Peaks,
};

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
    pcm::decode(&bytes)
}

fn create_evidence(path: &Path) -> Result<File> {
    File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("create new benchmark evidence {}", path.display()))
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
            // Calibration submits the same immutable prefix to both source queues.
            let prefix = Arc::new(pcm[..end].to_vec());
            let pending =
                sources.map(|source| worker.submit_shared(source, 1, Arc::clone(&prefix)));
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
    let name = if paced {
        "paced-heldout.jsonl"
    } else {
        "heldout.jsonl"
    };
    let mut heldout = BufWriter::new(create_evidence(&result.join(name))?);
    let engine = Arc::new(ObservedEngine::new(&model_dir));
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
    let mut dense = BufWriter::new(create_evidence(&result.join("dense.jsonl"))?);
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
    let mut runtime = create_evidence(&result.join("runtime.json"))?;
    serde_json::to_writer_pretty(&mut runtime, &report)?;
    runtime.write_all(b"\n")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn evidence_belongs_to_one_private_replay() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("heldout.jsonl");
        create_evidence(&path)
            .unwrap()
            .write_all(b"fixture")
            .unwrap();
        assert!(create_evidence(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"fixture");
        assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o077, 0);
    }
}
