use anyhow::{ensure, Context, Result};
use freely_app::{
    AppStateSlices, AudioCaptureBackend, DisabledScreenCapture, SessionCoordinator,
    SystemAudioSelection, TranscriberFactory,
};
use freely_audio::{
    monotonic_uptime_seconds, AudioCaptureError, AudioIngress, BenchmarkDecodeTiming,
    SpeechTranscribing, WorkerTranscriberAdapter,
};
use freely_core::{AudioSource, SessionPhase, SourceStatus, TranscriptEvent, TranscriptFinality};
use freely_llm::{LlmError, LlmEventStream, LlmProviding, LlmRequest, SharedRequestBudget};
use freely_platform_mac::CoreMlProcessEngine;
use freely_storage::{AppPreferences, SystemAudioScope};
use freely_stt::{
    ModelInstaller, ModelManifest, SingleModelWorker, SpeechDecodeIntent, SpeechEngine,
    SpeechHypothesis, SttError,
};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::future::Future;
use std::io::{BufWriter, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

#[path = "../benchmark_support/frame_clock.rs"]
mod frame_clock;

const SAMPLE_RATE: usize = 16_000;
const FRAME_SAMPLES: usize = 320;
const SPOKEN_FRAMES: u32 = 15_000;
const TOTAL_FRAMES: u32 = SPOKEN_FRAMES + 50;
const SOURCES: [AudioSource; 2] = [AudioSource::LocalUser, AudioSource::SystemAudio];

fn fixture(source: AudioSource) -> &'static str {
    match source {
        AudioSource::LocalUser => "localUser-EN2001a-1200-1500",
        AudioSource::SystemAudio => "systemAudio-EN2001a-1200-1500",
    }
}

#[derive(Default)]
struct Capture {
    ingress: Mutex<[Option<Arc<AudioIngress>>; 2]>,
}

impl Capture {
    fn open(&self, lane: usize, ingress: Arc<AudioIngress>) -> Result<(), AudioCaptureError> {
        let mut lanes = self.ingress.lock();
        if lanes[lane].is_some() {
            return Err(AudioCaptureError::Configuration(
                "Benchmark lane already started".into(),
            ));
        }
        lanes[lane] = Some(ingress);
        Ok(())
    }

    fn close(&self, lane: usize) {
        if let Some(ingress) = self.ingress.lock()[lane].take() {
            ingress.close();
        }
    }

    fn both(&self) -> Result<[Arc<AudioIngress>; 2]> {
        let lanes = self.ingress.lock();
        Ok([
            lanes[0]
                .clone()
                .context("Local fixture ingress was not installed")?,
            lanes[1]
                .clone()
                .context("Meeting fixture ingress was not installed")?,
        ])
    }
}

impl AudioCaptureBackend for Capture {
    fn start_microphone(
        &self,
        _: Option<String>,
        ingress: Arc<AudioIngress>,
    ) -> Pin<Box<dyn Future<Output = Result<(), AudioCaptureError>> + Send + '_>> {
        Box::pin(async move { self.open(0, ingress) })
    }

    fn stop_microphone(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async { self.close(0) })
    }

    fn start_system(
        &self,
        _: SystemAudioSelection,
        ingress: Arc<AudioIngress>,
    ) -> Pin<Box<dyn Future<Output = Result<(), AudioCaptureError>> + Send + '_>> {
        Box::pin(async move { self.open(1, ingress) })
    }

    fn stop_system(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async { self.close(1) })
    }
}

struct NoAnswer;

impl LlmProviding for NoAnswer {
    fn stream(
        &self,
        _: LlmRequest,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        Box::pin(async { Err(LlmError::Cancelled) })
    }

    fn cancel_all(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async {})
    }
}

enum Event {
    Input {
        frame: u32,
        available: f64,
    },
    Decode {
        timing: BenchmarkDecodeTiming,
        pre_suppression_hypothesis: Option<String>,
    },
    Accepted {
        event: TranscriptEvent,
        at: f64,
    },
}

