//! Feed the two real audio pipelines against a shared conversation and decoder.
//! Nothing here opens a device. Both lanes stop and join before any replay error escapes.
use super::memory::{MemoryObserver, MemorySample};
use super::memory_gate;
use super::options::{Options, FRAMES_PER_SECOND, SAMPLES_PER_FRAME};
use super::WorkerEngine;
use anyhow::{ensure, Context, Result};
use freely_audio::{
    monotonic_uptime_seconds, AudioIngress, SourcePipeline, SourceProcessingMetrics,
    WorkerTranscriberAdapter,
};
use freely_core::{
    AudioDiscontinuity, AudioSource, ConversationEngine, ReconciliationResult, SessionEpoch,
    SessionId, SourceEpoch, TranscriptEvent,
};
use freely_stt::{SingleModelWorker, SpeechEngine, WorkerStats};
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{json, Value};
use std::fs::File;
use std::io::{BufReader, Read, Seek};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;

pub(super) const INPUT_QUEUE_SECONDS: f64 = 2.0;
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

#[derive(Clone, Copy, Default, Serialize)]
struct TranscriptCoverage {
    #[serde(skip)]
    has_text: bool,
    final_segments: u64,
    last_final_end_seconds: Option<f64>,
}

impl TranscriptCoverage {
    fn record(&mut self, event: &TranscriptEvent) {
        let (segment, is_final) = match event {
            TranscriptEvent::Upsert(segment) => (segment, false),
            TranscriptEvent::Finalize(segment) => (segment, true),
            _ => return,
        };
        if !segment.end_time.is_finite() || segment.text.trim().is_empty() {
            return;
        }
        self.has_text = true;
        if is_final {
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
        let mut frame = [0.; SAMPLES_PER_FRAME];
        for (sample, bytes) in frame.iter_mut().zip(bytes.as_chunks::<4>().0) {
            *sample = f32::from_le_bytes(*bytes);
            ensure!(sample.is_finite(), "non-finite PCM input");
        }
        Ok(frame)
    }
}

pub(super) struct Fixtures {
    local: PcmFixture,
    remote: PcmFixture,
}

impl Fixtures {
    pub(super) fn open(directory: &Path) -> Result<Self> {
        Ok(Self {
            local: PcmFixture::open(&directory.join("local.f32"))?,
            remote: PcmFixture::open(&directory.join("remote.f32"))?,
        })
    }
}

struct ReplaySession {
    id: SessionId,
    epoch: SessionEpoch,
    origin: f64,
    conversation: Mutex<ConversationEngine>,
    gaps: Mutex<GapLog>,
}

impl ReplaySession {
    fn new() -> Self {
        let id = SessionId::new();
        let epoch = SessionEpoch::new(1);
        let mut conversation = ConversationEngine::default();
        conversation.begin(id, epoch, false);
        Self {
            id,
            epoch,
            origin: monotonic_uptime_seconds(),
            conversation: Mutex::new(conversation),
            gaps: Mutex::new(GapLog::default()),
        }
    }

    fn accept(&self, event: TranscriptEvent, coverage: &mut TranscriptCoverage) {
        record_gap(&self.gaps, &event);
        // Calculate a candidate before moving the event into the domain engine.
        // Rejected revisions must not satisfy either transcription requirement.
        let mut next = *coverage;
        next.record(&event);
        let elapsed = monotonic_uptime_seconds() - self.origin;
        let update = self.conversation.lock().apply(event, self.epoch, elapsed);
        if update.result == ReconciliationResult::Accepted {
            *coverage = next;
        }
    }
}

struct Source {
    ingress: Arc<AudioIngress>,
    pipeline: Arc<SourcePipeline>,
    task: JoinHandle<TranscriptCoverage>,
    peak_queue: f64,
}

impl Source {
    fn start(
        source: AudioSource,
        worker: &Arc<SingleModelWorker>,
        session: &Arc<ReplaySession>,
    ) -> Self {
        let source_epoch = SourceEpoch::new(1);
        session
            .conversation
            .lock()
            .set_source_epoch(source_epoch, source, session.epoch);
        let ingress = Arc::new(AudioIngress::new(INPUT_QUEUE_SECONDS));
        let adapter =
            WorkerTranscriberAdapter::new(Arc::clone(worker), source, source_epoch.raw_value());
        let pipeline = Arc::new(SourcePipeline::new(
            source,
            source_epoch,
            Arc::clone(&ingress),
            Arc::new(adapter),
            session.origin,
            Some(session.id.raw_value()),
        ));
        let running = Arc::clone(&pipeline);
        let session = Arc::clone(session);
        let task = tokio::spawn(async move {
            let mut coverage = TranscriptCoverage::default();
            running
                .run(|event| session.accept(event, &mut coverage))
                .await;
            coverage
        });
        Self {
            ingress,
            pipeline,
            task,
            peak_queue: 0.0,
        }
    }

