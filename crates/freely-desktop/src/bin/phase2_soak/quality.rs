#[path = "quality_metrics.rs"]
mod metrics;

use anyhow::{ensure, Context, Result};
use freely_platform_win::{OrtModelInstallation, OrtProcessEngine};
use freely_stt::{SpeechEngine, SpeechHypothesis};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;
use windows::Win32::System::SystemInformation::{
    IMAGE_FILE_MACHINE, IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64,
    IMAGE_FILE_MACHINE_UNKNOWN,
};
use windows::Win32::System::Threading::{GetCurrentProcess, IsWow64Process2, WaitForSingleObject};

const SAMPLE_RATE: usize = 16_000;
const CLIPS_PER_SOURCE: usize = 60;
const MAX_PLAN_BYTES: u64 = 128 * 1024;
const RUN_BUDGET: Duration = Duration::from_secs(300);
const WORKER_EXIT_WAIT_MS: u32 = 1000;

pub(crate) fn run(args: impl Iterator<Item = OsString>) -> Result<()> {
    let mut args = args.peekable();
    if args.next_if(|arg| arg == "--quality-pair").is_some() {
        quality_pair(args)
    } else {
        crate::speech_replay::run(args)
    }
}

fn quality_pair(mut args: impl Iterator<Item = OsString>) -> Result<()> {
    let mut options = BTreeMap::new();
    while let Some(flag) = args.next() {
        let flag = flag
            .into_string()
            .map_err(|_| anyhow::anyhow!("invalid quality option"))?;
        let value = args.next().context("missing quality option value")?;
        ensure!(
            options.insert(flag, value).is_none(),
            "duplicate quality option"
        );
    }
    let mut take = |key: &str| {
        options
            .remove(key)
            .with_context(|| format!("quality pair requires {key}"))
    };
    let seconds = take("--seconds")?;
    let seconds = match seconds.to_str() {
        Some("1") => 1,
        Some("5") => 5,
        _ => anyhow::bail!("quality pair seconds must be 1 or 5"),
    };
    let plan = PathBuf::from(take("--fixture-plan")?);
    let model_root = PathBuf::from(take("--model-root")?);
    let output = PathBuf::from(take("--output")?);
    let plan_pin = parse_pin(take("--fixture-plan-sha256")?)?;
    let executable_pin = parse_pin(take("--installed-exe-sha256")?)?;
    let runtime_pin = parse_pin(take("--installed-onnx-sha256")?)?;
    ensure!(options.is_empty(), "unrecognized quality option");
    ensure!(
        plan.is_absolute()
            && model_root.is_absolute()
            && output.is_absolute()
            && output.file_name().is_some()
            && !output.exists(),
        "quality pair requires absolute input paths and a new absolute report path"
    );
    let native = native_machine()?;
    let executable = std::env::current_exe()?.canonicalize()?;
    let runtime = executable.with_file_name("onnxruntime.dll");
    // Hold both files against replacement for the entire comparison.
    let _image = open_verified_file(&executable, &executable_pin)
        .context("verify installed Freely executable for quality pair")?;
    let _runtime = open_verified_file(&runtime, &runtime_pin)
        .context("verify installed ONNX Runtime for quality pair")?;
    let fixtures = prepare_fixtures(&plan, &plan_pin, seconds)?;
    let models = OrtModelInstallation::new(&model_root)?;
    let model_revisions = [
        (
            &models.transducer.manifest.id,
            &models.transducer.manifest.revision,
        ),
        (
            &models.preprocessor.manifest.id,
            &models.preprocessor.manifest.revision,
        ),
    ];

    let started = Instant::now();
    let cancel = AtomicBool::new(false);
    let (padded, crop) = std::thread::scope(|scope| -> Result<_> {
        let (stop, wait) = mpsc::channel();
        let cancelled = &cancel;
        std::thread::Builder::new()
            .name("freely-quality-deadline".into())
            .spawn_scoped(scope, move || {
                if wait.recv_timeout(RUN_BUDGET) == Err(mpsc::RecvTimeoutError::Timeout) {
                    cancelled.store(true, Ordering::Release);
                }
            })?;
        let padded = decode(
            OrtProcessEngine::new(&model_root, &executable),
            &fixtures,
            cancelled,
        );
        let crop = if padded.can_start_next(cancelled) {
            decode(
                OrtProcessEngine::new_with_cropped_actual_mel(&model_root, &executable),
                &fixtures,
                cancelled,
            )
        } else {
            Variant::unattempted(fixtures.len())
        };
        let _ = stop.send(());
        Ok((padded, crop))
    })?;
    let deadline_reached = cancel.load(Ordering::Acquire);
    let complete = !deadline_reached && padded.complete() && crop.complete();
    let report = json!({
        "scope": "native Windows installed ONNX fixed-window quality diagnostic",
        "wordProfile": "ami",
        "seconds": seconds,
        "nativeMachine": native,
        "executableSha256": executable_pin,
        "onnxRuntimeSha256": runtime_pin,
        "fixturePlanSha256": plan_pin,
        "modelRevisions": model_revisions,
        "variantOrder": ["padded", "cropActualMel"],
        "elapsedMilliseconds": started.elapsed().as_millis(),
        "deadlineReached": deadline_reached,
        "complete": complete,
        "paddedWorker": padded.worker_receipt(),
        "cropActualMelWorker": crop.worker_receipt(),
        "localUser": summarize(&fixtures, &padded.results, &crop.results, Some(Source::LocalUser)),
        "systemAudio": summarize(&fixtures, &padded.results, &crop.results, Some(Source::SystemAudio)),
        "allSources": summarize(&fixtures, &padded.results, &crop.results, None),
    });
    let mut staging = tempfile::NamedTempFile::new_in(output.parent().unwrap())?;
    serde_json::to_writer_pretty(staging.as_file_mut(), &report)?;
    staging.write_all(b"\n")?;
    staging.as_file().sync_all()?;
    staging
        .persist_noclobber(output)
        .map_err(|failure| failure.error)?;
    ensure!(
        complete,
        "quality pair failed or did not confirm worker retirement; see the aggregate report"
    );
    Ok(())
}