struct Trace {
    clock_origin: OnceLock<f64>,
    events: Mutex<Vec<Event>>,
    record_decoder_hypotheses: bool,
}

struct ObservedTranscriber {
    adapter: WorkerTranscriberAdapter,
    trace: Arc<Trace>,
}

impl SpeechTranscribing for ObservedTranscriber {
    fn transcribe(
        &self,
        samples: &[f32],
        cancel: &AtomicBool,
    ) -> Result<SpeechHypothesis, SttError> {
        self.adapter.transcribe(samples, cancel)
    }

    fn transcribe_shared(
        &self,
        samples: Arc<Vec<f32>>,
        cancel: &AtomicBool,
    ) -> Result<SpeechHypothesis, SttError> {
        self.adapter.transcribe_shared(samples, cancel)
    }

    fn transcribe_shared_with_intent(
        &self,
        samples: Arc<Vec<f32>>,
        cancel: &AtomicBool,
        intent: SpeechDecodeIntent,
    ) -> Result<SpeechHypothesis, SttError> {
        self.adapter
            .transcribe_shared_with_intent(samples, cancel, intent)
    }

    fn stop(&self) {
        self.adapter.stop();
    }

    fn observe_benchmark_decode(&self, timing: BenchmarkDecodeTiming, hypothesis: &str) {
        self.trace.events.lock().push(Event::Decode {
            timing,
            pre_suppression_hypothesis: self
                .trace
                .record_decoder_hypotheses
                .then(|| hypothesis.to_owned()),
        });
    }
}