    fn offer(&mut self, samples: &[f32; SAMPLES_PER_FRAME], timestamp: f64) {
        self.ingress.offer(samples, 16_000.0, timestamp);
        // Brief backpressure can fit entirely between RSS samples.
        self.peak_queue = self.peak_queue.max(self.ingress.snapshot().queued_seconds);
    }

    fn drained(&self) -> bool {
        let state = self.pipeline.snapshot();
        state.queued_seconds == 0.0 && state.retained_batch_seconds == 0.0
    }

    async fn finish(self, metrics: SourceProcessingMetrics) -> Result<SourceResult> {
        let coverage = self
            .task
            .await
            .with_context(|| format!("{:?} audio worker panicked", metrics.source))?;
        Ok(SourceResult {
            metrics,
            coverage,
            peak_queue: self.peak_queue,
        })
    }
}

pub(super) struct SourceResult {
    pub(super) metrics: SourceProcessingMetrics,
    coverage: TranscriptCoverage,
    pub(super) peak_queue: f64,
}

impl SourceResult {
    pub(super) fn has_final_since(&self, start: f64) -> bool {
        self.coverage.has_final_since(start)
    }

    pub(super) fn report(&self) -> Value {
        json!({
            "received_frames": self.metrics.received_frames,
            "transcript_coverage": self.coverage,
            "dropped_seconds": self.metrics.dropped_seconds,
            "max_queued_seconds": self.peak_queue,
            "max_inference_seconds": self.metrics.max_inference_seconds,
            "deferred_partials": self.metrics.deferred_partials,
            "analysis_seconds": (self.metrics.analysis_seconds * 100.0).round() / 100.0,
            "rtf": (self.metrics.real_time_factor * 10000.0).round() / 10000.0,
        })
    }
}

pub(super) struct Playback {
    pub(super) local: SourceResult,
    pub(super) remote: SourceResult,
    pub(super) retained_segments: usize,
    pub(super) retained_gaps: usize,
    pub(super) gap_events: u64,
    pub(super) gap_samples: Vec<AudioDiscontinuity>,
    pub(super) worker_stats: WorkerStats,
    pub(super) queue_drained: bool,
    pub(super) teardown_ms: f64,
    pub(super) started: Instant,
    pub(super) before_stop: MemorySample,
}

impl Playback {
    pub(super) fn both_transcribed(&self) -> bool {
        // A successful decode can legitimately return an empty hypothesis.
        self.retained_segments > 0
            && self.local.coverage.has_text
            && self.remote.coverage.has_text
            && self.worker_stats.completed_local > 0
            && self.worker_stats.completed_remote > 0
    }
}

/// Only this scope owns running pipelines. Any fallible I/O belongs in feed().
pub(super) async fn play(
    engine: Arc<dyn SpeechEngine>,
    helper: Option<&WorkerEngine>,
    options: &Options,
    mut fixtures: Fixtures,
    memory: &mut MemoryObserver,
) -> Result<Playback> {
    let worker = Arc::new(SingleModelWorker::new(engine));
    let session = Arc::new(ReplaySession::new());
    let mut local = Source::start(AudioSource::LocalUser, &worker, &session);
    let mut remote = Source::start(AudioSource::SystemAudio, &worker, &session);

    let started = Instant::now();
    let result = feed(
        &mut local,
        &mut remote,
        &mut fixtures,
        options,
        started,
        session.origin,
        |second, elapsed| {
            let rss = memory.record(helper, second, elapsed)?;
            Ok((rss, session.gaps.lock().count))
        },
    )
    .await;
    let before_stop = memory.sample(
        helper,
        (options.total_frames / FRAMES_PER_SECOND) as u64,
        started.elapsed().as_secs_f64(),
    );
    let local_metrics = local.pipeline.snapshot();
    let remote_metrics = remote.pipeline.snapshot();
    let snapshot = session.conversation.lock().current_update();
    let retained_segments = snapshot.segments.len();
    let retained_gaps = snapshot.gaps.len();
    drop(snapshot);

    let stopping = Instant::now();
    local.pipeline.stop();
    remote.pipeline.stop();
    let (local, remote) = tokio::join!(local.finish(local_metrics), remote.finish(remote_metrics));
    worker.shutdown();
    let worker_stats = worker.stats();
    session.conversation.lock().stop(SessionEpoch::new(2));
    drop(worker);
    let teardown_ms = stopping.elapsed().as_secs_f64() * 1_000.0;
    let mut gaps = session.gaps.lock();
    Ok(Playback {
        queue_drained: result?,
        before_stop: before_stop?,
        local: local?,
        remote: remote?,
        retained_segments,
        retained_gaps,
        worker_stats,
        started,
        teardown_ms,
        gap_events: gaps.count,
        gap_samples: std::mem::take(&mut gaps.samples),
    })
}

async fn feed(
    local: &mut Source,
    remote: &mut Source,
    fixtures: &mut Fixtures,
    options: &Options,
    started: Instant,
    origin: f64,
    mut observe: impl FnMut(u64, f64) -> Result<(f64, u64)>,
) -> Result<bool> {
    let deadline = started
        .checked_add(options.duration)
        .and_then(|end| end.checked_add(Duration::from_secs(2)))
        .context("duration is outside the clock range")?;
    for index in 0..options.total_frames {
        let elapsed = index as f64 / FRAMES_PER_SECOND as f64;
        if let Some(wait) = Duration::from_secs_f64(elapsed).checked_sub(started.elapsed()) {
            tokio::time::sleep(wait).await;
        }
        let timestamp = origin + elapsed;
        let local_frame = fixtures.local.next_frame().context("read local PCM")?;
        let remote_frame = fixtures.remote.next_frame().context("read remote PCM")?;
        local.offer(&local_frame, timestamp);
        remote.offer(&remote_frame, timestamp);

        if index.is_multiple_of(FRAMES_PER_SECOND * memory_gate::SAMPLE_INTERVAL_SECONDS as usize) {
            let second = (index / FRAMES_PER_SECOND) as u64;
            let (rss, gaps) = observe(second, started.elapsed().as_secs_f64())?;
            if options.duration.as_secs() >= 300 && second > 0 && second.is_multiple_of(60) {
                eprintln!(
                    "{second} s of audio, RSS {rss:.2} MiB, gaps {gaps}, dropped seconds {:.3}/{:.3}",
                    local.ingress.snapshot().dropped_seconds,
                    remote.ingress.snapshot().dropped_seconds,
                );
            }
        }
    }

    while !local.drained() || !remote.drained() {
        if Instant::now() >= deadline {
            return Ok(false);
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_core::{SegmentId, TranscriptFinality, TranscriptSegment};

    #[derive(Default)]
    struct ProbeEngine {
        unloaded: std::sync::atomic::AtomicBool,
    }

    impl SpeechEngine for ProbeEngine {
        fn backend_name(&self) -> &'static str {
            "test"
        }
        fn ensure_loaded(&self) -> Result<(), freely_stt::SttError> {
            Ok(())
        }
        fn is_loaded(&self) -> bool {
            !self.unloaded.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn unload(&self) {
            self.unloaded
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        fn transcribe(
            &self,
            _: &[f32],
            _: &std::sync::atomic::AtomicBool,
        ) -> Result<freely_stt::SpeechHypothesis, freely_stt::SttError> {
            panic!("silence should never reach the decoder")
        }
    }

    #[tokio::test]
    async fn replay_joins_the_worker_on_success_and_midstream_pcm_error() {
        for invalid in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let frame = [0u8; SAMPLES_PER_FRAME * 4];
            std::fs::write(root.path().join("local.f32"), frame).unwrap();
            let mut remote = [frame, frame].concat();
            if invalid {
                remote[frame.len()..frame.len() + 4].copy_from_slice(&f32::NAN.to_le_bytes());
            }
            std::fs::write(root.path().join("remote.f32"), remote).unwrap();
            let path = root.path().join("report.json");
            let options = Options::parse(
                [
                    "--seconds".into(),
                    "0.04".into(),
                    "--memory-trace".into(),
                    "--output".into(),
                    path.into_os_string(),
                ]
                .into_iter(),
            )
            .unwrap();
            let mut memory = MemoryObserver::new(&options).unwrap();
            let engine = Arc::new(ProbeEngine::default());
            let fixtures = Fixtures::open(root.path()).unwrap();
            let result = play(engine.clone(), None, &options, fixtures, &mut memory).await;
            assert!(!engine.is_loaded());
            assert_eq!(
                Arc::strong_count(&engine),
                1,
                "a pipeline retained the worker"
            );
            if invalid {
                let err = result.err().expect("expected a PCM error");
                assert_eq!(err.to_string(), "read remote PCM");
            } else {
                let playback = result.unwrap();
                assert!(playback.queue_drained);
                assert_eq!(playback.local.metrics.received_frames, 2);
                assert_eq!(playback.remote.metrics.received_frames, 2);
                assert!(!playback.both_transcribed());
            }
            assert!(memory.finish_trace().unwrap().is_none());
            let trace = std::fs::read_to_string(options.trace_path.unwrap()).unwrap();
            let sample: Value = serde_json::from_str(&trace).unwrap();
            assert_eq!(sample["audio_seconds"], 0);
        }
    }

    #[test]
    fn pcm_fixture_rejects_non_finite_samples() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("fixture.f32");
        std::fs::write(&path, f32::NAN.to_le_bytes().repeat(SAMPLES_PER_FRAME)).unwrap();
        assert!(PcmFixture::open(&path).unwrap().next_frame().is_err());
    }

    #[test]
    fn pcm_fixture_loops_across_frame_boundaries() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("fixture.f32");
        std::fs::write(&path, [0.25f32, 0.5, 0.75].map(f32::to_le_bytes).concat()).unwrap();
        let mut pcm = PcmFixture::open(&path).unwrap();
        assert_eq!(&pcm.next_frame().unwrap()[..3], &[0.25, 0.5, 0.75]);
        assert_eq!(&pcm.next_frame().unwrap()[..3], &[0.75, 0.25, 0.5]);
    }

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