fn native_machine() -> Result<u16> {
    let mut emulated = IMAGE_FILE_MACHINE::default();
    let mut native = IMAGE_FILE_MACHINE::default();
    unsafe { IsWow64Process2(GetCurrentProcess(), &mut emulated, Some(&mut native)) }?;
    let expected = match std::env::consts::ARCH {
        "aarch64" => IMAGE_FILE_MACHINE_ARM64,
        "x86_64" => IMAGE_FILE_MACHINE_AMD64,
        _ => anyhow::bail!("quality pair requires Windows ARM64 or x64"),
    };
    ensure!(
        emulated == IMAGE_FILE_MACHINE_UNKNOWN && native == expected,
        "quality pair requires a native Windows process"
    );
    Ok(native.0)
}

fn parse_pin(value: OsString) -> Result<String> {
    let value = value.to_str().context("invalid quality SHA-256")?;
    ensure!(
        value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "quality SHA-256 must be 64 hexadecimal digits"
    );
    Ok(value.to_ascii_lowercase())
}

fn hash_hex(digest: &[u8]) -> String {
    let mut result = String::with_capacity(digest.len() * 2);
    for byte in digest {
        write!(&mut result, "{byte:02x}").expect("write SHA-256 into String");
    }
    result
}

fn open_verified_file(path: &Path, pin: &str) -> Result<File> {
    let mut file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .open(path)?;
    let mut sha = Sha256::new();
    let mut buffer = [0; 65536];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        sha.update(&buffer[..count]);
    }
    ensure!(
        hash_hex(&sha.finalize()) == pin,
        "quality file SHA-256 mismatch"
    );
    Ok(file)
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Source {
    LocalUser,
    SystemAudio,
}