fn read_pcm(path: &Path) -> Result<(Vec<f32>, String)> {
    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    ensure!(
        bytes.len() == SPOKEN_FRAMES as usize * FRAME_SAMPLES * size_of::<f32>(),
        "expected 300 seconds of mono 16 kHz float PCM in {}",
        path.display()
    );
    let samples: Vec<_> = bytes
        .chunks_exact(4)
        .map(|raw| f32::from_le_bytes(raw.try_into().unwrap()))
        .collect();
    ensure!(
        samples.iter().all(|sample| sample.is_finite()),
        "non-finite PCM input"
    );
    let mut checksum = Command::new("/usr/bin/shasum")
        .args(["-a", "256"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let sent = checksum
        .stdin
        .take()
        .context("missing checksum input")
        .and_then(|mut input| input.write_all(&bytes).map_err(anyhow::Error::from));
    let digest = checksum.wait_with_output()?;
    sent?;
    ensure!(digest.status.success(), "Could not hash the loaded PCM");
    let digest = String::from_utf8(digest.stdout)?;
    let hash = digest
        .split_whitespace()
        .next()
        .context("missing PCM SHA-256")?;
    ensure!(
        hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "invalid PCM SHA-256"
    );
    Ok((samples, hash.to_owned()))
}

fn feed(ingresses: [Arc<AudioIngress>; 2], tracks: [Vec<f32>; 2], trace: &Trace) -> Result<()> {
    let silence = [0.; FRAME_SAMPLES];
    let origin = monotonic_uptime_seconds();
    let started = Instant::now();
    assert!(trace.clock_origin.set(origin).is_ok());
    let mut previous = started;
    let mut prior_elapsed = 0.0;
    for frame in 1..=TOTAL_FRAMES {
        ensure!(
            ingresses.iter().all(|lane| lane.is_accepting()),
            "fixture ingress closed"
        );
        frame_clock::wait_for_frame(started, previous, frame)?;
        let timestamp = origin + f64::from(frame - 1) / 50.0;
        let index = (frame as usize - 1) * FRAME_SAMPLES;
        let available = monotonic_uptime_seconds();
        let elapsed = available - origin;
        frame_clock::verify_observed(frame, prior_elapsed, elapsed)?;
        previous = started + Duration::from_secs_f64(elapsed);
        prior_elapsed = elapsed;
        for (ingress, pcm) in ingresses.iter().zip(&tracks) {
            let samples = if frame <= SPOKEN_FRAMES {
                &pcm[index..index + FRAME_SAMPLES]
            } else {
                &silence
            };
            ingress.offer(samples, SAMPLE_RATE as f64, timestamp);
        }
        trace.events.lock().push(Event::Input { frame, available });
    }
    Ok(())
}

async fn exercise(
    slices: &AppStateSlices,
    capture: &Capture,
    tracks: [Vec<f32>; 2],
    trace: Arc<Trace>,
) -> Result<()> {
    let mut statuses = slices.subscribe_session_status();
    {
        let status = tokio::time::timeout(
            Duration::from_secs(15),
            statuses.wait_for(|status| {
                (status.phase == SessionPhase::Running
                    && SOURCES
                        .iter()
                        .all(|source| status.sources.get(source) == Some(&SourceStatus::Running)))
                    || status
                        .sources
                        .values()
                        .any(|source| matches!(source, SourceStatus::Failed(_)))
            }),
        )
        .await
        .context("Both benchmark sources did not start")??;
        ensure!(
            status.phase == SessionPhase::Running
                && SOURCES
                    .iter()
                    .all(|source| status.sources.get(source) == Some(&SourceStatus::Running)),
            "Benchmark source could not start: {:?}",
            status.sources
        );
    }
    let ingresses = capture.both()?;
    tokio::task::spawn_blocking(move || feed(ingresses, tracks, &trace)).await??;
    let mut metrics = slices.subscribe_source_metrics();
    {
        let drained = |snapshot: &freely_app::SourceMetricsSlice| {
            SOURCES.iter().all(|source| {
                snapshot.metrics.get(source).is_some_and(|metric| {
                    metric.received_frames == u64::from(TOTAL_FRAMES)
                        && metric.queued_seconds == 0.0
                        && metric.retained_batch_seconds == 0.0
                        && metric.dropped_seconds == 0.0
                        && metric.failure.is_none()
                })
            })
        };
        let result = tokio::time::timeout(
            Duration::from_secs(8),
            metrics.wait_for(|snapshot| {
                drained(snapshot)
                    || snapshot
                        .metrics
                        .values()
                        .any(|metric| metric.failure.is_some() || metric.dropped_seconds > 0.0)
            }),
        )
        .await
        .context("Paired product ingress did not drain")??;
        ensure!(
            drained(&result),
            "Fixture ingress dropped audio or failed: {:?}",
            result.metrics
        );
    }
    let mut transcript = slices.subscribe_transcript();
    let finalized = tokio::time::timeout(
        Duration::from_secs(5),
        transcript.wait_for(|view| {
            !view.gaps.is_empty()
                || SOURCES.iter().all(|source| {
                    let segments: Vec<_> = view
                        .segments
                        .iter()
                        .filter(|segment| segment.source == *source)
                        .collect();
                    !segments.is_empty()
                        && segments
                            .iter()
                            .all(|segment| segment.finality == TranscriptFinality::Final)
                })
        }),
    )
    .await
    .context("The paired product pipeline did not finalize after the silence tail")??;
    ensure!(
        finalized.gaps.is_empty(),
        "Product transcript contains an audio gap"
    );
    Ok(())
}

fn emit(file: &mut impl Write, row: Value) -> Result<()> {
    serde_json::to_writer(&mut *file, &row)?;
    file.write_all(b"\n")?;
    Ok(())
}

fn accepted(event: TranscriptEvent, elapsed: f64) -> Value {
    match event {
        TranscriptEvent::Upsert(segment)
        | TranscriptEvent::Insert(segment)
        | TranscriptEvent::Update(segment)
        | TranscriptEvent::Finalize(segment)
        | TranscriptEvent::Revise(segment) => json!({
            "event": "accepted", "kind": "revision", "source": segment.source,
            "fixture": fixture(segment.source), "segmentId": segment.id.raw_value(),
            "streamEpoch": segment.stream_epoch.raw_value(), "sequence": segment.sequence,
            "revision": segment.revision, "text": segment.text,
            "final": segment.finality == TranscriptFinality::Final, "wallElapsed": elapsed,
        }),
        TranscriptEvent::Retract {
            id,
            source,
            stream_epoch,
            sequence,
            revision,
        } => json!({
            "event": "accepted", "kind": "retract", "source": source, "fixture": fixture(source),
            "segmentId": id.raw_value(), "streamEpoch": stream_epoch.raw_value(),
            "sequence": sequence, "revision": revision, "wallElapsed": elapsed,
        }),
        TranscriptEvent::Gap(gap) => json!({
            "event": "accepted", "kind": "gap", "source": gap.source,
            "fixture": fixture(gap.source), "streamEpoch": gap.stream_epoch.raw_value(),
            "wallElapsed": elapsed,
        }),
    }
}

fn write_trace(
    file: &mut impl Write,
    trace: &Trace,
    model: &ModelManifest,
    input_hashes: &[String; 2],
    result: &Result<()>,
) -> Result<()> {
    emit(
        file,
        json!({
            "event": "clock", "clock": "monotonic", "unit": "seconds", "origin": "before_paced_input",
            "sampleRate": SAMPLE_RATE, "mode": "macos_session_coreml_component", "modelRevision": model.revision,
            "pcmSha256": { "localUser": input_hashes[0], "systemAudio": input_hashes[1] },
            "scoredAudioSeconds": 300, "trailingSilenceSeconds": 1,
        }),
    )?;
    let origin = trace.clock_origin.get().copied().unwrap_or_default();
    let records = std::mem::take(&mut *trace.events.lock());
    let mut frames = 0;
    for event in records {
        match event {
            Event::Input { frame, available } => {
                frames = frame;
                for source in SOURCES {
                    emit(
                        file,
                        json!({
                            "event": "input", "source": source, "fixture": fixture(source),
                            "frameIndex": frame, "endSample": frame as usize * FRAME_SAMPLES,
                            "fixtureEnd": f64::from(frame) / 50.0, "wallElapsed": available - origin,
                        }),
                    )?;
                }
            }
            Event::Decode {
                timing,
                pre_suppression_hypothesis,
            } => {
                let mut row = json!({
                    "event": "decode", "source": timing.source, "fixture": fixture(timing.source),
                    "segmentId": timing.segment_id.raw_value(), "streamEpoch": timing.stream_epoch.raw_value(),
                    "representedStartSeconds": timing.represented_start_uptime_seconds - origin,
                    "representedEndSeconds": timing.represented_end_uptime_seconds - origin,
                    "submittedWallElapsed": timing.submitted_uptime_seconds - origin,
                    "returnedWallElapsed": timing.returned_uptime_seconds - origin,
                    "nativeProcessingMilliseconds": timing.inference_milliseconds,
                    "emittedRevision": timing.emitted_revision, "isFinal": timing.is_final,
                });
                if let Some(hypothesis) = pre_suppression_hypothesis {
                    row["preSuppressionHypothesis"] = Value::String(hypothesis);
                }
                emit(file, row)?;
            }
            Event::Accepted { event, at } => emit(file, accepted(event, at - origin))?,
        }
    }
    for source in SOURCES {
        emit(
            file,
            json!({
                "event": "end", "source": source, "fixture": fixture(source), "frames20ms": frames,
                "passed": result.is_ok(), "error": result.as_ref().err().map(|error| format!("{error:#}")),
            }),
        )?;
    }
    file.flush()?;
    Ok(())
}

async fn measure(
    fixture_dir: &Path,
    model_dir: &Path,
    path: &Path,
    record_decoder_hypotheses: bool,
) -> Result<()> {
    let (local, local_hash) = read_pcm(&fixture_dir.join("local.f32"))?;
    let (remote, remote_hash) = read_pcm(&fixture_dir.join("remote.f32"))?;
    let model = ModelManifest::from_json_bytes(include_bytes!(
        "../../../../../Resources/Models/macos-parakeet-v3.json"
    ))?;
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    let mut output = BufWriter::new(file);
    ModelInstaller::verify_directory(model_dir, &model, &AtomicBool::new(false))?;
    let engine = Arc::new(CoreMlProcessEngine::new(
        model_dir,
        std::env::current_exe()?,
    ));
    engine.ensure_loaded()?;
    let initial_pid = engine.worker_pid().context("Core ML child did not start")?;
    let worker = Arc::new(SingleModelWorker::new(engine.clone()));
    let trace = Arc::new(Trace {
        clock_origin: OnceLock::new(),
        events: Mutex::new(Vec::with_capacity(TOTAL_FRAMES as usize + 5_000)),
        record_decoder_hypotheses,
    });
    let capture = Arc::new(Capture::default());
    let slices = Arc::new(AppStateSlices::new());
    let make_transcriber: TranscriberFactory = {
        let worker = worker.clone();
        let trace = trace.clone();
        Arc::new(move |source, _, epoch| {
            let adapter = WorkerTranscriberAdapter::new(worker.clone(), source, epoch.raw_value());
            let trace = trace.clone();
            Box::pin(async move {
                Ok(Arc::new(ObservedTranscriber { adapter, trace }) as Arc<dyn SpeechTranscribing>)
            })
        })
    };
    let coordinator = SessionCoordinator::new(
        slices.clone(),
        capture.clone(),
        Arc::new(DisabledScreenCapture::default()),
        Arc::new(SharedRequestBudget::default()),
        make_transcriber,
        Arc::new(|_, _, _| Arc::new(NoAnswer)),
    );
    ensure!(
        coordinator.set_benchmark_transcript_observer(Arc::new({
            let trace = trace.clone();
            move |event, at| trace.events.lock().push(Event::Accepted { event, at })
        })),
        "Could not attach the benchmark observer"
    );
    let mut prefs = AppPreferences::default();
    prefs.audio.microphone_enabled = true;
    prefs.audio.system_audio_enabled = true;
    prefs.audio.system_scope = SystemAudioScope::AllSystemAudio;
    prefs.ai.automatic_answers = false;
    coordinator.start(prefs, String::new(), String::new(), true, false);
    let playback = exercise(&slices, &capture, [local, remote], trace.clone()).await;
    let same_worker = engine.worker_pid() == Some(initial_pid);
    coordinator.stop().await;
    worker.shutdown();
    let result = playback.and_then(|()| {
        ensure!(
            same_worker && engine.worker_pid().is_none(),
            "Core ML child changed or survived shutdown"
        );
        // The PID comes from this process's authenticated, retained child handle.
        let reaped = unsafe {
            libc::waitpid(
                initial_pid as libc::pid_t,
                std::ptr::null_mut(),
                libc::WNOHANG,
            )
        };
        ensure!(
            reaped == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD),
            "Core ML child was not reaped by its owner"
        );
        ensure!(
            coordinator.phase() == SessionPhase::Idle,
            "Coordinator did not return to Idle"
        );
        Ok(())
    });
    write_trace(
        &mut output,
        &trace,
        &model,
        &[local_hash, remote_hash],
        &result,
    )?;
    result
}

pub(super) fn run() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let first = args.next().context(
        "usage: ami_product_timing PREPARED_PCM MODEL_DIR NEW_TRACE [--record-decoder-hypotheses]",
    )?;
    if first == OsStr::new("--coreml-worker") {
        let model = args.next().context("missing Core ML model directory")?;
        ensure!(args.next().is_none(), "unexpected worker argument");
        return Ok(freely_platform_mac::run_coreml_worker(model)?);
    }
    let fixture = PathBuf::from(first);
    let model = PathBuf::from(args.next().context("missing MODEL_DIR")?);
    let output = PathBuf::from(args.next().context("missing NEW_TRACE")?);
    let record_decoder_hypotheses = match args.next() {
        None => false,
        Some(flag) if flag == OsStr::new("--record-decoder-hypotheses") => true,
        Some(_) => anyhow::bail!("unexpected benchmark argument"),
    };
    ensure!(args.next().is_none(), "unexpected benchmark argument");
    ensure!(
        fixture.is_absolute() && model.is_absolute() && output.is_absolute(),
        "benchmark paths must be absolute"
    );
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()?
        .block_on(measure(
            &fixture,
            &model,
            &output,
            record_decoder_hypotheses,
        ))
}
