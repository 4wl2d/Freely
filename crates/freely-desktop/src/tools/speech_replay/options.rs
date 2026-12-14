//! Parse replay options before starting a worker or writing evidence.
use super::memory_gate;
use anyhow::{ensure, Context, Result};
use std::ffi::OsString;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(super) const FRAMES_PER_SECOND: usize = 50;
pub(super) const SAMPLES_PER_FRAME: usize = 16_000 / FRAMES_PER_SECOND;

#[cfg(target_os = "windows")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum OrtMode {
    #[default]
    Default,
    NoSpinning,
    CropActualMel,
    CropPartialMel,
}

#[cfg(target_os = "windows")]
impl OrtMode {
    fn select(&mut self, mode: Self) -> Result<()> {
        ensure!(
            *self == Self::Default,
            "choose only one ONNX diagnostic mode"
        );
        *self = mode;
        Ok(())
    }
}

#[derive(Debug)]
pub(super) struct Options {
    pub(super) duration: Duration,
    pub(super) total_frames: usize,
    pub(super) corpus_dir: PathBuf,
    pub(super) output_path: PathBuf,
    pub(super) trace_path: Option<PathBuf>,
    pub(super) isolated: bool,
    pub(super) release_memory_gate: bool,
    #[cfg(target_os = "windows")]
    pub(super) model_root: Option<PathBuf>,
    #[cfg(target_os = "windows")]
    pub(super) ort_mode: OrtMode,
}

impl Options {
    pub(super) fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Self> {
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
        let mut ort_mode = OrtMode::default();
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
                    output_path =
                        Some(PathBuf::from(args.next().context("missing --output path")?));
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
                Some("--ort-no-intra-spinning") => ort_mode.select(OrtMode::NoSpinning)?,
                #[cfg(target_os = "windows")]
                Some("--ort-crop-actual-mel") => ort_mode.select(OrtMode::CropActualMel)?,
                #[cfg(target_os = "windows")]
                Some("--ort-crop-partial-actual-mel") => {
                    ort_mode.select(OrtMode::CropPartialMel)?
                }
                Some("--memory-trace") => trace_memory = true,
                Some("--release-memory-gate") => release_memory_gate = true,
                _ => anyhow::bail!("unrecognized soak option"),
            }
        }
        #[cfg(target_os = "windows")]
        ensure!(
            !release_memory_gate || ort_mode == OrtMode::Default,
            "ONNX diagnostic modes cannot be used with --release-memory-gate"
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
        let total_frames = frame_count(duration)?;
        #[cfg(target_os = "macos")]
        let output_path = output_path.unwrap_or_else(|| {
            // A plain invocation must never replace the tracked 60-second baseline.
            let variant = if isolated { "-process" } else { "" };
            let id = uuid::Uuid::new_v4();
            let path = PathBuf::from(format!(
                "Benchmarks/results/local/rust-phase2{variant}-soak-{duration_secs}s-{id}.json"
            ));
            eprintln!("Benchmark report: {}", path.display());
            path
        });
        #[cfg(target_os = "windows")]
        let output_path = {
            let path =
                output_path.context("Windows speech replay requires an absolute --output path")?;
            ensure!(
                path.is_absolute(),
                "Windows speech replay requires an absolute --output path"
            );
            path
        };
        ensure!(
            output_path.file_name().is_some()
                && !output_path.try_exists()?
                && !output_path.is_symlink(),
            "choose a new --output file for replay evidence"
        );
        let trace_path = (trace_memory || release_memory_gate)
            .then(|| output_path.with_extension("memory.jsonl"));
        Ok(Self {
            duration,
            total_frames,
            corpus_dir,
            output_path,
            trace_path,
            isolated,
            release_memory_gate,
            #[cfg(target_os = "windows")]
            model_root,
            #[cfg(target_os = "windows")]
            ort_mode,
        })
    }
}

fn frame_count(duration: Duration) -> Result<usize> {
    // A decimal such as 0.58 rounds below 29 when multiplied by 50 as f64.
    let count = usize::try_from(duration.as_nanos() * FRAMES_PER_SECOND as u128 / 1_000_000_000)
        .context("duration is outside the supported range")?;
    ensure!(
        count > 0 && count.checked_mul(SAMPLES_PER_FRAME).is_some(),
        "duration is outside the supported range"
    );
    Ok(count)
}

pub(super) fn new_output(path: &Path) -> Result<File> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Check atomically again at the write, possibly four hours after parsing.
    File::create_new(path).with_context(|| format!("create replay evidence {}", path.display()))
}

pub(super) fn write_report(output_path: &Path, report: &str) -> Result<()> {
    new_output(output_path)?.write_all(report.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(arguments: &[&str], output: &Path) -> Result<Options> {
        Options::parse(
            arguments
                .iter()
                .map(OsString::from)
                .chain([OsString::from("--output"), output.as_os_str().to_owned()]),
        )
    }

    #[test]
    fn complete_twenty_ms_frames_are_not_lost_to_floating_point_rounding() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("report.json");
        let replay = parse(&["--seconds", "0.58", "--memory-trace"], &path).unwrap();
        assert_eq!(replay.total_frames, 29);
        assert_eq!(replay.trace_path, Some(path.with_extension("memory.jsonl")));
        assert!(parse(&["--seconds", "0.019"], &path).is_err());
        assert!(parse(&["--seconds", "NaN"], &path).is_err());
    }

    #[test]
    fn replay_never_overwrites_existing_evidence() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("report.json");
        let options = parse(&[], &path).unwrap();
        std::fs::write(&path, "existing").unwrap();
        assert!(write_report(&options.output_path, "replacement").is_err());
        assert!(parse(&[], &path).is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), "existing");
    }

    #[test]
    fn release_gate_requires_the_full_isolated_replay() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("report.json");
        let mut args = vec!["--release-memory-gate"];
        #[cfg(target_os = "macos")]
        {
            assert!(parse(&args, &path).is_err());
            args.push("--coreml-process");
        }
        let replay = parse(&args, &path).unwrap();
        assert!(replay.isolated && replay.trace_path.is_some());
        assert_eq!(
            replay.total_frames,
            memory_gate::RUN_SECONDS as usize * FRAMES_PER_SECOND
        );
        args.extend(["--seconds", "120"]);
        assert!(parse(&args, &path).is_err());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn onnx_diagnostic_modes_are_exclusive_and_never_release_evidence() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("report.json");
        for (flag, mode) in [
            ("--ort-no-intra-spinning", OrtMode::NoSpinning),
            ("--ort-crop-actual-mel", OrtMode::CropActualMel),
            ("--ort-crop-partial-actual-mel", OrtMode::CropPartialMel),
        ] {
            assert_eq!(parse(&[flag], &path).unwrap().ort_mode, mode);
            assert!(parse(&[flag, "--release-memory-gate"], &path).is_err());
            assert!(parse(&[flag, "--ort-crop-actual-mel"], &path).is_err());
        }
    }
}