impl Source {
    fn file(self) -> &'static str {
        match self {
            Self::LocalUser => "local.f32",
            Self::SystemAudio => "remote.f32",
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PlanEntry {
    id: String,
    source: Source,
    file: String,
    start_sample: u64,
    sample_count: usize,
    sha256: String,
    reference: String,
}

struct Fixture {
    source: Source,
    audio: Vec<f32>,
    reference: Vec<String>,
}

fn prepare_fixtures(plan: &Path, plan_pin: &str, seconds: usize) -> Result<Vec<Fixture>> {
    let mut bytes = Vec::new();
    File::open(plan)?
        .take(MAX_PLAN_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_PLAN_BYTES,
        "quality plan is too large"
    );
    ensure!(
        hash_hex(&Sha256::digest(&bytes)) == plan_pin,
        "quality plan SHA-256 mismatch"
    );
    let plan_root = plan.parent().unwrap();
    let mut local = File::open(plan_root.join(Source::LocalUser.file()))?;
    let mut remote = File::open(plan_root.join(Source::SystemAudio.file()))?;
    let entries = parse_plan(&bytes)?;
    let mut ids = BTreeSet::new();
    let mut fixtures = Vec::new();
    for entry in entries
        .into_iter()
        .filter(|entry| entry.sample_count == seconds * SAMPLE_RATE)
    {
        ensure!(
            entry.file == entry.source.file()
                && ids.insert(entry.id)
                && entry.reference.len() <= 4096
                && fixtures.len() < 2 * CLIPS_PER_SOURCE,
            "invalid fixed-window fixture"
        );
        let file = match entry.source {
            Source::LocalUser => &mut local,
            Source::SystemAudio => &mut remote,
        };
        let offset = entry
            .start_sample
            .checked_mul(4)
            .context("fixture sample offset overflow")?;
        file.seek(SeekFrom::Start(offset))?;
        let mut clip = vec![0; entry.sample_count * 4];
        file.read_exact(&mut clip)?;
        ensure!(
            hash_hex(&Sha256::digest(&clip)) == entry.sha256,
            "fixed-window PCM SHA-256 mismatch"
        );
        let audio: Vec<_> = clip
            .chunks_exact(4)
            .map(|bytes| f32::from_le_bytes(bytes.try_into().unwrap()))
            .collect();
        ensure!(
            audio.iter().all(|sample| sample.is_finite()),
            "nonfinite fixture PCM"
        );
        fixtures.push(Fixture {
            source: entry.source,
            audio,
            reference: metrics::words(&entry.reference),
        });
    }
    let local = fixtures
        .iter()
        .filter(|fixture| fixture.source == Source::LocalUser)
        .count();
    ensure!(
        local == CLIPS_PER_SOURCE && fixtures.len() == 2 * CLIPS_PER_SOURCE,
        "quality plan must bind all 60 selected windows per source"
    );
    Ok(fixtures)
}

fn parse_plan(bytes: &[u8]) -> Result<Vec<PlanEntry>> {
    serde_json::from_slice(bytes).map_err(|error| {
        anyhow::anyhow!(
            "invalid quality plan (line {}, column {})",
            error.line(),
            error.column()
        )
    })
}

struct Variant {
    attempted: bool,
    warmed: bool,
    worker_pinned: bool,
    worker_exit_verified: bool,
    results: Vec<Option<SpeechHypothesis>>,
}

impl Variant {
    fn unattempted(windows: usize) -> Self {
        Self {
            attempted: false,
            warmed: false,
            worker_pinned: false,
            worker_exit_verified: false,
            results: vec![None; windows],
        }
    }

    fn can_start_next(&self, cancel: &AtomicBool) -> bool {
        self.worker_pinned
            && self.warmed
            && self.worker_exit_verified
            && !cancel.load(Ordering::Acquire)
    }

    fn complete(&self) -> bool {
        self.worker_pinned
            && self.warmed
            && self.worker_exit_verified
            && self.results.iter().all(Option::is_some)
    }

    fn worker_receipt(&self) -> Value {
        json!({
            "attempted": self.attempted,
            "warmed": self.warmed,
            "workerHandlePinned": self.worker_pinned,
            "workerExitVerified": self.worker_exit_verified,
        })
    }
}

fn decode(engine: OrtProcessEngine, fixtures: &[Fixture], cancel: &AtomicBool) -> Variant {
    let mut result = Variant::unattempted(fixtures.len());
    result.attempted = true;
    let worker = engine.pin_loaded_worker_for_diagnostics(cancel).ok();
    result.worker_pinned = worker.is_some();
    if let Some(handle) = worker.as_ref() {
        let warmup = fixtures
            .iter()
            .find(|fixture| !fixture.reference.is_empty())
            .unwrap_or(&fixtures[0]);
        result.warmed = worker_alive(handle)
            && engine
                .transcribe_loaded_for_diagnostics(&warmup.audio, cancel)
                .is_ok()
            && worker_alive(handle);
        if result.warmed {
            for (fixture, destination) in fixtures.iter().zip(&mut result.results) {
                if cancel.load(Ordering::Acquire) || !worker_alive(handle) {
                    break;
                }
                let decoded = engine.transcribe_loaded_for_diagnostics(&fixture.audio, cancel);
                if !worker_alive(handle) {
                    break;
                }
                *destination = decoded.ok();
            }
        }
    }
    engine.unload();
    result.worker_exit_verified = worker.is_some_and(|handle| {
        // The duplicate continues to name the same native process even after unload clears its PID.
        unsafe {
            WaitForSingleObject(HANDLE(handle.as_raw_handle()), WORKER_EXIT_WAIT_MS)
                == WAIT_OBJECT_0
        }
    });
    result
}

fn worker_alive(handle: &OwnedHandle) -> bool {
    unsafe { WaitForSingleObject(HANDLE(handle.as_raw_handle()), 0) == WAIT_TIMEOUT }
}

#[derive(Default)]
struct Scores {
    completed: usize,
    empty: usize,
    word_errors: usize,
    words_on_empty_reference: usize,
    processing_ms: Vec<f64>,
}

impl Scores {
    fn observe(&mut self, reference: &[String], result: Option<&SpeechHypothesis>) -> Vec<String> {
        let hypothesis = match result {
            Some(result) => {
                self.completed += 1;
                self.processing_ms.push(result.processing_ms);
                let words = metrics::words(&result.text);
                self.empty += usize::from(words.is_empty());
                words
            }
            None => Vec::new(),
        };
        self.word_errors += metrics::edit_distance(reference, &hypothesis);
        if reference.is_empty() {
            self.words_on_empty_reference += hypothesis.len();
        }
        hypothesis
    }

    fn aggregate(mut self, windows: usize, reference_words: usize) -> Value {
        self.processing_ms.sort_by(f64::total_cmp);
        let percentile = |percent: usize| {
            let rank = (self.processing_ms.len() * percent).div_ceil(100usize);
            rank.checked_sub(1).map(|index| self.processing_ms[index])
        };
        json!({
            "completedWindows": self.completed,
            "failedOrUnattemptedWindows": windows - self.completed,
            "emptySuccessfulWindows": self.empty,
            "wordErrors": self.word_errors,
            "wer": (reference_words > 0).then(|| self.word_errors as f64 / reference_words as f64),
            "wordsOnEmptyReference": self.words_on_empty_reference,
            "workerProcessingMsP50": percentile(50usize),
            "workerProcessingMsP95": percentile(95usize),
        })
    }
}

fn summarize(
    fixtures: &[Fixture],
    padded: &[Option<SpeechHypothesis>],
    crop: &[Option<SpeechHypothesis>],
    source: Option<Source>,
) -> Value {
    let (mut padded_scores, mut crop_scores) = (Scores::default(), Scores::default());
    let (mut windows, mut reference_words, mut empty_reference) = (0, 0, 0);
    let (mut comparable, mut raw_changes, mut normalized_changes, mut token_count_changes) =
        (0, 0, 0, 0);
    let mut different_text_same_token_count = 0;
    for ((fixture, padded), crop) in fixtures.iter().zip(padded).zip(crop) {
        if source.is_some_and(|source| source != fixture.source) {
            continue;
        }
        windows += 1;
        reference_words += fixture.reference.len();
        empty_reference += usize::from(fixture.reference.is_empty());
        let padded_words = padded_scores.observe(&fixture.reference, padded.as_ref());
        let crop_words = crop_scores.observe(&fixture.reference, crop.as_ref());
        if let (Some(padded), Some(crop)) = (padded, crop) {
            comparable += 1;
            raw_changes += usize::from(padded.text != crop.text);
            normalized_changes += usize::from(padded_words != crop_words);
            token_count_changes += usize::from(padded.token_count != crop.token_count);
            different_text_same_token_count +=
                usize::from(padded.text != crop.text && padded.token_count == crop.token_count);
        }
    }
    json!({
        "plannedWindows": windows,
        "comparableWindows": comparable,
        "referenceWords": reference_words,
        "emptyReferenceWindows": empty_reference,
        "differentExactTranscripts": raw_changes,
        "differentNormalizedTranscripts": normalized_changes,
        "differentTokenCounts": token_count_changes,
        "differentExactTranscriptsSameTokenCount": different_text_same_token_count,
        "padded": padded_scores.aggregate(windows, reference_words),
        "cropActualMel": crop_scores.aggregate(windows, reference_words),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_plan_error_does_not_echo_private_fields() {
        let error = parse_plan(br#"[{"id":"private-id","source":"private-source","file":"local.f32","startSample":0,"sampleCount":80000,"sha256":"incomplete","reference":"private-reference"}]"#)
            .err()
            .unwrap();
        let message = format!("{error:#}");
        assert!(message.starts_with("invalid quality plan (line 1, column "));
        assert!(!message.contains("private"));
    }

    #[test]
    fn another_variant_requires_proven_exit_after_warmup() {
        let cancel = AtomicBool::new(false);
        let mut first = Variant::unattempted(1);
        first.warmed = true;
        assert!(!first.can_start_next(&cancel));
        first.worker_exit_verified = true;
        assert!(!first.can_start_next(&cancel));
        first.worker_pinned = true;
        assert!(first.can_start_next(&cancel));
        first.warmed = false;
        assert!(!first.can_start_next(&cancel));
        first.warmed = true;
        cancel.store(true, Ordering::Release);
        assert!(!first.can_start_next(&cancel));
    }
}
